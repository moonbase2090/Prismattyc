//! Classic VT parsing and PTY integration for Prismattyc.
//!
//! A dependency-light [`prismattyc_protocol::ApcCollector`] sidecar recovers
//! APC bodies because VTE 0.15 swallows APC without delivering the payload to
//! [`vte::Perform`]. The collector is constructed only for a pane with native
//! sessions on, so the classic path pays about one null check, not a scan.

#[cfg(feature = "pty")]
use std::collections::BTreeMap;
#[cfg(feature = "pty")]
use std::ffi::OsStr;
#[cfg(feature = "pty")]
use std::io::Read;
#[cfg(feature = "pty")]
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(feature = "pty")]
use anyhow::anyhow;
use anyhow::Result;
#[cfg(test)]
use osc::{validated_attention, MAX_ATTENTION_BYTES};
pub use osc::{ColorQueryPalette, MAX_RESUME_REPORT_BYTES};
#[cfg(feature = "pty")]
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use prismattyc_core::{Color, Screen, ScreenStateV1, Style, UnderlineStyle};
pub use prismattyc_core::{GridDamage, ScrollDamage};
use prismattyc_protocol::{ApcCollector, CollectedApc};
use serde::{Deserialize, Serialize};
use stream_parser::StreamParser as Parser;
use vte::{Params, Perform};

mod graphics;
mod osc;
pub mod program_status;
mod status_frame;
mod stream_parser;
#[cfg(test)]
mod utf8_chunk_tests;
pub use graphics::placeholder::{self as kitty_placeholder, PLACEHOLDER as KITTY_PLACEHOLDER};
pub use graphics::{
    GraphicsStateV1, PlacedImage, StoredImage, VirtualPlacement, VirtualPlacementStateV1,
    NOMINAL_CELL_H_PX, NOMINAL_CELL_W_PX,
};

/// DECSCUSR (`CSI Ps SP q`) caret shape. Ghostty default is a filled block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CursorShape {
    /// Steady/blinking block (`Ps` 0, 1, 2). Default.
    #[default]
    Block,
    /// Underline (`Ps` 3, 4).
    Underline,
    /// Vertical bar (`Ps` 5, 6).
    Bar,
}

impl CursorShape {
    /// Steady DECSCUSR for the outer terminal (nested host / mux-attach).
    pub const fn decscusr_steady_bytes(self) -> &'static [u8] {
        match self {
            Self::Block => b"\x1b[2 q",
            Self::Underline => b"\x1b[4 q",
            Self::Bar => b"\x1b[6 q",
        }
    }
}

/// `TIOCGWINSZ` window pixels (`ws_xpixel`/`ws_ypixel`) from cell metrics.
///
/// Producers (Claude Code Kitty graphics) divide by `cols`/`rows` to get cell
/// size; `0×0` made them emit a postage-stamp PNG. Zero cell metrics clamp to 1.
#[cfg(feature = "pty")]
pub fn pty_size_with_cell_pixels(cols: usize, rows: usize, cell_w: u32, cell_h: u32) -> PtySize {
    let cols = cols.min(u16::MAX as usize);
    let rows = rows.min(u16::MAX as usize);
    let cell_w = cell_w.max(1);
    let cell_h = cell_h.max(1);
    PtySize {
        rows: rows as u16,
        cols: cols as u16,
        pixel_width: (cols as u32).saturating_mul(cell_w).min(u16::MAX as u32) as u16,
        pixel_height: (rows as u32).saturating_mul(cell_h).min(u16::MAX as u32) as u16,
    }
}

/// Application mouse tracking level (DECSET 1000 / 1002 / 1003).
///
/// Highest enabled level wins: [`Any`](Self::Any) > [`Drag`](Self::Drag) >
/// [`Click`](Self::Click) > [`Off`](Self::Off). See mouse input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseTracking {
    /// No 1000/1002/1003 enabled — host owns mouse (selection / scroll).
    #[default]
    Off,
    /// DECSET 1000: press and release only.
    Click,
    /// DECSET 1002: press, release, and button-motion (drag).
    Drag,
    /// DECSET 1003: any motion including bare move.
    Any,
}

impl MouseTracking {
    pub const fn is_on(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Report button-drag motion (1002 or 1003).
    pub const fn reports_drag(self) -> bool {
        matches!(self, Self::Drag | Self::Any)
    }

    /// Report bare pointer motion without buttons (1003 only).
    pub const fn reports_motion(self) -> bool {
        matches!(self, Self::Any)
    }
}

/// Stored DECSET mouse flags (mouse input). Not a full xterm mode table.
#[derive(Debug, Clone, Copy, Default)]
struct MouseModeFlags {
    /// DECSET 1000 click tracking.
    m1000: bool,
    /// DECSET 1002 cell-motion tracking.
    m1002: bool,
    /// DECSET 1003 any-motion tracking.
    m1003: bool,
    /// DECSET 1006 SGR encoding preferred.
    sgr: bool,
    /// Prismattyc-private DECSET 7700: report wheel as SGR/X10; buttons stay host-owned.
    wheel_only: bool,
}

impl MouseModeFlags {
    const fn tracking(self) -> MouseTracking {
        if self.m1003 {
            MouseTracking::Any
        } else if self.m1002 {
            MouseTracking::Drag
        } else if self.m1000 {
            MouseTracking::Click
        } else {
            MouseTracking::Off
        }
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Kitty keyboard progressive-enhancement flags (bitmask).
///
/// See <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>.
pub const KITTY_DISAMBIGUATE: u16 = 0b1;
pub const KITTY_EVENT_TYPES: u16 = 0b10;
pub const KITTY_ALTERNATE_KEYS: u16 = 0b100;
pub const KITTY_REPORT_ALL: u16 = 0b1000;
pub const KITTY_REPORT_TEXT: u16 = 0b1_0000;

const KEYBOARD_STACK_MAX: usize = 16;

/// Per-screen Kitty keyboard mode (flags + push stack).
#[derive(Debug, Clone, Default)]
struct KeyboardModeStack {
    flags: u16,
    stack: Vec<u16>,
}

impl KeyboardModeStack {
    /// `CSI = flags ; mode u` — mode 1 replace, 2 set bits, 3 clear bits.
    fn apply(&mut self, flags: u16, mode: u16) {
        match mode {
            2 => self.flags |= flags,
            3 => self.flags &= !flags,
            _ => self.flags = flags,
        }
    }

    /// `CSI > flags u` — push current, set flags (omitted → 0).
    fn push(&mut self, flags: u16) {
        if self.stack.len() >= KEYBOARD_STACK_MAX {
            self.stack.remove(0);
        }
        self.stack.push(self.flags);
        self.flags = flags;
    }

    /// `CSI < n u` — pop n entries (default 1); empty stack → flags 0.
    fn pop(&mut self, n: usize) {
        let n = n.max(1);
        for _ in 0..n {
            match self.stack.pop() {
                Some(prev) => self.flags = prev,
                None => {
                    self.flags = 0;
                    break;
                }
            }
        }
    }

    fn clear(&mut self) {
        self.flags = 0;
        self.stack.clear();
    }
}

/// End a replaced child's mouse/focus/paste protocols without clearing its output.
/// CAN cancels an unfinished control sequence before the mode reset is parsed.
pub const RESET_INPUT_REPORTING: &[u8] =
    b"\x18\x1b[?1000;1002;1003;1004;1006;2004;7700l\x1b]22;\x07";

pub use cursor_icon::CursorIcon as PointerShape;
pub use osc::validated_title as validated_osc_title;

const MAX_STATE_KEYBOARD_STACK: usize = 16;

/// Emulator snapshot format version. Independent from protocol and package versions.
pub const EMULATOR_STATE_FORMAT_VERSION: u16 = 1;

/// Serializable emulator state. Parser continuation state is intentionally not
/// represented; export rejects snapshots taken away from a parser boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmulatorStateV1 {
    pub format_version: u16,
    pub screen: ScreenStateV1,
    pub collects_apc: bool,
    pub bracketed_paste: bool,
    pub cursor_visible: bool,
    pub cursor_shape: CursorShape,
    /// DECSCUSR blink (Ps 1, 3, 5). Older snapshots omit it and stay steady.
    #[serde(default)]
    pub cursor_blink: bool,
    pub mouse: MouseModeStateV1,
    pub focus_report: bool,
    pub keyboard_main: KeyboardModeStateV1,
    pub keyboard_alt: KeyboardModeStateV1,
    /// xterm modifyOtherKeys mode (0 through 3). Older snapshots omit it.
    #[serde(default)]
    pub modify_other_keys: u8,
    /// DECCKM application cursor keys (`CSI ? 1 h`). Older snapshots omit it.
    #[serde(default)]
    pub cursor_keys_app: bool,
    pub cwd: Option<PathBuf>,
    /// The host named in the OSC 7 report, when it named one. Older
    /// snapshots omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_shape: Option<PointerShape>,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    pub graphics: GraphicsStateV1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseModeStateV1 {
    pub m1000: bool,
    pub m1002: bool,
    pub m1003: bool,
    pub sgr: bool,
    pub wheel_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardModeStateV1 {
    pub flags: u16,
    pub stack: Vec<u16>,
}

/// Failure returned by snapshot export/import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    UnsupportedVersion { found: u16, expected: u16 },
    ParserNotAtBoundary,
    Invalid(String),
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion { found, expected } => {
                write!(
                    f,
                    "unsupported emulator state version {found}; expected {expected}"
                )
            }
            Self::ParserNotAtBoundary => {
                f.write_str("cannot export emulator state while a parser sequence is incomplete")
            }
            Self::Invalid(message) => write!(f, "invalid emulator state: {message}"),
        }
    }
}

impl std::error::Error for StateError {}

impl From<prismattyc_core::ScreenStateError> for StateError {
    fn from(error: prismattyc_core::ScreenStateError) -> Self {
        Self::Invalid(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ParserBoundary {
    #[default]
    Ground,
    Escape,
    Csi,
    String,
    StringEscape,
    Utf8(u8),
}

impl ParserBoundary {
    fn is_ground(self) -> bool {
        matches!(self, Self::Ground)
    }

    fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.push_byte(byte);
        }
    }

    fn push_byte(&mut self, byte: u8) {
        match *self {
            Self::Utf8(remaining) => {
                if (0x80..=0xbf).contains(&byte) {
                    *self = if remaining == 1 {
                        Self::Ground
                    } else {
                        Self::Utf8(remaining - 1)
                    };
                } else {
                    *self = Self::Ground;
                    self.push_byte(byte);
                }
            }
            Self::Ground => match byte {
                0x1b => *self = Self::Escape,
                0x9b => *self = Self::Csi,
                0x90 | 0x98 | 0x9e | 0x9f => *self = Self::String,
                0xc2..=0xdf => *self = Self::Utf8(1),
                0xe0..=0xef => *self = Self::Utf8(2),
                0xf0..=0xf4 => *self = Self::Utf8(3),
                _ => {}
            },
            Self::Escape => match byte {
                0x1b => {}
                b'[' => *self = Self::Csi,
                b'P' | b'X' | b'^' | b'_' => *self = Self::String,
                0x20..=0x2f => {}
                0x30..=0x7e | 0x9c => *self = Self::Ground,
                _ => *self = Self::Ground,
            },
            Self::Csi => match byte {
                0x1b => *self = Self::Escape,
                0x9c => *self = Self::Ground,
                0x40..=0x7e => *self = Self::Ground,
                _ => {}
            },
            Self::String => match byte {
                0x1b => *self = Self::StringEscape,
                0x9c => *self = Self::Ground,
                _ => {}
            },
            Self::StringEscape => match byte {
                b'\\' | 0x9c => *self = Self::Ground,
                0x1b => {}
                _ => *self = Self::String,
            },
        }
    }
}

/// Stateful decoder for the conservative VT subset supported by the MVP.
pub struct Emulator {
    parser: Parser,
    status_frame: status_frame::StatusFrame,
    program_status: program_status::ProgramStatus,
    screen: Screen,
    /// Present only when experimental APC collection is enabled.
    apc: Option<ApcCollector>,
    /// Child requested bracketed paste (DECSET/DECRST `?2004`).
    bracketed_paste: bool,
    /// Child cursor visibility (DECTCEM DECSET/DECRST `?25`). Default true.
    cursor_visible: bool,
    /// Child cursor shape (DECSCUSR `CSI Ps SP q`). Default block.
    cursor_shape: CursorShape,
    /// DECSCUSR blink. Ps 0/2/4/6 stay steady so an idle pane does not
    /// gain a timer. Ps 1/3/5 blink.
    cursor_blink: bool,
    /// Application mouse tracking / SGR flags (mouse input).
    mouse: MouseModeFlags,
    /// Focus in/out reporting (DECSET `?1004`). Host sends CSI I / CSI O.
    focus_report: bool,
    /// Kitty keyboard progressive enhancement — primary screen stack.
    keyboard_main: KeyboardModeStack,
    /// Kitty keyboard progressive enhancement — alternate screen stack.
    keyboard_alt: KeyboardModeStack,
    /// xterm modifyOtherKeys mode, shared by both screens.
    modify_other_keys: u8,
    /// DECCKM (`CSI ? 1 h` / `CSI ? 1 l`), shared by both screens.
    /// Unmodified Home, End, and arrows use SS3 while this is set.
    cursor_keys_app: bool,
    /// Bytes the host must write to the child PTY (DSR/CPR, DA1, …).
    /// Drained via [`Self::take_pending_replies`] after each [`Self::feed`].
    pending_replies: Vec<Vec<u8>>,
    color_query_palette: ColorQueryPalette,
    /// Last OSC 7 working directory reported by the child (if any).
    cwd: Option<PathBuf>,
    /// The host part of that OSC 7 report (`file://HOST/path`), if any.
    cwd_host: Option<String>,
    /// BEL (0x07) seen since the last [`Self::take_pending_bell`].
    pending_bell: bool,
    /// Latest validated agent-attention message since the last take.
    pending_attention: Option<String>,
    /// Window title from OSC 0/2 since the last [`Self::take_pending_title`].
    pending_title: bool,
    window_title: Option<String>,
    icon_title: Option<String>,
    pointer_shape: Option<PointerShape>,
    /// Complete OSC 7577 program resume report bodies since the last
    /// [`Self::take_resume_reports`]. Unverified; never painted.
    pending_resume_reports: Vec<Vec<u8>>,
    /// Kitty graphics decoder state (always active; independent of APC collection).
    graphics: graphics::GraphicsState,
    /// Graphics APC sidecar (independent of the Prismattyc `apc` collector).
    graphics_apc: prismattyc_protocol::GraphicsApcCollector,
    /// Cell size in pixels for XTWINOPS (`CSI 16 t`) and window-pixel reports
    /// (`CSI 14 t`). Host updates these from FontMetrics. Ghostty keeps the
    /// same pair on `Terminal` (`width_px = cols * cell.width`).
    cell_width_px: u32,
    cell_height_px: u32,
}

impl Emulator {
    /// Classic Phase 0A path: no APC sidecar allocation or scan.
    pub fn new(columns: usize, rows: usize, max_scrollback: usize) -> Self {
        Self {
            parser: Parser::new(),
            status_frame: Default::default(),
            program_status: Default::default(),
            screen: Screen::new(columns, rows, max_scrollback),
            apc: None,
            bracketed_paste: false,
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            cursor_blink: false,
            mouse: MouseModeFlags::default(),
            focus_report: false,
            keyboard_main: KeyboardModeStack::default(),
            keyboard_alt: KeyboardModeStack::default(),
            modify_other_keys: 0,
            cursor_keys_app: false,
            pending_replies: Vec::new(),
            color_query_palette: ColorQueryPalette::default(),
            cwd: None,
            cwd_host: None,
            pending_bell: false,
            pending_attention: None,
            pending_title: false,
            window_title: None,
            icon_title: None,
            pointer_shape: None,
            pending_resume_reports: Vec::new(),
            graphics: graphics::GraphicsState::new(),
            graphics_apc: prismattyc_protocol::GraphicsApcCollector::new(),
            cell_width_px: graphics::NOMINAL_CELL_W_PX,
            cell_height_px: graphics::NOMINAL_CELL_H_PX,
        }
    }

    /// Experimental path: construct the APC collector for control bodies.
    pub fn new_experimental(columns: usize, rows: usize, max_scrollback: usize) -> Self {
        Self {
            parser: Parser::new(),
            status_frame: Default::default(),
            program_status: Default::default(),
            screen: Screen::new(columns, rows, max_scrollback),
            apc: Some(ApcCollector::new()),
            bracketed_paste: false,
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            cursor_blink: false,
            mouse: MouseModeFlags::default(),
            focus_report: false,
            keyboard_main: KeyboardModeStack::default(),
            keyboard_alt: KeyboardModeStack::default(),
            modify_other_keys: 0,
            cursor_keys_app: false,
            pending_replies: Vec::new(),
            color_query_palette: ColorQueryPalette::default(),
            cwd: None,
            cwd_host: None,
            pending_bell: false,
            pending_attention: None,
            pending_title: false,
            window_title: None,
            icon_title: None,
            pointer_shape: None,
            pending_resume_reports: Vec::new(),
            graphics: graphics::GraphicsState::new(),
            graphics_apc: prismattyc_protocol::GraphicsApcCollector::new(),
            cell_width_px: graphics::NOMINAL_CELL_W_PX,
            cell_height_px: graphics::NOMINAL_CELL_H_PX,
        }
    }

    /// Host FontMetrics → XTWINOPS / Kitty size reports.
    pub fn set_cell_pixels(&mut self, width: u32, height: u32) -> bool {
        let changed = self.cell_width_px != width.max(1) || self.cell_height_px != height.max(1);
        self.cell_width_px = width.max(1);
        self.cell_height_px = height.max(1);
        changed
    }

    /// Export stable emulator state. Call this only between complete parser
    /// sequences; split CSI/OSC/DCS/APC and UTF-8 input is rejected.
    pub fn export_state(&self) -> Result<EmulatorStateV1, StateError> {
        if !self.parser.is_at_boundary() || self.apc_pending() || self.status_frame.pending() {
            return Err(StateError::ParserNotAtBoundary);
        }
        let graphics = self
            .graphics
            .export_state()
            .map_err(|message| StateError::Invalid(message.into()))?;
        Ok(EmulatorStateV1 {
            format_version: EMULATOR_STATE_FORMAT_VERSION,
            screen: self.screen.export_state(),
            collects_apc: self.collects_apc(),
            bracketed_paste: self.bracketed_paste,
            cursor_visible: self.cursor_visible,
            cursor_shape: self.cursor_shape,
            cursor_blink: self.cursor_blink,
            mouse: MouseModeStateV1 {
                m1000: self.mouse.m1000,
                m1002: self.mouse.m1002,
                m1003: self.mouse.m1003,
                sgr: self.mouse.sgr,
                wheel_only: self.mouse.wheel_only,
            },
            focus_report: self.focus_report,
            keyboard_main: KeyboardModeStateV1 {
                flags: self.keyboard_main.flags,
                stack: self.keyboard_main.stack.clone(),
            },
            keyboard_alt: KeyboardModeStateV1 {
                flags: self.keyboard_alt.flags,
                stack: self.keyboard_alt.stack.clone(),
            },
            modify_other_keys: self.modify_other_keys,
            cursor_keys_app: self.cursor_keys_app,
            cwd: self.cwd.clone(),
            cwd_host: self.cwd_host.clone(),
            window_title: self.window_title.clone(),
            icon_title: self.icon_title.clone(),
            pointer_shape: self.pointer_shape,
            cell_width_px: self.cell_width_px,
            cell_height_px: self.cell_height_px,
            graphics,
        })
    }

    /// Import a complete emulator state into a fresh parser at a safe boundary.
    pub fn import_state(state: EmulatorStateV1) -> Result<Self, StateError> {
        if state.format_version != EMULATOR_STATE_FORMAT_VERSION {
            return Err(StateError::UnsupportedVersion {
                found: state.format_version,
                expected: EMULATOR_STATE_FORMAT_VERSION,
            });
        }
        validate_keyboard_state(&state.keyboard_main)?;
        validate_keyboard_state(&state.keyboard_alt)?;
        if state.modify_other_keys > 3 {
            return Err(StateError::Invalid(format!(
                "modifyOtherKeys mode {} is outside 0..=3",
                state.modify_other_keys
            )));
        }
        let screen = Screen::import_state(state.screen)?;
        let graphics =
            graphics::GraphicsState::import_state(state.graphics).map_err(StateError::Invalid)?;
        Ok(Self {
            parser: Parser::new(),
            status_frame: Default::default(),
            program_status: Default::default(),
            screen,
            apc: state.collects_apc.then(ApcCollector::new),
            bracketed_paste: state.bracketed_paste,
            cursor_visible: state.cursor_visible,
            cursor_shape: state.cursor_shape,
            cursor_blink: state.cursor_blink,
            mouse: MouseModeFlags {
                m1000: state.mouse.m1000,
                m1002: state.mouse.m1002,
                m1003: state.mouse.m1003,
                sgr: state.mouse.sgr,
                wheel_only: state.mouse.wheel_only,
            },
            focus_report: state.focus_report,
            keyboard_main: KeyboardModeStack {
                flags: state.keyboard_main.flags,
                stack: state.keyboard_main.stack,
            },
            keyboard_alt: KeyboardModeStack {
                flags: state.keyboard_alt.flags,
                stack: state.keyboard_alt.stack,
            },
            modify_other_keys: state.modify_other_keys,
            cursor_keys_app: state.cursor_keys_app,
            pending_replies: Vec::new(),
            color_query_palette: ColorQueryPalette::default(),
            cwd: state.cwd,
            cwd_host: state.cwd_host,
            pending_bell: false,
            pending_attention: None,
            pending_title: false,
            window_title: state
                .window_title
                .filter(|title| osc::validated_title(title.as_bytes()).is_some()),
            icon_title: state
                .icon_title
                .filter(|title| osc::validated_title(title.as_bytes()).is_some()),
            pointer_shape: state.pointer_shape,
            pending_resume_reports: Vec::new(),
            graphics,
            graphics_apc: prismattyc_protocol::GraphicsApcCollector::new(),
            cell_width_px: state.cell_width_px.max(1),
            cell_height_px: state.cell_height_px.max(1),
        })
    }

    pub const fn collects_apc(&self) -> bool {
        self.apc.is_some()
    }

    /// True when the sidecar has consumed `ESC`/`ESC _` but not yet ST.
    pub fn apc_pending(&self) -> bool {
        self.graphics_apc.is_active()
            || self
                .apc
                .as_ref()
                .is_some_and(prismattyc_protocol::ApcCollector::is_active)
    }

    /// Kitty graphics images currently placed on the screen.
    pub fn images(&self) -> &[graphics::PlacedImage] {
        self.graphics.images()
    }

    pub fn image_by_id(&self, id: u32) -> Option<&graphics::StoredImage> {
        self.graphics.image_by_id(id)
    }

    pub fn virtual_placement(
        &self,
        image_id: u32,
        placement_id: u32,
    ) -> Option<&graphics::VirtualPlacement> {
        self.graphics.virtual_placement(image_id, placement_id)
    }

    /// Reset per-child mouse, focus, and paste modes after process replacement
    /// or exit. Importing a live child's state must preserve these modes.
    pub fn reset_input_reporting(&mut self) {
        let _ = self.feed(RESET_INPUT_REPORTING);
    }

    pub const fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    /// Whether the child wants the cursor visible (DECTCEM `CSI ? 25 h/l`).
    pub const fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// DECSCUSR shape. Host paints this; nested prism uses the outer caret.
    pub const fn cursor_shape(&self) -> CursorShape {
        self.cursor_shape
    }

    /// DECSCUSR blink (Ps 1, 3, 5). Steady shapes return false.
    pub const fn cursor_blink(&self) -> bool {
        self.cursor_blink
    }

    /// Mark the caret cell so a host blink phase can repaint it.
    pub fn mark_cursor_damage(&mut self) {
        self.screen.mark_cursor_damage();
    }

    /// Highest enabled application mouse tracking level (mouse input).
    pub const fn mouse_tracking(&self) -> MouseTracking {
        self.mouse.tracking()
    }

    /// Whether the child prefers SGR mouse encoding (DECSET `?1006`).
    pub const fn mouse_sgr(&self) -> bool {
        self.mouse.sgr
    }

    /// Prismattyc-private wheel-only reporting (DECSET `?7700` / mouse input addendum).
    ///
    /// Does not change [`mouse_tracking`] — 1000/1002/1003 still own press/drag.
    pub const fn mouse_wheel_only(&self) -> bool {
        self.mouse.wheel_only
    }

    /// Encode a wheel report for the child (1000-level tracking or 7700).
    pub const fn reports_app_wheel(&self) -> bool {
        self.mouse_tracking().is_on() || self.mouse_wheel_only()
    }

    /// Whether the child requested focus in/out reports (DECSET `?1004`).
    pub const fn focus_report(&self) -> bool {
        self.focus_report
    }

    /// Active Kitty progressive-enhancement flags for the current screen.
    pub fn keyboard_flags(&self) -> u16 {
        if self.screen.alt_active() {
            self.keyboard_alt.flags
        } else {
            self.keyboard_main.flags
        }
    }

    /// Active xterm modifyOtherKeys mode (`CSI > 4 ; Ps m`).
    pub const fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    /// DECCKM application cursor keys (`CSI ? 1 h`).
    pub const fn cursor_keys_app(&self) -> bool {
        self.cursor_keys_app
    }

    /// Clear the active screen and primary scrollback (xterm ED 3 behavior).
    pub fn clear_terminal(&mut self) {
        self.screen.erase_display(3);
    }

    /// True when the child wants press/repeat/release event-type reporting.
    pub fn keyboard_reports_event_types(&self) -> bool {
        self.keyboard_flags() & KITTY_EVENT_TYPES != 0
    }

    pub const fn screen(&self) -> &Screen {
        &self.screen
    }

    /// Limit allocated scrollback bytes and evict the oldest rows that exceed the limit.
    pub fn set_scrollback_byte_budget(&mut self, bytes: usize) {
        self.screen.set_scrollback_byte_budget(bytes);
    }

    /// Consume this frame's grid damage. The host calls this each paint.
    pub fn take_damage(&mut self) -> GridDamage {
        self.screen.take_damage()
    }

    // opt-in passthrough: rows scrolled off the alt screen feed
    /// history. Classic claim paths must never call this.
    pub fn set_retain_alt_history(&mut self, retain: bool) {
        self.screen.set_retain_alt_history(retain);
    }

    /// Working directory last reported by the child via OSC 7 (`file://…`).
    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    /// The host the last OSC 7 report named (`file://HOST/path`). `None` for
    /// `file:///path`, a bare path, or no report. A host other than this
    /// machine means [`Emulator::cwd`] is a path on that host, such as a
    /// shell reached over SSH.
    pub fn cwd_host(&self) -> Option<&str> {
        self.cwd_host.as_deref()
    }

    /// Take host→child reply bytes queued during the last feed(s) (DSR/CPR, DA1, …).
    pub fn take_pending_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_replies)
    }

    /// Set the colors this presenter paints and reports to the child.
    pub fn set_color_query_palette(&mut self, palette: ColorQueryPalette) {
        self.color_query_palette = palette;
    }

    /// True if BEL was received since the previous take.
    pub fn take_pending_bell(&mut self) -> bool {
        std::mem::take(&mut self.pending_bell)
    }

    /// Take the latest validated agent-attention message, if one arrived.
    pub fn take_pending_attention(&mut self) -> Option<String> {
        self.pending_attention.take()
    }

    /// Take the window title from OSC 0/2, if one arrived since the last take.
    pub fn take_pending_title(&mut self) -> Option<String> {
        if std::mem::take(&mut self.pending_title) {
            return self.window_title.clone();
        }
        None
    }

    /// Last window title set by OSC 0 or OSC 2.
    pub fn window_title(&self) -> Option<&str> {
        self.window_title.as_deref()
    }

    /// Last icon label set by OSC 0 or OSC 1.
    pub fn icon_title(&self) -> Option<&str> {
        self.icon_title.as_deref()
    }

    /// Mouse pointer override set by OSC 22.
    pub fn pointer_shape(&self) -> Option<PointerShape> {
        self.pointer_shape
    }

    pub fn program_status(&self) -> &program_status::ProgramStatus {
        &self.program_status
    }

    /// A restored pane can replay screen bytes, but starts with fresh status.
    pub fn forget_program_status(&mut self) {
        self.program_status = Default::default();
        self.status_frame.discard_pending();
    }

    pub fn program_exited(&mut self) {
        self.program_status.end_command();
    }

    /// Take the OSC 7577 program resume report bodies received since the
    /// last take, oldest first. Each is the raw text between `7577;` and the
    /// terminator. They are unverified: the caller checks each one's MAC
    /// against the pane's token before acting on it.
    pub fn take_resume_reports(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_resume_reports)
    }

    /// Feed child output into the classic VT parser and optional APC sidecar.
    ///
    /// Returns complete APC bodies (or discards) when collection is enabled;
    /// otherwise always returns an empty vec without scanning.
    /// Side-channel replies (e.g. CPR for `CSI 6 n`) accumulate in
    /// [`Self::pending_replies`] for the host to forward to the child PTY.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<CollectedApc> {
        self.feed_inner(bytes, None)
    }

    /// Deliver complete resume reports directly to a receiver that can authenticate
    /// them before admitting them to its bounded queue.
    pub fn feed_with_resume_handler(
        &mut self,
        bytes: &[u8],
        handler: &mut dyn FnMut(Vec<u8>),
    ) -> Vec<CollectedApc> {
        self.feed_inner(bytes, Some(handler))
    }

    fn feed_inner(
        &mut self,
        bytes: &[u8],
        mut handler: Option<&mut dyn FnMut(Vec<u8>)>,
    ) -> Vec<CollectedApc> {
        let cursor_before = self.screen.cursor();
        self.screen.begin_deferred_cursor_damage();
        let graphics_events = self.graphics_apc.push_with_offsets(bytes);
        let events = match self.apc.as_mut() {
            Some(apc) => apc.push(bytes),
            None => Vec::new(),
        };
        // Query replies first: kitty sends a=q then CSI c and treats DA1 as
        // the sync barrier. Placement still runs after CSI so a
        // same-chunk CUP lands before a=T.
        for event in &graphics_events {
            if graphics::GraphicsState::is_query(&event.apc) {
                self.graphics
                    .handle(&event.apc, &self.screen, &mut self.pending_replies);
            }
        }
        let mut offset = 0;
        for event in &graphics_events {
            let alt_before = self.screen.alt_active();
            let clears_before = self.screen.full_clears();
            self.advance_parser(&bytes[offset..event.end], &mut handler);
            self.clear_graphics_if_screen_changed(alt_before, clears_before);
            if !graphics::GraphicsState::is_query(&event.apc) {
                self.graphics
                    .handle(&event.apc, &self.screen, &mut self.pending_replies);
            }
            offset = event.end;
        }
        let alt_before = self.screen.alt_active();
        let clears_before = self.screen.full_clears();
        self.advance_parser(&bytes[offset..], &mut handler);
        self.clear_graphics_if_screen_changed(alt_before, clears_before);
        self.screen.end_deferred_cursor_damage(cursor_before);
        events
    }

    fn clear_graphics_if_screen_changed(&mut self, alt_before: bool, clears_before: u64) {
        if self.screen.alt_active() != alt_before || self.screen.full_clears() != clears_before {
            self.graphics.clear();
        }
    }

    fn advance_parser(&mut self, bytes: &[u8], handler: &mut Option<&mut dyn FnMut(Vec<u8>)>) {
        let Self {
            parser,
            status_frame,
            program_status,
            screen,
            bracketed_paste,
            cursor_visible,
            cursor_shape,
            cursor_blink,
            mouse,
            focus_report,
            keyboard_main,
            keyboard_alt,
            modify_other_keys,
            cursor_keys_app,
            pending_replies,
            color_query_palette,
            cwd,
            cwd_host,
            pending_bell,
            pending_attention,
            pending_title,
            window_title,
            icon_title,
            pointer_shape,
            pending_resume_reports,
            cell_width_px,
            cell_height_px,
            ..
        } = self;
        status_frame.advance(
            parser,
            &mut ScreenPerformer {
                program_status,
                resume_handler: handler,
                screen,
                bracketed_paste,
                cursor_visible,
                cursor_shape,
                cursor_blink,
                mouse,
                focus_report,
                keyboard_main,
                keyboard_alt,
                modify_other_keys,
                cursor_keys_app,
                pending_replies,
                color_query_palette,
                cwd,
                cwd_host,
                pending_bell,
                pending_attention,
                pending_title,
                window_title,
                icon_title,
                pointer_shape,
                pending_resume_reports,
                cell_width_px: *cell_width_px,
                cell_height_px: *cell_height_px,
            },
            bytes,
        );
    }

    /// Replay a resize emitted by a daemon before primary-screen reflow.
    pub fn resize_legacy(&mut self, columns: usize, rows: usize) {
        self.screen.resize(columns, rows);
        self.graphics.clear();
    }

    /// Resize the logical screen (host SIGWINCH path). Does not touch the PTY.
    pub fn resize(&mut self, columns: usize, rows: usize) {
        self.screen.resize_reflow(columns, rows);
        self.graphics.clear();
    }
}

fn validate_keyboard_state(state: &KeyboardModeStateV1) -> Result<(), StateError> {
    if state.stack.len() > MAX_STATE_KEYBOARD_STACK {
        return Err(StateError::Invalid(
            "keyboard mode stack is too deep".into(),
        ));
    }
    Ok(())
}

struct ScreenPerformer<'a, 'handler> {
    program_status: &'a mut program_status::ProgramStatus,
    resume_handler: &'a mut Option<&'handler mut dyn FnMut(Vec<u8>)>,
    screen: &'a mut Screen,
    bracketed_paste: &'a mut bool,
    cursor_visible: &'a mut bool,
    cursor_shape: &'a mut CursorShape,
    cursor_blink: &'a mut bool,
    mouse: &'a mut MouseModeFlags,
    focus_report: &'a mut bool,
    keyboard_main: &'a mut KeyboardModeStack,
    keyboard_alt: &'a mut KeyboardModeStack,
    modify_other_keys: &'a mut u8,
    cursor_keys_app: &'a mut bool,
    pending_replies: &'a mut Vec<Vec<u8>>,
    color_query_palette: &'a ColorQueryPalette,
    cwd: &'a mut Option<PathBuf>,
    cwd_host: &'a mut Option<String>,
    pending_bell: &'a mut bool,
    pending_attention: &'a mut Option<String>,
    pending_title: &'a mut bool,
    window_title: &'a mut Option<String>,
    icon_title: &'a mut Option<String>,
    pointer_shape: &'a mut Option<PointerShape>,
    pending_resume_reports: &'a mut Vec<Vec<u8>>,
    cell_width_px: u32,
    cell_height_px: u32,
}

impl ScreenPerformer<'_, '_> {
    fn keyboard_mut(&mut self) -> &mut KeyboardModeStack {
        if self.screen.alt_active() {
            self.keyboard_alt
        } else {
            self.keyboard_main
        }
    }
}

impl Perform for ScreenPerformer<'_, '_> {
    fn print(&mut self, character: char) {
        self.screen.put_char(character);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => *self.pending_bell = true,
            0x08 => self.screen.backspace(),
            0x09 => self.screen.tab(),
            0x0a..=0x0c => self.screen.line_feed(),
            0x0d => self.screen.carriage_return(),
            _ => {}
        }
    }

    fn hook(&mut self, _: &Params, _: &[u8], _: bool, _: char) {}

    fn put(&mut self, _: u8) {}

    fn unhook(&mut self) {}

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }

        // Private modes: CSI ? … h/l (DECSET/DECRST).
        // Kitty keyboard query: CSI ? u → CSI ? flags u
        if intermediates == b"?" {
            match action {
                'h' => apply_private_mode(
                    self.screen,
                    &mut PrivateModes {
                        bracketed_paste: self.bracketed_paste,
                        cursor_visible: self.cursor_visible,
                        mouse: self.mouse,
                        focus_report: self.focus_report,
                        cursor_keys_app: self.cursor_keys_app,
                    },
                    params,
                    true,
                ),
                'l' => apply_private_mode(
                    self.screen,
                    &mut PrivateModes {
                        bracketed_paste: self.bracketed_paste,
                        cursor_visible: self.cursor_visible,
                        mouse: self.mouse,
                        focus_report: self.focus_report,
                        cursor_keys_app: self.cursor_keys_app,
                    },
                    params,
                    false,
                ),
                'u' => {
                    let flags = self.keyboard_mut().flags;
                    self.pending_replies
                        .push(format!("\x1b[?{flags}u").into_bytes());
                }
                _ => {}
            }
            return;
        }

        // xterm modifyOtherKeys: CSI > 4 ; Ps m. Unlike Kitty keyboard
        // enhancement, this mode is shared by the primary and alternate
        // screens. Levels 0..=3 are defined by xterm; ignore other modes.
        if intermediates == b">" && action == 'm' {
            let values = params_vec(params);
            if values.first() == Some(&4) {
                if let Ok(mode) = values.get(1).copied().unwrap_or(0).try_into() {
                    if mode <= 3 {
                        *self.modify_other_keys = mode;
                    }
                }
            }
            return;
        }

        // Soft terminal reset / DECSTR: CSI ! p.
        if intermediates == b"!" {
            if action == 'p' {
                self.screen.soft_reset();
                // Claimed-mode polish: unstick DECTCEM + focus report + DECCKM.
                // Keep app mouse (editors soft-reset mid-session) and bracketed paste.
                *self.cursor_visible = true;
                *self.cursor_shape = CursorShape::Block;
                *self.cursor_blink = false;
                *self.focus_report = false;
                *self.cursor_keys_app = false;
            }
            return;
        }

        // DECSCUSR — CSI Ps SP q. Ghostty/xterm: 0/1/2 block, 3/4 underline, 5/6 bar.
        // Odd Ps blinks. Ps 0 stays the steady default so an idle pane does
        // not gain a redraw timer.
        if intermediates == b" " && action == 'q' {
            let ps = params_vec(params).first().copied().unwrap_or(0);
            let (shape, blink) = match ps {
                0 | 2 => (CursorShape::Block, false),
                1 => (CursorShape::Block, true),
                3 => (CursorShape::Underline, true),
                4 => (CursorShape::Underline, false),
                5 => (CursorShape::Bar, true),
                6 => (CursorShape::Bar, false),
                _ => return,
            };
            *self.cursor_shape = shape;
            *self.cursor_blink = blink;
            return;
        }

        // Kitty keyboard progressive enhancement (intermediate required):
        //   CSI = flags ; mode u  — set flags
        //   CSI > flags u         — push
        //   CSI < n u             — pop
        // Bare CSI u (no intermediate) is SCORC — handled below with CSI s.
        if action == 'u' && !intermediates.is_empty() {
            let values = params_vec(params);
            match intermediates {
                [b'='] => {
                    let flags = values.first().copied().unwrap_or(0);
                    let mode = values.get(1).copied().unwrap_or(1);
                    self.keyboard_mut().apply(flags, mode);
                }
                [b'>'] => {
                    let flags = values.first().copied().unwrap_or(0);
                    self.keyboard_mut().push(flags);
                }
                [b'<'] => {
                    let n = values.first().copied().unwrap_or(1) as usize;
                    self.keyboard_mut().pop(n);
                }
                _ => {}
            }
            return;
        }

        if !intermediates.is_empty() {
            return;
        }

        match action {
            'A' => self.screen.cursor_up(first_param(params, 1)),
            'B' => self.screen.cursor_down(first_param(params, 1)),
            'C' => self.screen.cursor_forward(first_param(params, 1)),
            'D' => self.screen.cursor_back(first_param(params, 1)),
            'G' => self
                .screen
                .set_cursor_position(self.screen.cursor().row, first_param(params, 1) - 1),
            // VPA — Vertical Position Absolute: set row (1-based), keep column.
            'd' => self
                .screen
                .set_cursor_position(first_param(params, 1) - 1, self.screen.cursor().column),
            'H' | 'f' => {
                let values = params_vec(params);
                let row = values.first().copied().unwrap_or(1).max(1) as usize - 1;
                let column = values.get(1).copied().unwrap_or(1).max(1) as usize - 1;
                self.screen.set_cursor_position(row, column);
            }
            'J' => self.screen.erase_display(first_param(params, 0) as u16),
            'K' => self.screen.erase_line(first_param(params, 0) as u16),
            // CSI n @ — Insert Characters (ICH); CSI n P — Delete Characters (DCH);
            // CSI n X — Erase Characters (ECH). Default n=1.
            '@' => self.screen.insert_chars(first_param(params, 1)),
            'P' => self.screen.delete_chars(first_param(params, 1)),
            'X' => self.screen.erase_chars(first_param(params, 1)),
            // CSI n L — Insert Lines (IL); CSI n M — Delete Lines (DL). Default n=1.
            'L' => self.screen.insert_lines(first_param(params, 1)),
            'M' => self.screen.delete_lines(first_param(params, 1)),
            // CSI n S — Scroll Up (SU) within DECSTBM; default n=1.
            'S' => self.screen.scroll_up_region(first_param(params, 1)),
            // CSI n T — Scroll Down (SD). Only bare T (no intermediates, ≤1 param).
            // Five-param CSI … T is xterm highlight mouse tracking — leave no-op.
            'T' => {
                let values = params_vec(params);
                if values.len() <= 1 {
                    self.screen.scroll_down_region(first_param(params, 1));
                }
            }
            'm' => apply_sgr(self.screen, params),
            // XTWINOPS (Ghostty `size_report.zig`): CSI 14 t / 16 t / 18 t.
            // Kitty graphics clients use ioctl TIOCGWINSZ first, then these.
            't' => {
                let n = first_param(params, 0);
                let cols = self.screen.columns() as u32;
                let rows = self.screen.rows() as u32;
                let cw = self.cell_width_px.max(1);
                let ch = self.cell_height_px.max(1);
                match n {
                    14 => {
                        // ESC [ 4 ; height ; width t  (text area, pixels)
                        self.pending_replies.push(
                            format!(
                                "\x1b[4;{};{}t",
                                rows.saturating_mul(ch),
                                cols.saturating_mul(cw)
                            )
                            .into_bytes(),
                        );
                    }
                    16 => {
                        // ESC [ 6 ; cell_height ; cell_width t
                        self.pending_replies
                            .push(format!("\x1b[6;{ch};{cw}t").into_bytes());
                    }
                    18 => {
                        // ESC [ 8 ; rows ; cols t
                        self.pending_replies
                            .push(format!("\x1b[8;{rows};{cols}t").into_bytes());
                    }
                    _ => {}
                }
            }
            'r' => {
                let values = params_vec(params);
                let top = values.first().copied().unwrap_or(0) as usize;
                let bottom = values.get(1).copied().unwrap_or(0) as usize;
                if top == 0 && bottom == 0 {
                    self.screen.reset_scroll_region();
                } else {
                    self.screen.set_scroll_region(top.max(1), bottom);
                }
            }
            // DSR: CSI 6 n → CPR `CSI row;col R` (1-based).
            // CSI 5 n → status OK `CSI 0 n` (residual).
            'n' => {
                let ps = params_vec(params).first().copied().unwrap_or(0);
                match ps {
                    5 => {
                        // Device status: 0 = ready, no malfunction.
                        self.pending_replies.push(b"\x1b[0n".to_vec());
                    }
                    6 => {
                        // CPR is origin-relative when DECOM is set.
                        let cursor = self.screen.cursor_report();
                        let reply = format!(
                            "\x1b[{};{}R",
                            cursor.row.saturating_add(1),
                            cursor.column.saturating_add(1)
                        );
                        self.pending_replies.push(reply.into_bytes());
                    }
                    _ => {}
                }
            }
            // DA1 (Primary Device Attributes). CSI c / CSI 0 c.
            // VT100 + AVO. Same payload grok 1.0.5 accepted live.
            // Other Ps stay silent (xterm). CSI > c (DA2) is not this arm.
            'c' => {
                let ps = params_vec(params).first().copied().unwrap_or(0);
                if ps == 0 {
                    self.pending_replies.push(b"\x1b[?1;2c".to_vec());
                }
            }
            // SCOSC / SCORC (ANSI.SYS / xterm): CSI s save, CSI u restore.
            // Same cursor/wrap/SGR slot as DECSC/DECRC (ESC 7 / ESC 8) —.
            's' => self.screen.save_cursor(),
            'u' => self.screen.restore_cursor(),
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if ignore || !intermediates.is_empty() {
            return;
        }

        match byte {
            b'7' => self.screen.save_cursor(),
            b'8' => self.screen.restore_cursor(),
            // RIS — Reset to Initial State (hard-ish subset).
            b'c' => {
                use prismattyc_core::AltScreenMode;
                if self.screen.alt_active() {
                    // Prefer 1049 leave: restore primary cursor/wrap then RIS homes.
                    self.screen.leave_alt_screen(AltScreenMode::Mode1049);
                }
                self.screen.ris_reset();
                *self.program_status = Default::default();
                *self.bracketed_paste = false;
                // mouse input: RIS clears application mouse modes.
                self.mouse.clear();
                *self.pointer_shape = None;
                *self.focus_report = false;
                // DECTCEM defaults to visible after RIS. DECSCUSR → steady block.
                *self.cursor_visible = true;
                *self.cursor_shape = CursorShape::Block;
                *self.cursor_blink = false;
                // Kitty keyboard protocol: clear both screen stacks.
                self.keyboard_main.clear();
                self.keyboard_alt.clear();
                *self.modify_other_keys = 0;
                *self.cursor_keys_app = false;
            }
            b'D' => self.screen.line_feed(), // IND — Index
            b'E' => {
                self.screen.carriage_return();
                self.screen.line_feed();
            }
            b'M' => self.screen.reverse_index(), // RI — Reverse Index
            _ => {}
        }
    }
}

fn params_vec(params: &Params) -> Vec<u16> {
    params
        .iter()
        .map(|subparams| subparams.first().copied().unwrap_or(0))
        .collect()
}

fn first_param(params: &Params, default: usize) -> usize {
    params_vec(params)
        .first()
        .copied()
        .filter(|value| *value != 0)
        .map_or(default, usize::from)
}

struct PrivateModes<'a> {
    bracketed_paste: &'a mut bool,
    cursor_visible: &'a mut bool,
    mouse: &'a mut MouseModeFlags,
    focus_report: &'a mut bool,
    cursor_keys_app: &'a mut bool,
}

fn apply_private_mode(
    screen: &mut Screen,
    modes: &mut PrivateModes<'_>,
    params: &Params,
    enable: bool,
) {
    use prismattyc_core::AltScreenMode;
    for value in params_vec(params) {
        match value {
            // DECCKM: application cursor keys (SS3 Home/End/arrows).
            1 => *modes.cursor_keys_app = enable,
            // DECTCEM: text cursor enable mode.
            25 => *modes.cursor_visible = enable,
            47 => {
                let mode = AltScreenMode::Mode47;
                if enable {
                    screen.enter_alt_screen(mode);
                } else {
                    screen.leave_alt_screen(mode);
                }
            }
            1047 => {
                let mode = AltScreenMode::Mode1047;
                if enable {
                    screen.enter_alt_screen(mode);
                } else {
                    screen.leave_alt_screen(mode);
                }
            }
            1049 => {
                let mode = AltScreenMode::Mode1049;
                if enable {
                    screen.enter_alt_screen(mode);
                } else {
                    screen.leave_alt_screen(mode);
                }
            }
            2004 => *modes.bracketed_paste = enable,
            // DECOM — origin mode: CUP relative to DECSTBM margins.
            6 => screen.set_origin_mode(enable),
            // DECAWM — auto-wrap (default on).
            7 => screen.set_autowrap(enable),
            // Focus in/out reporting: host sends CSI I / CSI O when enabled.
            1004 => *modes.focus_report = enable,
            // Application mouse tracking (mouse input hybrid). Flags are independent;
            // host routes via highest enabled level. 1005/1015/1016 encodings are
            // accepted but not implemented — SGR (1006) or legacy X10 is used.
            1000 => modes.mouse.m1000 = enable,
            1002 => modes.mouse.m1002 = enable,
            1003 => modes.mouse.m1003 = enable,
            1006 => modes.mouse.sgr = enable,
            // Private: wheel reports without claiming buttons.
            7700 => modes.mouse.wheel_only = enable,
            1005 | 1015 | 1016 => {}
            _ => {}
        }
    }
}

/// Apply truecolor / indexed color from components after mode `2` or `5`.
///
/// After mode `2`, ISO allows an optional colorspace `Pi` before `R:G:B`:
/// - ≥4 components → Pi:R:G:B (use R,G,B)
/// - exactly 3 → R:G:B
/// - fewer → incomplete (no color, no leak as independent SGR)
enum ColorDest {
    Fg,
    Bg,
    Underline,
}

fn set_dest_color(style: &mut Style, dest: ColorDest, color: Color) {
    match dest {
        ColorDest::Fg => style.foreground = color,
        ColorDest::Bg => style.background = color,
        ColorDest::Underline => style.underline_color = color,
    }
}

fn apply_extended_color(components: &[u16], dest: ColorDest, style: &mut Style) {
    if components.is_empty() {
        return;
    }
    match components[0] {
        5 => {
            if let Some(&idx) = components.get(1) {
                set_dest_color(style, dest, Color::Indexed(idx.min(255) as u8));
            }
        }
        2 => {
            let after = &components[1..];
            let (r, g, b) = if after.len() >= 4 {
                // ISO 8613-6 / xterm: 2:Pi:Pr:Pg:Pb
                (after[1], after[2], after[3])
            } else if after.len() >= 3 {
                // 2:R:G:B (colon without Pi, or semicolon R;G;B packed)
                (after[0], after[1], after[2])
            } else {
                // Truncated — do not reinterpret leftovers as SGR.
                return;
            };
            set_dest_color(
                style,
                dest,
                Color::Rgb {
                    r: r.min(255) as u8,
                    g: g.min(255) as u8,
                    b: b.min(255) as u8,
                },
            );
        }
        _ => {}
    }
}

fn apply_sgr(screen: &mut Screen, params: &Params) {
    // Walk VTE param *groups* (semicolon separators). Colon subparams stay
    // inside one group — critical so ISO Pi:R:G:B is not confused with
    // classic 38;2;r;g;b followed by more SGR in the same CSI.
    let groups: Vec<Vec<u16>> = {
        let g: Vec<Vec<u16>> = params
            .iter()
            .map(|sub| {
                if sub.is_empty() {
                    vec![0]
                } else {
                    sub.to_vec()
                }
            })
            .collect();
        if g.is_empty() {
            vec![vec![0]]
        } else {
            g
        }
    };

    let mut style = screen.style();
    let mut i = 0;
    while i < groups.len() {
        let group = &groups[i];
        let value = group[0];
        match value {
            0 => style = Style::default(),
            1 => style.bold = true,
            3 => style.italic = true,
            4 => {
                style.underline_style = match group.get(1).copied() {
                    None | Some(1) => UnderlineStyle::Single,
                    Some(0) => UnderlineStyle::None,
                    Some(2) => UnderlineStyle::Double,
                    Some(3) => UnderlineStyle::Curly,
                    Some(4) => UnderlineStyle::Dotted,
                    Some(5) => UnderlineStyle::Dashed,
                    Some(_) => UnderlineStyle::Single,
                };
                style.underline = style.underline_style != UnderlineStyle::None;
            }
            7 => style.inverse = true,
            22 => style.bold = false,
            23 => style.italic = false,
            24 => {
                style.underline = false;
                style.underline_style = UnderlineStyle::None;
            }
            27 => style.inverse = false,
            30..=37 => style.foreground = Color::Ansi((value - 30) as u8),
            39 => style.foreground = Color::Default,
            40..=47 => style.background = Color::Ansi((value - 40) as u8),
            49 => style.background = Color::Default,
            90..=97 => style.foreground = Color::Ansi((value - 90 + 8) as u8),
            100..=107 => style.background = Color::Ansi((value - 100 + 8) as u8),
            38 | 48 | 58 => {
                let dest = match value {
                    38 => ColorDest::Fg,
                    48 => ColorDest::Bg,
                    _ => ColorDest::Underline,
                };
                if group.len() > 1 {
                    // Colon form in-group: 38:2:… or 38:5:n (or hybrid).
                    apply_extended_color(&group[1..], dest, &mut style);
                } else {
                    // Semicolon form: mode and args are following groups.
                    if i + 1 >= groups.len() {
                        break;
                    }
                    let mode_group = &groups[i + 1];
                    let mode = mode_group[0];
                    if mode_group.len() > 1 {
                        apply_extended_color(mode_group, dest, &mut style);
                        i += 1;
                    } else {
                        match mode {
                            5 => {
                                if i + 2 < groups.len() {
                                    let idx = groups[i + 2][0].min(255) as u8;
                                    set_dest_color(&mut style, dest, Color::Indexed(idx));
                                    i += 2;
                                } else {
                                    i += 1;
                                }
                            }
                            2 => {
                                let avail = groups.len().saturating_sub(i + 2);
                                if avail >= 3 {
                                    let r = groups[i + 2][0].min(255) as u8;
                                    let g = groups[i + 3][0].min(255) as u8;
                                    let b = groups[i + 4][0].min(255) as u8;
                                    set_dest_color(&mut style, dest, Color::Rgb { r, g, b });
                                    i += 4;
                                } else if avail > 0 {
                                    i += 1 + avail;
                                } else {
                                    i += 1;
                                }
                            }
                            _ => {
                                i += 1;
                            }
                        }
                    }
                }
            }
            59 => style.underline_color = Color::Default,
            _ => {}
        }
        i += 1;
    }

    screen.set_style(style);
}

/// `TERM` value Prismattyc forces on every child PTY process.
///
/// **Choice:** `xterm-256color`, always set at spawn — never inherited
/// from the outer host.
///
/// Rationale against inheriting outer `TERM` (e.g. `xterm-kitty`, `alacritty`,
/// `ghostty`, `tmux-256color`): those entries advertise proprietary protocols
/// and richer CSI than Prismattyc implements, so apps enable features that fail
/// silently (layout corruption, stuck waits — amplifies 016).
///
/// Why not a narrower well-known name (`vt100`, `ansi`)?
/// - The published matrix claims **256-color + truecolor SGR (F10)**, **alt
///   screen (F4)**, **DECSTBM (F5)**, and **hybrid mouse (F13 / mouse input)**.
///   Those map to the common `xterm-256color` feature set better than
///   `vt100`/`ansi`.
/// - Bundled `prism-256color` (`use=xterm-256color`) rebrands that baseline
///   under Prismattyc's identity and is forced via `TERMINFO` when the database is
///   present; otherwise we fall back to system `xterm-256color`.
///
/// Default child `TERM`: 24-bit / direct color.
///
/// Never inherit the outer host `TERM`. `prismattyc-kitty` (alias
/// `prismattyc-direct`) uses `xterm-direct` caps (`colors#0x1000000`, RGB
/// `setaf`/`setab`) plus the Kitty-shaped user caps Prismattyc actually
/// implements (`fullkbd`, `Tc`, colon `setrgbf`/`setrgbb`, bracketed paste,
/// focus). The name contains `"kitty"` so producers that key on
/// `TERM.includes("kitty")` (Claude Code) emit graphics APC; we do not
/// `use=xterm-kitty` (256-color, styled underline, strikethrough, Sync).
/// `PRISMATTYC_COLOR` can pin 256 or 16. Missing baked entries
/// fall down that ladder; the last system fallback is [`CHILD_TERM_FALLBACK`]
/// (`xterm-256color`), never a bare `-direct` name with no database.
pub const CHILD_TERM: &str = "prismattyc-kitty";

/// 256-color child `TERM` when `PRISMATTYC_COLOR=256`.
pub const CHILD_TERM_256: &str = "prismattyc-256color";

/// ANSI-color child `TERM` when `PRISMATTYC_COLOR=16`.
pub const CHILD_TERM_16: &str = "prismattyc-16color";

/// Safe `TERM` when no Prismattyc database resolved (or after falling off the ladder).
/// `-direct` names are not ubiquitous on every host; stay on `xterm-256color`.
pub const CHILD_TERM_FALLBACK: &str = "xterm-256color";

/// System `TERM` when 16-color was selected and no Prismattyc database resolved.
pub const CHILD_TERM_16_FALLBACK: &str = "xterm";

/// `TERM_PROGRAM` value identifying Prismattyc as the child-facing emulator.
pub const CHILD_TERM_PROGRAM: &str = "prismattyc";

/// `COLORTERM` value for 24-bit and 256 modes (emulator parses 38;2 either way).
pub const CHILD_COLORTERM: &str = "truecolor";

/// `KITTY_WINDOW_ID` value advertised to children so Kitty-graphics producers
/// (e.g. Claude Code) emit real APC `_G` PNG payloads instead of Unicode
/// block-art. Prismattyc fully decodes the Kitty graphics protocol, so we present
/// its capability marker. Claude Code keys on this variable's presence (static,
/// no runtime probe), which is why we set it rather than strip it. The value is
/// a stable non-empty sentinel; the exact number is not read by producers.
pub const CHILD_KITTY_WINDOW_ID: &str = "1";

/// Advertised child color depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildColorDepth {
    Truecolor,
    Indexed256,
    Indexed16,
}

impl ChildColorDepth {
    /// `PRISMATTYC_COLOR` (`truecolor` / `256` / `16`).
    /// Missing or unknown → truecolor.
    pub fn from_env() -> Self {
        let raw = std::env::var("PRISMATTYC_COLOR").ok();
        Self::parse(raw.as_deref())
    }

    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).unwrap_or("") {
            "" | "truecolor" | "true-color" | "24bit" | "24-bit" | "direct" | "true" => {
                Self::Truecolor
            }
            "256" | "256color" | "256-color" => Self::Indexed256,
            "16" | "16color" | "16-color" | "ansi" | "8" | "8color" | "8-color" => Self::Indexed16,
            _ => Self::Truecolor,
        }
    }

    fn prism_term(self) -> &'static str {
        match self {
            Self::Truecolor => CHILD_TERM,
            Self::Indexed256 => CHILD_TERM_256,
            Self::Indexed16 => CHILD_TERM_16,
        }
    }

    fn system_term(self) -> &'static str {
        match self {
            Self::Truecolor | Self::Indexed256 => CHILD_TERM_FALLBACK,
            Self::Indexed16 => CHILD_TERM_16_FALLBACK,
        }
    }

    fn colorterm(self) -> Option<&'static str> {
        match self {
            Self::Truecolor | Self::Indexed256 => Some(CHILD_COLORTERM),
            Self::Indexed16 => None,
        }
    }

    fn ladder(self) -> &'static [Self] {
        match self {
            Self::Truecolor => &[Self::Truecolor, Self::Indexed256, Self::Indexed16],
            Self::Indexed256 => &[Self::Indexed256, Self::Indexed16],
            Self::Indexed16 => &[Self::Indexed16],
        }
    }
}

/// Resolved child `TERM` / `COLORTERM` / `TERMINFO`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildTermIdentity {
    pub term: &'static str,
    pub colorterm: Option<&'static str>,
    pub terminfo: Option<std::path::PathBuf>,
}

/// Outer-host identity / proprietary-protocol hints stripped from the child env.
///
/// Apps probe these to enable kitty graphics, VTE-specific behavior, etc.
/// Leaving them set while forcing a Prismattyc `TERM` would still leak the outer
/// host's richer identity.
#[cfg(feature = "pty")]
const CHILD_ENV_STRIP: &[&str] = &[
    "ALACRITTY_LOG",
    "ALACRITTY_SOCKET",
    "ALACRITTY_WINDOW_ID",
    "GHOSTTY_BIN_DIR",
    "GHOSTTY_RESOURCES_DIR",
    "GHOSTTY_SHELL_FEATURES",
    "ITERM_PROFILE",
    "ITERM_SESSION_ID",
    "KITTY_PID",
    "KITTY_PUBLIC_KEY",
    "KONSOLE_VERSION",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "VTE_VERSION",
    "WEZTERM_EXECUTABLE",
    "WEZTERM_PANE",
    "WEZTERM_UNIX_SOCKET",
    "WT_PROFILE_ID",
    "WT_SESSION",
];

/// Color-suppressor variables stripped from the child env.
///
/// Agent sandboxes and CI shells export these so tool output stays plain; a
/// daemon started from such a shell would pass them to every pane. Shell
/// profiles run after spawn, so users who want them keep them.
#[cfg(feature = "pty")]
const CHILD_ENV_COLOR_STRIP: &[&str] = &[
    "CARGO_TERM_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
    "NO_COLOR",
    "NPM_CONFIG_COLOR",
    "PIP_NO_COLOR",
];

/// Directory containing a compiled ncurses terminfo tree with Prismattyc entries.
///
/// Search order:
/// 1. `PRISMATTYC_TERMINFO` (explicit override)
/// 2. App-bundle `Contents/Resources/terminfo` when complete.
/// 3. Per-user stable install (`$XDG_DATA_HOME/prismattyc/terminfo`, else
///    `~/.local/share/prismattyc/terminfo`), materialized from bytes baked into
///    this crate when missing or content-stale
/// 4. Next to the running binary (`terminfo/`, `../terminfo`, `../share/terminfo`)
/// 5. `cfg(debug_assertions)` only: workspace `terminfo/` via `CARGO_MANIFEST_DIR`
///
/// Release binaries never return a compile-time build directory.
pub fn resolve_child_terminfo_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    if let Ok(raw) = std::env::var("PRISMATTYC_TERMINFO") {
        let p = PathBuf::from(raw);
        if has_terminfo_entry(&p) {
            return p.canonicalize().ok().or(Some(p));
        }
    }

    // A signed app carries a read-only database, so fresh installs need no cache write.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = app_terminfo_dir(&exe) {
            return Some(dir);
        }
    }

    if let Some(root) = default_stable_terminfo_root() {
        if let Ok(dir) = materialize_bundled_terminfo(&root) {
            if has_terminfo_entry(&dir) {
                return dir.canonicalize().ok().or(Some(dir));
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            for rel in ["terminfo", "../terminfo", "../share/terminfo"] {
                let cand = parent.join(rel);
                if has_terminfo_entry(&cand) {
                    return cand.canonicalize().ok().or(Some(cand));
                }
            }
        }
    }

    #[cfg(debug_assertions)]
    {
        let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../terminfo");
        if has_terminfo_entry(&bundled) {
            return bundled.canonicalize().ok().or(Some(bundled));
        }
    }

    None
}

fn app_terminfo_dir(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let dir = exe.parent()?.join("../Resources/terminfo");
    // A partial database must not mask the complete embedded fallback.
    BAKED_EXTENDED
        .iter()
        .all(|(name, _)| {
            dir.join("p").join(name).is_file()
                && dir.join(terminfo_hex_subdir(name)).join(name).is_file()
        })
        .then(|| dir.canonicalize().ok())
        .flatten()
}

// Compiled terminfo magics (little-endian). Our full database includes
// extended capabilities; the portable database omits them for older readers.
const TERMINFO_MAGIC_EXTENDED: [u8; 2] = [0x1e, 0x02]; // 0x021E
const TERMINFO_MAGIC_LEGACY: [u8; 2] = [0x1a, 0x01]; // 0x011A

// Dual bake: letter subdir `p/` gets 32-bit extended entries (Homebrew /
// Linux ncurses). Hex subdir `70/` gets 16-bit legacy entries (macOS system
// ncurses 6.0.x). Apple ncurses cannot read 0x021E ("missing or unsuitable
// terminal"). Homebrew ncurses on macOS uses `p/` and gets the extras.
// Truecolor on the 16-bit file still works via setaf/setab + COLORTERM;
// only colors# clamps to 32767. prism-16color is already 16-bit.
const BUNDLED_PRISMATTYC_KITTY_EXTENDED: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terminfo/p/prismattyc-kitty"
));
const BUNDLED_PRISMATTYC_KITTY_LEGACY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terminfo/legacy/p/prismattyc-kitty"
));
const BUNDLED_PRISMATTYC_256_EXTENDED: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terminfo/p/prismattyc-256color"
));
const BUNDLED_PRISMATTYC_256_LEGACY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terminfo/legacy/p/prismattyc-256color"
));
const BUNDLED_PRISMATTYC_16COLOR: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terminfo/p/prismattyc-16color"
));

const BUNDLED_PRISMATTYC_16COLOR_LEGACY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../terminfo/legacy/p/prismattyc-16color"
));

const BAKED_EXTENDED: &[(&str, &[u8])] = &[
    ("prismattyc-kitty", BUNDLED_PRISMATTYC_KITTY_EXTENDED),
    ("prismattyc-direct", BUNDLED_PRISMATTYC_KITTY_EXTENDED),
    ("prism-kitty", BUNDLED_PRISMATTYC_KITTY_EXTENDED),
    ("prism-direct", BUNDLED_PRISMATTYC_KITTY_EXTENDED),
    ("prismattyc-256color", BUNDLED_PRISMATTYC_256_EXTENDED),
    ("prism-256color", BUNDLED_PRISMATTYC_256_EXTENDED),
    ("prism", BUNDLED_PRISMATTYC_256_EXTENDED),
    ("prismattyc-16color", BUNDLED_PRISMATTYC_16COLOR),
    ("prism-16color", BUNDLED_PRISMATTYC_16COLOR),
];

const BAKED_LEGACY: &[(&str, &[u8])] = &[
    ("prismattyc-kitty", BUNDLED_PRISMATTYC_KITTY_LEGACY),
    ("prismattyc-direct", BUNDLED_PRISMATTYC_KITTY_LEGACY),
    ("prism-kitty", BUNDLED_PRISMATTYC_KITTY_LEGACY),
    ("prism-direct", BUNDLED_PRISMATTYC_KITTY_LEGACY),
    ("prismattyc-256color", BUNDLED_PRISMATTYC_256_LEGACY),
    ("prism-256color", BUNDLED_PRISMATTYC_256_LEGACY),
    ("prism", BUNDLED_PRISMATTYC_256_LEGACY),
    ("prismattyc-16color", BUNDLED_PRISMATTYC_16COLOR_LEGACY),
    ("prism-16color", BUNDLED_PRISMATTYC_16COLOR_LEGACY),
];

/// The two-char lowercase hex subdirectory ncurses uses for a terminfo name,
/// e.g. `prism-direct` -> `70` (0x70 == 'p'). macOS system ncurses hashes
/// entries into hex subdirs; Debian/Ubuntu ncurses uses first-letter subdirs.
fn terminfo_hex_subdir(name: &str) -> String {
    format!("{:02x}", name.as_bytes().first().copied().unwrap_or(b'p'))
}

fn has_named_terminfo_entry(dir: &std::path::Path, name: &str) -> bool {
    // Accept either layout: the letter subdir (Linux) or the hex subdir (macOS).
    dir.join("p").join(name).is_file() || dir.join(terminfo_hex_subdir(name)).join(name).is_file()
}

fn has_terminfo_entry(dir: &std::path::Path) -> bool {
    BAKED_EXTENDED
        .iter()
        .any(|(name, _)| has_named_terminfo_entry(dir, name))
}

fn default_stable_terminfo_root() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("prismattyc").join("terminfo"));
        }
    }
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("prismattyc")
            .join("terminfo")
    })
}

/// Write baked terminfo under `root/p/` (32-bit extended, letter hash) and
/// `root/<hex>/` (16-bit legacy, macOS system-ncurses hash) when missing or
/// stale. The two layouts carry different compiled bytes so Homebrew curses
/// sees extra caps and Apple ncurses 6.0.x still loads.
pub fn materialize_bundled_terminfo(root: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    use std::fs;
    let dir_p = root.join("p");
    fs::create_dir_all(&dir_p)?;
    for (name, bytes) in BAKED_EXTENDED {
        debug_assert!(
            matches!(*name, "prismattyc-16color" | "prism-16color")
                || (bytes.len() >= 2 && bytes[..2] == TERMINFO_MAGIC_EXTENDED),
            "extended terminfo {name} must be magic 0x021E"
        );
        materialize_one(&dir_p, name, bytes)?;
    }
    for (name, bytes) in BAKED_LEGACY {
        debug_assert!(
            bytes.len() >= 2 && bytes[..2] == TERMINFO_MAGIC_LEGACY,
            "legacy terminfo {name} must be magic 0x011A"
        );
        let dir_hex = root.join(terminfo_hex_subdir(name));
        fs::create_dir_all(&dir_hex)?;
        materialize_one(&dir_hex, name, bytes)?;
    }
    Ok(root.to_path_buf())
}

fn materialize_one(dir_p: &std::path::Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::fs;
    let dest = dir_p.join(name);
    if dest.is_file() && fs::read(&dest).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    let tmp = dir_p.join(format!(
        ".{}.{}.{}.tmp",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    ));
    fs::write(&tmp, bytes)?;
    if let Err(err) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Effective child `TERM` after `PRISMATTYC_COLOR` and terminfo fallback.
pub fn effective_child_term() -> &'static str {
    child_term_identity().term
}

/// Resolve `TERM`, optional `COLORTERM`, and `TERMINFO` for a new child.
pub fn child_term_identity() -> ChildTermIdentity {
    let want = ChildColorDepth::from_env();
    if let Some(dir) = resolve_child_terminfo_dir() {
        for depth in want.ladder() {
            if has_named_terminfo_entry(&dir, depth.prism_term()) {
                return ChildTermIdentity {
                    term: depth.prism_term(),
                    colorterm: depth.colorterm(),
                    terminfo: Some(dir),
                };
            }
        }
    }
    ChildTermIdentity {
        term: want.system_term(),
        colorterm: want.colorterm(),
        terminfo: None,
    }
}

/// Apply Prismattyc's child terminal identity to a [`CommandBuilder`].
///
/// Forces the policy `TERM` / [`CHILD_TERM_PROGRAM`], sets `COLORTERM` for
/// truecolor and 256 (not 16), points `TERMINFO` at the bundled database when
/// found, and removes outer-host identity variables in [`CHILD_ENV_STRIP`]
/// plus inherited color suppressors in [`CHILD_ENV_COLOR_STRIP`].
#[cfg(feature = "pty")]
pub fn apply_child_term_env(command: &mut CommandBuilder) {
    let identity = child_term_identity();
    command.env("TERM", identity.term);
    if let Some(dir) = identity.terminfo {
        // Preserve caller search directories and ncurses' default-directory marker.
        let inherited = command
            .get_env("TERMINFO_DIRS")
            .map(std::ffi::OsStr::to_os_string);
        let mut dirs = vec![dir.clone()];
        if let Some(value) = inherited {
            dirs.extend(std::env::split_paths(&value));
        }
        dirs.push(std::path::PathBuf::new());
        if let Ok(value) = std::env::join_paths(dirs) {
            command.env("TERMINFO_DIRS", value);
        }
        command.env("TERMINFO", dir);
    } else {
        command.env_remove("TERMINFO");
    }
    command.env("TERM_PROGRAM", CHILD_TERM_PROGRAM);
    // Advertise Kitty-graphics capability; Prismattyc decodes the protocol in full.
    command.env("KITTY_WINDOW_ID", CHILD_KITTY_WINDOW_ID);
    match identity.colorterm {
        Some(value) => {
            command.env("COLORTERM", value);
        }
        None => {
            command.env_remove("COLORTERM");
        }
    }
    for key in CHILD_ENV_STRIP {
        command.env_remove(*key);
    }
    for key in CHILD_ENV_COLOR_STRIP {
        command.env_remove(*key);
    }
}

/// The line-discipline flags of a PTY that tell a program reading a line from
/// one reading raw keys or a hidden answer.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtyModes {
    /// ICANON: the kernel edits the line. A shell's own line editor turns it off.
    pub canonical: bool,
    /// ECHO: the kernel prints what is typed. A password read turns it off.
    pub echo: bool,
}

/// A child process connected to a native pseudo-terminal.
#[cfg(feature = "pty")]
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    /// Output reader; `None` after [`take_reader`] (one-shot).
    reader: Option<Box<dyn Read + Send>>,
    /// True after a successful `wait` / `try_wait` / kill+wait so Drop must not
    /// signal a recycled PID (dual-sign). An exited child is still this
    /// process's pane: only [`Self::handed_off`] means another owner has it.
    reaped: bool,
    /// The program was given to another process. Distinct from `reaped`.
    handed_off: bool,
    /// The program is a child of this process, so it may be signalled by
    /// pid. False for a program that lives elsewhere ([`Self::from_parts`]),
    /// whose pid means nothing here.
    #[cfg_attr(not(unix), allow(dead_code))]
    own_child: bool,
}

/// Parse OSC 7 payload into a local path.
///
/// Accepts `file://hostname/abs/path`, `file:///abs/path`, or a bare absolute
/// path. Percent-encoding is decoded. Non-local schemes are ignored.
pub fn parse_osc7_cwd(uri: &[u8]) -> Option<PathBuf> {
    parse_osc7_location(uri).map(|(_, path)| path)
}

/// Like [`parse_osc7_cwd`], with the URI's host: `None` for `file:///path`
/// or a bare path, `Some(host)` for `file://host/path`.
pub fn parse_osc7_location(uri: &[u8]) -> Option<(Option<String>, PathBuf)> {
    let raw = std::str::from_utf8(uri).ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    let (host, path_part) = if let Some(rest) = raw.strip_prefix("file://") {
        if rest.starts_with('/') {
            (None, rest)
        } else {
            let slash = rest.find('/')?;
            (Some(rest[..slash].to_string()), &rest[slash..])
        }
    } else if raw.starts_with('/') {
        (None, raw)
    } else {
        return None;
    };
    let decoded = percent_decode_path(path_part)?;
    if decoded.is_empty() {
        return None;
    }
    Some((host, PathBuf::from(decoded)))
}

fn percent_decode_path(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let h = (bytes[i + 1] as char).to_digit(16)?;
                let l = (bytes[i + 2] as char).to_digit(16)?;
                out.push(((h << 4) | l) as u8);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Descriptors mapped into a child: owned parent descriptor and child target number.
/// Off unix there are no descriptor mappings, so the list can only be empty.
#[cfg(all(unix, feature = "pty"))]
pub type ChildFdList = Vec<(std::os::fd::OwnedFd, std::os::fd::RawFd)>;
#[cfg(all(not(unix), feature = "pty"))]
pub type ChildFdList = Vec<(std::convert::Infallible, i32)>;

#[cfg(feature = "pty")]
impl PtySession {
    pub fn spawn<I, S>(program: &str, arguments: I, size: PtySize) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let arguments = arguments
            .into_iter()
            .map(|argument| argument.as_ref().to_os_string())
            .collect::<Vec<_>>();
        Self::spawn_config(program, &arguments, None, &BTreeMap::new(), size)
    }

    /// Spawn a child from a structured argv/cwd/environment specification.
    ///
    /// This is the server-side counterpart to the mux control protocol's
    /// `SpawnSpec`: no shell command string is parsed or evaluated.
    pub fn spawn_config<S>(
        program: &str,
        arguments: &[S],
        cwd: Option<&Path>,
        environment: &BTreeMap<String, String>,
        size: PtySize,
    ) -> Result<Self>
    where
        S: AsRef<OsStr>,
    {
        Self::spawn_config_with_fds(program, arguments, cwd, environment, size, Vec::new())
    }

    /// Like [`PtySession::spawn_config`], and also maps each `(fd, target)` into the child.
    ///
    /// The child sees the owned `fd` as `target`, after fork and before exec, and no
    /// other child inherits it. Targets must be unique and at least 3. Each source must
    /// already be close-on-exec: the call does not set the flag, because a fork in the
    /// window before it could inherit the descriptor. Sources are closed when this call
    /// returns. A validation or spawn failure returns an error before any child starts.
    pub fn spawn_config_with_fds<S>(
        program: &str,
        arguments: &[S],
        cwd: Option<&Path>,
        environment: &BTreeMap<String, String>,
        size: PtySize,
        child_fds: ChildFdList,
    ) -> Result<Self>
    where
        S: AsRef<OsStr>,
    {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;

            let mut targets = std::collections::BTreeSet::new();
            for (_, target) in &child_fds {
                if *target < 3 {
                    return Err(anyhow!("child fd target {target} must be 3 or higher"));
                }
                if !targets.insert(*target) {
                    return Err(anyhow!("child fd target {target} is mapped more than once"));
                }
            }
            for (fd, target) in &child_fds {
                if fd.as_raw_fd() != *target && targets.contains(&fd.as_raw_fd()) {
                    return Err(anyhow!(
                        "child fd source {} is also a child target; map it elsewhere first",
                        fd.as_raw_fd()
                    ));
                }
            }
            for (fd, _) in &child_fds {
                // SAFETY: fd is an open, owned descriptor; F_GETFD only reads its flags.
                let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
                if flags == -1 {
                    return Err(std::io::Error::last_os_error().into());
                }
                // Refuse a source that another thread could fork while it is inheritable.
                // The caller must create it close-on-exec in one step (pipe2 with O_CLOEXEC).
                if flags & libc::FD_CLOEXEC == 0 {
                    return Err(anyhow!(
                        "child fd source {} must be created close-on-exec",
                        fd.as_raw_fd()
                    ));
                }
            }
        }
        #[cfg(not(unix))]
        if !child_fds.is_empty() {
            return Err(anyhow!("child fd mappings are only supported on unix"));
        }

        let pair = native_pty_system().openpty(size)?;
        let mut command = CommandBuilder::new(program);
        for argument in arguments {
            command.arg(argument);
        }
        if let Some(cwd) = cwd {
            command.cwd(cwd);
        }
        // Drop inherited discovery keys. The mux stamps the authoritative
        // values into `environment`. Host in-process PTYs omit them.
        command.env_remove("PRISMATTYC_PANE_ID");
        command.env_remove("PMUX_SOCKET");
        command.env_remove("PRISMATTYC_SESSION_ID");
        command.env_remove("PMUX_AGENT");
        command.env_remove("PMUX_TUTORIAL_PACK");
        command.env_remove("PRISMATTYC_NATIVE_FD");
        // A terminal sets its own program resume token for each pane and never
        // passes down the one it was given (OSC 7577). The mux adds a fresh one
        // through `environment`; host in-process PTYs get none.
        command.env_remove("OSC7577_TOKEN");
        for (key, value) in environment {
            command.env(key, value);
        }
        // ADR-0017 req 4: cells must not inherit the operator control socket path.
        command.env_remove("HIVE_SOCKET");
        apply_child_term_env(&mut command);
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            for (fd, target) in &child_fds {
                command.child_fd(fd.as_raw_fd(), *target);
            }
        }
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let reader = pair.master.try_clone_reader()?;

        Ok(Self {
            master: pair.master,
            child,
            reader: Some(reader),
            reaped: false,
            handed_off: false,
            own_child: true,
        })
    }

    /// A session over a master and program that live somewhere else, such as
    /// a Windows pane holder that owns the pseudoconsole. Output comes from
    /// the master's reader; dropping the session kills the program through
    /// `child` unless the session is abandoned first.
    pub fn from_parts(
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
    ) -> Result<Self> {
        let reader = master.try_clone_reader()?;
        Ok(Self {
            master,
            child,
            reader: Some(reader),
            reaped: false,
            handed_off: false,
            own_child: false,
        })
    }

    /// Take over a PTY master and the program on its slave from a process that
    /// kept the master open across an exec of itself (pmux server live update).
    ///
    /// `pid` must be a child of this process, so its exit can be reaped and
    /// its status read. When `exited` is set the program was already reaped by
    /// the previous owner: the session never signals or waits for that pid,
    /// which may belong to another process by now. The descriptor becomes
    /// close-on-exec.
    #[cfg(unix)]
    pub fn adopt(master: std::os::fd::OwnedFd, pid: u32, exited: bool) -> Result<Self> {
        let master = portable_pty::unix::adopt_master(master)?;
        let reader = master.try_clone_reader()?;
        Ok(Self {
            master,
            child: Box::new(AdoptedChild::new(pid)),
            reader: Some(reader),
            reaped: exited,
            handed_off: false,
            own_child: true,
        })
    }

    /// A close-on-exec duplicate of the PTY master. A reader or writer thread
    /// that owns one can stop without closing the session's own master.
    #[cfg(unix)]
    pub fn dup_master(&self) -> Result<std::os::fd::OwnedFd> {
        use std::os::fd::BorrowedFd;

        let raw = self
            .master
            .as_raw_fd()
            .ok_or_else(|| anyhow!("PTY master has no descriptor"))?;
        // SAFETY: `raw` is the master this session owns and keeps open here.
        Ok(unsafe { BorrowedFd::borrow_raw(raw) }.try_clone_to_owned()?)
    }

    /// Give up this session without ending its program, for a live update.
    ///
    /// Returns a close-on-exec duplicate of the master and the program's pid.
    /// The program is not signalled, and no end-of-file is written to it. The
    /// caller must have stopped the reader and released the input writer
    /// (see [`release_writer`]) first.
    #[cfg(unix)]
    pub fn release(self) -> Result<(std::os::fd::OwnedFd, Option<u32>)> {
        let master = self.dup_master()?;
        let pid = self.abandon();
        Ok((master, pid))
    }

    /// Drop this session without ending its program or writing it end of file,
    /// once another owner holds a duplicate of the master
    /// ([`PtySession::dup_master`]). Returns the program's pid. Cannot fail, so
    /// a caller can duplicate every master first and abandon only when all
    /// duplicates exist.
    pub fn abandon(mut self) -> Option<u32> {
        let pid = self.child.process_id();
        // The program lives on in the next owner: Drop must not end it.
        self.reaped = true;
        self.handed_off = true;
        pid
    }

    /// Like [`PtySession::abandon`] for a session that cannot be moved out of
    /// its owner: dropping it later leaves the program running.
    pub fn release_program(&mut self) -> Option<u32> {
        self.reaped = true;
        self.handed_off = true;
        self.child.process_id()
    }

    /// The program was given to another owner. An exited child is not handed
    /// off: its threads still have to be joined.
    pub fn handed_off(&self) -> bool {
        self.handed_off
    }

    /// A close-on-exec duplicate of the master for reading output, in place of
    /// [`take_reader`]. Unlike the boxed reader it can be polled, so a reader
    /// thread can wait on it and on a stop signal together. Reads that fail with
    /// `EIO` (every slave closed) should be treated as end of file.
    #[cfg(unix)]
    pub fn take_reader_fd(&mut self) -> Result<std::os::fd::OwnedFd> {
        self.reader
            .take()
            .ok_or_else(|| anyhow!("PTY output reader was already taken"))?;
        self.dup_master()
    }

    pub fn read_output(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self.reader.as_mut() {
            Some(reader) => reader.read(buffer),
            // Second path after take_reader: fail loudly, not silent empty EOF.
            None => Err(std::io::Error::other("PTY output reader was already taken")),
        }
    }

    /// Take the slave output reader for a dedicated reader thread (one-shot).
    ///
    /// A second call returns an error rather than an empty cursor that looks like
    /// a clean EOF.
    pub fn take_reader(&mut self) -> Result<Box<dyn Read + Send>> {
        self.reader
            .take()
            .ok_or_else(|| anyhow!("PTY output reader was already taken"))
    }

    /// The PTY's input writer, made on the first call. Dropping it writes the
    /// program end of file. A session never made one unless asked, so a pane
    /// that writes through its own duplicate of the master
    /// ([`PtySession::dup_master`]) can be released without that end of file
    /// and without leaking a descriptor.
    pub fn take_input_writer(&mut self) -> Result<Box<dyn Write + Send>> {
        self.master
            .take_writer()
            .map_err(|_| anyhow!("PTY input writer was already taken"))
    }

    pub fn resize(&self, size: PtySize) -> Result<()> {
        self.master.resize(size)
    }

    /// Operating-system child PID when the backend exposes one.
    ///
    /// This is diagnostic metadata for local process-lifetime proofs, never a
    /// stable mux identity or a control target.
    pub fn process_id(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// The process group in the foreground of the PTY (`tcgetpgrp` on the
    /// master), or `None` when the kernel cannot say. A shell that has started
    /// a job in its own group is not in front, and a shell with no job control
    /// is, with its own process id as the group.
    #[cfg(unix)]
    pub fn foreground_process_group(&self) -> Option<i32> {
        self.master.process_group_leader()
    }

    /// The PTY's ICANON and ECHO flags, read from the master, or `None` when
    /// they cannot be read. Read-only.
    #[cfg(unix)]
    pub fn tty_modes(&self) -> Option<TtyModes> {
        use nix::sys::termios::LocalFlags;
        let termios = self.master.get_termios()?;
        Some(TtyModes {
            canonical: termios.local_flags.contains(LocalFlags::ICANON),
            echo: termios.local_flags.contains(LocalFlags::ECHO),
        })
    }

    /// Number of input bytes written to the host side of the PTY that the child
    /// has not yet read from the slave side (`FIONREAD` / `TIOCINQ` on the
    /// slave device), or `None` when the kernel cannot say (such as on non-Unix
    /// platforms or after the session has been reaped). Read-only.
    pub fn unread_input_bytes(&self) -> Option<usize> {
        #[cfg(unix)]
        {
            if self.reaped {
                return None;
            }
            let tty_name = self.master.tty_name()?;
            unread_input_bytes_on_tty(&tty_name)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    pub fn wait(&mut self) -> Result<portable_pty::ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }

    /// Non-blocking reap probe. Returns `Ok(None)` if the child is still running
    /// or was already reaped. On first successful status, marks the session reaped
    /// so Drop will not dual-signal.
    pub fn try_wait(&mut self) -> Result<Option<portable_pty::ExitStatus>> {
        if self.reaped {
            return Ok(None);
        }
        match self.child.try_wait()? {
            Some(status) => {
                self.reaped = true;
                Ok(Some(status))
            }
            None => Ok(None),
        }
    }

    /// Best-effort terminate + reap the child.
    ///
    /// Idempotent: after a successful wait/`try_wait`, or a prior kill+wait,
    /// does **not** call `kill` (avoids signalling a recycled PID on Unix when
    /// Drop runs after the normal EOF path already reaped the child).
    pub fn kill_and_reap(&mut self) {
        if self.reaped {
            return;
        }
        // Child already exited but not yet marked (race / prior wait path).
        if let Ok(Some(_)) = self.child.try_wait() {
            self.reaped = true;
            return;
        }
        #[cfg(unix)]
        if self.own_child && self.hang_up_then_kill() {
            self.reaped = true;
            return;
        }
        #[cfg(unix)]
        if !self.own_child {
            let _ = self.child.kill();
        }
        #[cfg(not(unix))]
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
    }

    /// Hang up on the child, give it [`HANGUP_GRACE`] to exit, then kill it.
    /// True when it exited within the grace and has been reaped. Only for a
    /// program that is a child of this process.
    ///
    /// The PTY library's own kill checks only every 50 ms, so even a shell
    /// that exits on the hangup held a shutdown for 50 ms. These checks start
    /// a tenth of a millisecond apart and back off.
    #[cfg(unix)]
    fn hang_up_then_kill(&mut self) -> bool {
        let Some(pid) = self
            .child
            .process_id()
            .and_then(|pid| libc::pid_t::try_from(pid).ok())
        else {
            let _ = self.child.kill();
            return false;
        };
        // SAFETY: plain signal sends. The child is not reaped yet, so the pid
        // is still this process's child.
        unsafe { libc::kill(pid, libc::SIGHUP) };
        let deadline = std::time::Instant::now() + HANGUP_GRACE;
        let mut pause = std::time::Duration::from_micros(100);
        loop {
            if let Ok(Some(_)) = self.child.try_wait() {
                return true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(pause.min(left));
            pause = (pause * 2).min(std::time::Duration::from_millis(20));
        }
        // SAFETY: as above; the child is still unreaped.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        false
    }
}

/// How long a hung-up child may take to exit before it is killed: the grace
/// the PTY library's kill gave it.
#[cfg(all(unix, feature = "pty"))]
const HANGUP_GRACE: std::time::Duration = std::time::Duration::from_millis(200);

/// Drop a PTY input writer without its end-of-file.
///
/// portable-pty's writer sends a newline and EOF when dropped, which would end
/// a shell that a live update hands to the next pmux server. The descriptor it
/// holds is a duplicate, so leaking the writer leaks one descriptor until exec
/// closes it.
#[cfg(feature = "pty")]
pub fn release_writer(writer: Box<dyn Write + Send>) {
    std::mem::forget(writer);
}

/// A program adopted after a live update: a child of this process known only
/// by pid.
#[cfg(all(unix, feature = "pty"))]
#[derive(Debug)]
struct AdoptedChild {
    pid: u32,
    status: Option<portable_pty::ExitStatus>,
}

#[cfg(all(unix, feature = "pty"))]
impl AdoptedChild {
    fn new(pid: u32) -> Self {
        Self { pid, status: None }
    }

    fn raw_pid(&self) -> std::io::Result<libc::pid_t> {
        libc::pid_t::try_from(self.pid).map_err(|_| std::io::Error::other("child pid out of range"))
    }

    fn reap(&mut self, flags: libc::c_int) -> std::io::Result<Option<portable_pty::ExitStatus>> {
        use std::os::unix::process::ExitStatusExt;

        if let Some(status) = &self.status {
            return Ok(Some(status.clone()));
        }
        let pid = self.raw_pid()?;
        let mut raw = 0;
        loop {
            // SAFETY: waitpid writes the status into `raw`.
            let result = unsafe { libc::waitpid(pid, &mut raw, flags) };
            if result == 0 {
                return Ok(None);
            }
            if result == pid {
                let status: portable_pty::ExitStatus =
                    std::process::ExitStatus::from_raw(raw).into();
                self.status = Some(status.clone());
                return Ok(Some(status));
            }
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }
}

#[cfg(all(unix, feature = "pty"))]
impl portable_pty::ChildKiller for AdoptedChild {
    fn kill(&mut self) -> std::io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        let pid = self.raw_pid()?;
        // The same order as a spawned child: hang up, give it a moment, then kill.
        // SAFETY: plain signal sends to a pid this process owns as a child.
        unsafe { libc::kill(pid, libc::SIGHUP) };
        for _ in 0..10 {
            if self.reap(libc::WNOHANG)?.is_some() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        unsafe { libc::kill(pid, libc::SIGKILL) };
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(AdoptedKiller { pid: self.pid })
    }
}

#[cfg(all(unix, feature = "pty"))]
impl Child for AdoptedChild {
    fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
        self.reap(libc::WNOHANG)
    }

    fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
        loop {
            if let Some(status) = self.reap(0)? {
                return Ok(status);
            }
        }
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.pid)
    }
}

#[cfg(all(unix, feature = "pty"))]
#[derive(Debug)]
struct AdoptedKiller {
    pid: u32,
}

#[cfg(all(unix, feature = "pty"))]
impl portable_pty::ChildKiller for AdoptedKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        let pid = libc::pid_t::try_from(self.pid)
            .map_err(|_| std::io::Error::other("child pid out of range"))?;
        // SAFETY: plain signal send.
        if unsafe { libc::kill(pid, libc::SIGHUP) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(AdoptedKiller { pid: self.pid })
    }
}

#[cfg(feature = "pty")]
impl Drop for PtySession {
    fn drop(&mut self) {
        // Only kill if not already reaped (wait-then-Drop must not
        // signal a recycled PID).
        self.kill_and_reap();
    }
}

#[cfg(all(unix, feature = "pty"))]
fn unread_input_bytes_on_tty(tty_name: &Path) -> Option<usize> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(tty_name.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is a NUL-terminated path; `O_NOCTTY` avoids acquiring a
    // controlling terminal, `O_NONBLOCK` avoids carrier waits, and `O_CLOEXEC`
    // avoids descriptor leaks across concurrent spawns.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return None;
    }
    // SAFETY: `raw_fd` is a newly opened descriptor owned exclusively here.
    let slave_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut queued: libc::c_int = 0;
    // SAFETY: `slave_fd` is an open descriptor and `queued` matches `FIONREAD`'s `c_int*` arg.
    let rc = unsafe { libc::ioctl(slave_fd.as_raw_fd(), libc::FIONREAD as _, &mut queued) };
    if rc != 0 {
        return None;
    }
    usize::try_from(queued).ok()
}

#[cfg(all(test, feature = "pty"))]
mod from_parts_tests {
    use super::PtySession;
    use portable_pty::{Child, ChildKiller, ExitStatus, MasterPty, PtySize};
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Shared {
        output: Vec<u8>,
        input: Vec<u8>,
        size: Option<PtySize>,
        kills: u32,
        /// The pid the program reports; 4242 when unset.
        pid: Option<u32>,
    }

    struct FakeMaster(Arc<Mutex<Shared>>);

    struct SharedWriter(Arc<Mutex<Shared>>);
    impl Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().input.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl MasterPty for FakeMaster {
        fn resize(&self, size: PtySize) -> Result<(), anyhow::Error> {
            self.0.lock().unwrap().size = Some(size);
            Ok(())
        }
        fn get_size(&self) -> Result<PtySize, anyhow::Error> {
            Ok(self.0.lock().unwrap().size.unwrap_or_default())
        }
        fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>, anyhow::Error> {
            Ok(Box::new(std::io::Cursor::new(
                self.0.lock().unwrap().output.clone(),
            )))
        }
        fn take_writer(&self) -> Result<Box<dyn Write + Send>, anyhow::Error> {
            Ok(Box::new(SharedWriter(self.0.clone())))
        }
        #[cfg(unix)]
        fn process_group_leader(&self) -> Option<libc::pid_t> {
            None
        }
        #[cfg(unix)]
        fn as_raw_fd(&self) -> Option<portable_pty::unix::RawFd> {
            None
        }
        #[cfg(unix)]
        fn tty_name(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    #[derive(Debug)]
    struct FakeChild(Arc<Mutex<Shared>>);
    impl std::fmt::Debug for Shared {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Shared")
        }
    }
    impl ChildKiller for FakeChild {
        fn kill(&mut self) -> std::io::Result<()> {
            self.0.lock().unwrap().kills += 1;
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(FakeChild(self.0.clone()))
        }
    }
    impl Child for FakeChild {
        fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
            let killed = self.0.lock().unwrap().kills > 0;
            Ok(killed.then(|| ExitStatus::with_exit_code(1)))
        }
        fn wait(&mut self) -> std::io::Result<ExitStatus> {
            Ok(ExitStatus::with_exit_code(1))
        }
        fn process_id(&self) -> Option<u32> {
            Some(self.0.lock().unwrap().pid.unwrap_or(4242))
        }
        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    fn session(shared: &Arc<Mutex<Shared>>) -> PtySession {
        PtySession::from_parts(
            Box::new(FakeMaster(shared.clone())),
            Box::new(FakeChild(shared.clone())),
        )
        .unwrap()
    }

    #[test]
    fn a_session_from_parts_reads_writes_and_resizes_through_them() {
        let shared = Arc::new(Mutex::new(Shared {
            output: b"from the holder".to_vec(),
            ..Shared::default()
        }));
        let mut pty = session(&shared);
        let mut read = Vec::new();
        pty.take_reader().unwrap().read_to_end(&mut read).unwrap();
        assert_eq!(read, b"from the holder");
        pty.take_input_writer().unwrap().write_all(b"ls\r").unwrap();
        assert_eq!(shared.lock().unwrap().input, b"ls\r");
        let size = PtySize {
            rows: 30,
            cols: 100,
            pixel_width: 800,
            pixel_height: 600,
        };
        pty.resize(size).unwrap();
        assert_eq!(shared.lock().unwrap().size, Some(size));
        assert_eq!(pty.process_id(), Some(4242));
    }

    /// The pid of a program that lives elsewhere means nothing here and may be
    /// any local process. Ending the session must go through the program's own
    /// kill, never a signal to that pid.
    #[cfg(unix)]
    #[test]
    fn dropping_a_session_from_parts_never_signals_the_pid_it_reports() {
        let mut bystander =
            prismattyc_process::spawn(std::process::Command::new("sleep").arg("30"))
                .expect("start a bystander");
        let shared = Arc::new(Mutex::new(Shared {
            pid: Some(bystander.id()),
            ..Shared::default()
        }));
        drop(session(&shared));
        let survived = bystander.try_wait().unwrap().is_none();
        let _ = bystander.kill();
        let _ = bystander.wait();
        assert!(
            survived,
            "the session signalled the pid its program reported"
        );
        assert_eq!(shared.lock().unwrap().kills, 1);
    }

    #[test]
    fn dropping_a_session_from_parts_kills_the_program_once_unless_abandoned() {
        let shared = Arc::new(Mutex::new(Shared::default()));
        drop(session(&shared));
        assert_eq!(shared.lock().unwrap().kills, 1);

        let kept = Arc::new(Mutex::new(Shared::default()));
        assert_eq!(session(&kept).abandon(), Some(4242));
        assert_eq!(
            kept.lock().unwrap().kills,
            0,
            "a handed-off program keeps running"
        );

        let released = Arc::new(Mutex::new(Shared::default()));
        let mut pty = session(&released);
        assert_eq!(pty.release_program(), Some(4242));
        drop(pty);
        assert_eq!(
            released.lock().unwrap().kills,
            0,
            "a released program keeps running"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prismattyc_core::Cursor;
    use std::sync::Mutex;

    static TERMINFO_ENV_LOCK: Mutex<()> = Mutex::new(());

    /// True if `pid` still exists. Linux uses `/proc`; other Unix uses `kill -0`.
    #[cfg(all(unix, feature = "pty"))]
    fn test_pid_alive(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        {
            std::path::Path::new(&format!("/proc/{pid}")).exists()
        }
        #[cfg(not(target_os = "linux"))]
        {
            prismattyc_process::status(
                std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null()),
            )
            .is_ok_and(|status| status.success())
        }
    }

    fn row_text(emulator: &Emulator, row: usize) -> String {
        emulator
            .screen()
            .row(row)
            .unwrap()
            .iter()
            .map(|cell| cell.character)
            .collect()
    }

    #[test]
    fn feed_bel_sets_pending_bell() {
        let mut emulator = Emulator::new(8, 1, 0);
        assert!(!emulator.take_pending_bell());
        let _ = emulator.feed(b"hi\x07there");
        assert!(emulator.take_pending_bell());
        assert!(!emulator.take_pending_bell());
    }

    #[test]
    fn parses_text_cursor_motion_and_erasure() {
        let mut emulator = Emulator::new(8, 2, 10);
        let _ = emulator.feed(b"hello\r\nworld\x1b[2D\x1b[K");
        assert_eq!(row_text(&emulator, 0), "hello   ");
        assert_eq!(row_text(&emulator, 1), "wor     ");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 1, column: 3 });
    }

    #[test]
    fn parses_basic_sgr_attributes_and_colors() {
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[1;31;44mX\x1b[0mY");
        let row = emulator.screen().row(0).unwrap();
        assert!(row[0].style.bold);
        assert_eq!(row[0].style.foreground, Color::Ansi(1));
        assert_eq!(row[0].style.background, Color::Ansi(4));
        assert_eq!(row[1].style, Style::default());
    }

    #[test]
    fn parses_256_and_truecolor_sgr() {
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38;5;196mA\x1b[48;2;10;20;30mB");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(row[0].style.foreground, Color::Indexed(196));
        assert_eq!(
            row[1].style.background,
            Color::Rgb {
                r: 10,
                g: 20,
                b: 30
            }
        );
    }

    #[test]
    fn parses_truecolor_sgr_colon_subparams() {
        // ISO/xterm with colorspace Pi=0: CSI 38:2:0:R:G:B m
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38:2:0:10:20:30mA");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb {
                r: 10,
                g: 20,
                b: 30
            },
            "ISO colon truecolor with colorspace Pi=0"
        );

        // Empty colorspace 38:2::R:G:B — VTE flattens empty subparam as 0 → [38,2,0,r,g,b]
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38:2::255:0:0mB");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb { r: 255, g: 0, b: 0 },
            "colon empty colorspace flattens to Pi=0 then RGB"
        );

        // Colon without colorspace (exactly 3 components after mode 2)
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38:2:1:2:3mC");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb { r: 1, g: 2, b: 3 },
            "colon truecolor without colorspace"
        );

        // Semicolon form must keep working
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38;2;1;2;3mD");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb { r: 1, g: 2, b: 3 },
            "semicolon truecolor 38;2;r;g;b"
        );

        // Incomplete RGB must not reinterpret leftovers as bold/red
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[0m\x1b[38;2;1;31mE");
        let row = emulator.screen().row(0).unwrap();
        assert!(
            !row[0].style.bold,
            "truncated truecolor must not apply bold"
        );
        assert_eq!(
            row[0].style.foreground,
            Color::Default,
            "truncated 38;2;R;G must not apply R/G as SGR colors"
        );

        // Background ISO form with colorspace
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[48:2:0:10:20:30mF");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.background,
            Color::Rgb {
                r: 10,
                g: 20,
                b: 30
            },
            "ISO colon truecolor background with colorspace"
        );
    }

    #[test]
    fn truecolor_semicolon_then_bold_does_not_consume_trailing_sgr_as_rgb() {
        // Classic: CSI 38;2;10;20;30;1 m  → RGB(10,20,30) + bold
        // Bug if flat-tail ≥4 treats as Pi:R:G:B → RGB(20,30,1), no bold.
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38;2;10;20;30;1mX");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb {
                r: 10,
                g: 20,
                b: 30
            },
            "semicolon RGB must not treat trailing SGR as colorspace RGB"
        );
        assert!(row[0].style.bold, "trailing SGR 1 must still apply bold");
    }

    #[test]
    fn truecolor_semicolon_fg_then_bg_chain() {
        // CSI 38;2;10;20;30;48;2;1;2;3 m → fg RGB(10,20,30) and bg RGB(1,2,3)
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38;2;10;20;30;48;2;1;2;3mX");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb {
                r: 10,
                g: 20,
                b: 30
            },
            "semicolon fg truecolor in fg+bg chain"
        );
        assert_eq!(
            row[0].style.background,
            Color::Rgb { r: 1, g: 2, b: 3 },
            "semicolon bg truecolor in fg+bg chain"
        );
    }

    #[test]
    fn underline_color_sgr_58_and_59() {
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[58:2:1:2:3mA");
        assert_eq!(
            emulator.screen().row(0).unwrap()[0].style.underline_color,
            Color::Rgb { r: 1, g: 2, b: 3 }
        );
        let _ = emulator.feed(b"\x1b[0m\x1b[58;5;9mB");
        assert_eq!(
            emulator.screen().row(0).unwrap()[1].style.underline_color,
            Color::Indexed(9)
        );
        let _ = emulator.feed(b"\x1b[59mC");
        assert_eq!(
            emulator.screen().row(0).unwrap()[2].style.underline_color,
            Color::Default
        );
        let _ = emulator.feed(b"\x1b[0m\x1b[58;2;4;5;6mD");
        assert_eq!(
            emulator.screen().row(0).unwrap()[3].style.underline_color,
            Color::Rgb { r: 4, g: 5, b: 6 }
        );
    }

    #[test]
    fn underline_style_sgr_variants_and_resets() {
        let mut emulator = Emulator::new(8, 1, 0);
        let _ = emulator.feed(b"\x1b[4mA\x1b[4:2mB\x1b[4:3mC\x1b[4:4mD\x1b[4:5mE\x1b[4:0mF");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(row[0].style.underline_style, UnderlineStyle::Single);
        assert_eq!(row[1].style.underline_style, UnderlineStyle::Double);
        assert_eq!(row[2].style.underline_style, UnderlineStyle::Curly);
        assert_eq!(row[3].style.underline_style, UnderlineStyle::Dotted);
        assert_eq!(row[4].style.underline_style, UnderlineStyle::Dashed);
        assert_eq!(row[5].style.underline_style, UnderlineStyle::None);
        assert!(!row[5].style.underline);

        let _ = emulator.feed(b"\x1b[4:3mG\x1b[24mH");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(row[6].style.underline_style, UnderlineStyle::Curly);
        assert_eq!(row[7].style.underline_style, UnderlineStyle::None);
        assert!(!row[7].style.underline);
    }

    #[test]
    fn truecolor_colon_with_trailing_bold() {
        // Colon without Pi + trailing bold: CSI 38:2:1:2:3;1 m
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38:2:1:2:3;1mX");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb { r: 1, g: 2, b: 3 },
            "colon no-Pi RGB with trailing bold"
        );
        assert!(row[0].style.bold, "trailing SGR 1 after colon truecolor");

        // ISO with Pi + trailing bold: CSI 38:2:0:10:20:30;1 m
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b[38:2:0:10:20:30;1mY");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(
            row[0].style.foreground,
            Color::Rgb {
                r: 10,
                g: 20,
                b: 30
            },
            "ISO Pi colon RGB with trailing bold"
        );
        assert!(row[0].style.bold, "trailing SGR 1 after ISO Pi truecolor");
    }

    #[test]
    fn child_input_reset_cancels_partial_sequence_and_preserves_saved_text() {
        let mut emulator = Emulator::new(40, 4, 100);
        emulator.feed(b"saved output\r\n\x1b[?1000;1002;1003;1004;1006;2004;7700h\x1b[?");
        emulator.reset_input_reporting();
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Off);
        assert!(!emulator.mouse_sgr());
        assert!(!emulator.mouse_wheel_only());
        assert!(!emulator.focus_report());
        assert!(!emulator.bracketed_paste());
        emulator.feed(b"new shell");
        let mut rows = Vec::new();
        for row in 0..2 {
            let mut text = String::new();
            for cell in emulator.screen().view_row(row).unwrap() {
                cell.write_grapheme_into(&mut text);
            }
            rows.push(text.trim_end().to_owned());
        }
        assert_eq!(rows, ["saved output", "new shell"]);
    }

    #[test]
    fn bracketed_paste_mode_tracks_decset_2004() {
        let mut emulator = Emulator::new(4, 1, 0);
        assert!(!emulator.bracketed_paste());
        let _ = emulator.feed(b"\x1b[?2004h");
        assert!(emulator.bracketed_paste());
        let _ = emulator.feed(b"\x1b[?2004l");
        assert!(!emulator.bracketed_paste());
    }

    /// mouse input: DECSET 1000/1002/1003/1006 are stored; highest tracking wins.
    #[test]
    fn app_mouse_private_modes_are_tracked() {
        let mut emulator = Emulator::new(40, 10, 0);
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Off);
        assert!(!emulator.mouse_sgr());

        let _ = emulator.feed(b"\x1b[?1000h");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Click);

        let _ = emulator.feed(b"\x1b[?1002h\x1b[?1006h");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Drag);
        assert!(emulator.mouse_sgr());

        let _ = emulator.feed(b"\x1b[?1003h");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Any);

        // Clearing only 1003 demotes to Drag while 1002 remains.
        let _ = emulator.feed(b"\x1b[?1003l");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Drag);

        let _ = emulator.feed(b"\x1b[?1002l\x1b[?1000l\x1b[?1006l");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Off);
        assert!(!emulator.mouse_sgr());

        let _ = emulator.feed(b"\x1b[?7700h\x1b[?1006h");
        assert!(emulator.mouse_wheel_only());
        assert!(emulator.reports_app_wheel());
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Off);
        let _ = emulator.feed(b"\x1b[?7700l");
        assert!(!emulator.mouse_wheel_only());
        assert!(!emulator.reports_app_wheel());

        // 1015 accepted as no-op encoding; must not break paste mode.
        let _ = emulator.feed(b"\x1b[?1015h\x1b[?2004h");
        assert!(emulator.bracketed_paste());
        assert!(
            emulator.take_pending_replies().is_empty(),
            "mouse modes must not enqueue DSR/mouse reports"
        );
        let _ = emulator.feed(b"ok");
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(row[0].character, 'o');
        assert_eq!(row[1].character, 'k');
    }

    #[test]
    fn ris_clears_mouse_tracking_modes() {
        let mut emulator = Emulator::new(4, 2, 0);
        let _ = emulator.feed(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?7700h");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Drag);
        assert!(emulator.mouse_sgr());
        assert!(emulator.mouse_wheel_only());
        let _ = emulator.feed(b"\x1bc");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Off);
        assert!(!emulator.mouse_sgr());
        assert!(!emulator.mouse_wheel_only());
    }

    #[test]
    fn ris_restores_cursor_visible() {
        let mut emulator = Emulator::new(4, 2, 0);
        let _ = emulator.feed(b"\x1b[?25l");
        assert!(!emulator.cursor_visible());
        let _ = emulator.feed(b"\x1bc");
        assert!(
            emulator.cursor_visible(),
            "RIS must restore DECTCEM default visible"
        );
    }

    #[test]
    fn focus_report_mode_tracks_decset_1004() {
        let mut emulator = Emulator::new(4, 2, 0);
        assert!(!emulator.focus_report());
        let _ = emulator.feed(b"\x1b[?1004h");
        assert!(emulator.focus_report());
        let _ = emulator.feed(b"\x1b[?1004l");
        assert!(!emulator.focus_report());
        let _ = emulator.feed(b"\x1b[?1004h\x1bc");
        assert!(!emulator.focus_report(), "RIS must clear focus reporting");
    }

    #[test]
    fn kitty_keyboard_push_pop_set_and_query() {
        let mut emulator = Emulator::new(4, 2, 0);
        assert_eq!(emulator.keyboard_flags(), 0);
        // Quickstart: CSI > 1 u → push 0, set disambiguate
        let _ = emulator.feed(b"\x1b[>1u");
        assert_eq!(emulator.keyboard_flags(), KITTY_DISAMBIGUATE);
        // Query
        let _ = emulator.feed(b"\x1b[?u");
        assert_eq!(emulator.take_pending_replies(), vec![b"\x1b[?1u".to_vec()]);
        // Set replace to report-all | disambiguate
        let _ = emulator.feed(b"\x1b[=9u");
        assert_eq!(
            emulator.keyboard_flags(),
            KITTY_DISAMBIGUATE | KITTY_REPORT_ALL
        );
        // Mode 2: set event-types bit without clearing others
        let _ = emulator.feed(b"\x1b[=2;2u");
        assert_eq!(
            emulator.keyboard_flags(),
            KITTY_DISAMBIGUATE | KITTY_EVENT_TYPES | KITTY_REPORT_ALL
        );
        // Pop → back to 0 (what was under the push)
        let _ = emulator.feed(b"\x1b[<u");
        assert_eq!(emulator.keyboard_flags(), 0);
    }

    #[test]
    fn kitty_keyboard_alt_screen_has_independent_stack() {
        let mut emulator = Emulator::new(4, 2, 0);
        let _ = emulator.feed(b"\x1b[>1u");
        assert_eq!(emulator.keyboard_flags(), KITTY_DISAMBIGUATE);
        let _ = emulator.feed(b"\x1b[?1049h");
        assert_eq!(emulator.keyboard_flags(), 0, "alt stack starts clear");
        let _ = emulator.feed(b"\x1b[>8u");
        assert_eq!(emulator.keyboard_flags(), KITTY_REPORT_ALL);
        let _ = emulator.feed(b"\x1b[?1049l");
        assert_eq!(
            emulator.keyboard_flags(),
            KITTY_DISAMBIGUATE,
            "primary stack preserved across alt"
        );
    }

    #[test]
    fn ris_clears_kitty_keyboard_flags() {
        let mut emulator = Emulator::new(4, 2, 0);
        let _ = emulator.feed(b"\x1b[>1u\x1bc");
        assert_eq!(emulator.keyboard_flags(), 0);
    }

    #[test]
    fn modify_other_keys_tracks_xterm_mode_and_resets_on_ris() {
        let mut emulator = Emulator::new(4, 2, 0);
        assert_eq!(emulator.modify_other_keys(), 0);

        let _ = emulator.feed(b"\x1b[>4;1m");
        assert_eq!(emulator.modify_other_keys(), 1);
        let _ = emulator.feed(b"\x1b[>4;2m");
        assert_eq!(emulator.modify_other_keys(), 2);
        let _ = emulator.feed(b"\x1b[>4;3m");
        assert_eq!(emulator.modify_other_keys(), 3);

        // Unsupported levels do not silently clamp into a supported mode.
        let _ = emulator.feed(b"\x1b[>4;9m");
        assert_eq!(emulator.modify_other_keys(), 3);
        let _ = emulator.feed(b"\x1b[>4;0m");
        assert_eq!(emulator.modify_other_keys(), 0);
        let _ = emulator.feed(b"\x1b[>4;2m\x1bc");
        assert_eq!(emulator.modify_other_keys(), 0, "RIS resets xterm modes");
    }

    #[test]
    fn modify_other_keys_is_preserved_in_emulator_state() {
        let mut emulator = Emulator::new(4, 2, 0);
        let _ = emulator.feed(b"\x1b[>4;2m");
        let snapshot = emulator.export_state().expect("parser boundary");
        assert_eq!(snapshot.modify_other_keys, 2);

        let restored = Emulator::import_state(snapshot).expect("valid state");
        assert_eq!(restored.modify_other_keys(), 2);
    }

    #[test]
    fn cursor_keys_app_tracks_decckm_and_resets() {
        let mut emulator = Emulator::new(4, 2, 0);
        assert!(!emulator.cursor_keys_app());
        let _ = emulator.feed(b"\x1b[?1h");
        assert!(emulator.cursor_keys_app(), "CSI ? 1 h sets DECCKM");
        let _ = emulator.feed(b"\x1b[?1l");
        assert!(!emulator.cursor_keys_app(), "CSI ? 1 l clears DECCKM");
        // Combined with another private mode in one CSI.
        let _ = emulator.feed(b"\x1b[?1;25h");
        assert!(emulator.cursor_keys_app());
        assert!(emulator.cursor_visible());

        let snapshot = emulator.export_state().expect("parser boundary");
        assert!(snapshot.cursor_keys_app);
        let restored = Emulator::import_state(snapshot).expect("valid state");
        assert!(restored.cursor_keys_app());

        let mut value = serde_json::to_value(emulator.export_state().unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("cursor_keys_app");
        let omitted: EmulatorStateV1 = serde_json::from_value(value).unwrap();
        assert!(
            !omitted.cursor_keys_app,
            "snapshots from before DECCKM load with the mode off"
        );

        let _ = emulator.feed(b"\x1b[!p");
        assert!(!emulator.cursor_keys_app(), "DECSTR clears DECCKM");
        let _ = emulator.feed(b"\x1b[?1h\x1bc");
        assert!(!emulator.cursor_keys_app(), "RIS clears DECCKM");
    }

    #[test]
    fn decom_private_mode_tracks_and_affects_cup_cpr() {
        let mut emulator = Emulator::new(10, 6, 0);
        assert!(!emulator.screen().origin_mode());
        // DECSTBM rows 2..4 (1-based), then DECOM on, CUP 1;1 → absolute row 2.
        let _ = emulator.feed(b"\x1b[2;4r\x1b[?6h\x1b[1;1H");
        assert!(emulator.screen().origin_mode());
        assert_eq!(
            emulator.screen().cursor(),
            prismattyc_core::Cursor { row: 1, column: 0 }
        );
        let _ = emulator.feed(b"\x1b[6n");
        let replies = emulator.take_pending_replies();
        assert_eq!(replies, vec![b"\x1b[1;1R".to_vec()], "CPR origin-relative");
        let _ = emulator.feed(b"\x1b[?6l\x1b[1;1H");
        assert!(!emulator.screen().origin_mode());
        assert_eq!(
            emulator.screen().cursor(),
            prismattyc_core::Cursor { row: 0, column: 0 }
        );
    }

    #[test]
    fn soft_reset_preserves_mouse_tracking_modes() {
        let mut emulator = Emulator::new(4, 2, 0);
        let _ = emulator.feed(b"\x1b[?1000h\x1b[?1006h");
        let _ = emulator.feed(b"\x1b[!p");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Click);
        assert!(emulator.mouse_sgr());
    }

    // claim polish: DECSTR restores DECOM/DECAWM/DECTCEM/focus defaults
    /// but keeps app mouse (editors soft-reset mid-session).
    #[test]
    fn soft_reset_restores_claimed_modes_keeps_mouse() {
        let mut emulator = Emulator::new(10, 6, 0);
        let _ = emulator.feed(
            b"\x1b[2;4r\x1b[?6h\x1b[?7l\x1b[?25l\x1b[?1h\x1b[?1004h\x1b[?1000h\x1b[?1006h\x1b[?2004h",
        );
        assert!(emulator.screen().origin_mode());
        assert!(!emulator.screen().autowrap());
        assert!(!emulator.cursor_visible());
        assert!(emulator.cursor_keys_app());
        assert!(emulator.focus_report());
        assert!(emulator.bracketed_paste());
        let _ = emulator.feed(b"\x1b[!p");
        assert!(!emulator.screen().origin_mode(), "DECSTR clears DECOM");
        assert!(emulator.screen().autowrap(), "DECSTR restores DECAWM");
        assert!(emulator.cursor_visible(), "DECSTR restores DECTCEM");
        assert!(!emulator.cursor_keys_app(), "DECSTR clears DECCKM");
        assert!(!emulator.focus_report(), "DECSTR clears focus report");
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Click);
        assert!(
            emulator.mouse_sgr(),
            "DECSTR keeps mouse (mouse input soft path)"
        );
        assert!(
            emulator.bracketed_paste(),
            "DECSTR keeps bracketed paste (RIS clears it)"
        );
    }

    /// RIS clears every claimed private mode that apps leave stuck after TUIs.
    #[test]
    fn ris_clears_claimed_private_modes() {
        let mut emulator = Emulator::new(10, 6, 20);
        let _ = emulator.feed(
            b"\x1b[2;4r\x1b[?6h\x1b[?7l\x1b[?25l\x1b[?1h\x1b[?1004h\x1b[?1000h\x1b[?1006h\x1b[?2004hMAIN\r\n",
        );
        assert!(emulator.screen().origin_mode());
        assert!(!emulator.screen().autowrap());
        assert!(!emulator.cursor_visible());
        assert!(emulator.cursor_keys_app());
        assert!(emulator.focus_report());
        assert!(emulator.bracketed_paste());
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Click);
        let _ = emulator.feed(b"\x1bc");
        assert!(!emulator.screen().origin_mode());
        assert!(emulator.screen().autowrap());
        assert!(emulator.cursor_visible());
        assert!(!emulator.cursor_keys_app());
        assert!(!emulator.focus_report());
        assert!(!emulator.bracketed_paste());
        assert_eq!(emulator.mouse_tracking(), MouseTracking::Off);
        assert!(!emulator.mouse_sgr());
        assert_eq!(emulator.screen().cursor(), Cursor { row: 0, column: 0 });
    }

    #[test]
    fn cursor_visibility_tracks_dectcem_25() {
        let mut emulator = Emulator::new(4, 1, 0);
        assert!(emulator.cursor_visible(), "DECTCEM defaults to visible");
        let _ = emulator.feed(b"\x1b[?25l");
        assert!(!emulator.cursor_visible());
        let _ = emulator.feed(b"\x1b[?25h");
        assert!(emulator.cursor_visible());
        // Combined private-mode params still track 25.
        let _ = emulator.feed(b"\x1b[?25;2004l");
        assert!(!emulator.cursor_visible());
        assert!(!emulator.bracketed_paste());
    }

    #[test]
    fn unsupported_sequences_do_not_leak_payload_text() {
        let mut emulator = Emulator::new(12, 1, 0);
        let _ = emulator.feed(b"left\x1b]0;title\x07right");
        assert_eq!(row_text(&emulator, 0), "leftright   ");
    }

    #[test]
    fn osc_titles_update_the_icon_label_and_window_title_independently() {
        let mut emulator = Emulator::new(12, 1, 0);
        let _ = emulator.feed(b"\x1b]0;hello;world\x07");
        assert_eq!(
            emulator.take_pending_title().as_deref(),
            Some("hello;world")
        );
        assert!(emulator.take_pending_title().is_none());
        assert_eq!(emulator.icon_title(), Some("hello;world"));
        let _ = emulator.feed(b"\x1b]2;tab\x1b\\");
        assert_eq!(emulator.take_pending_title().as_deref(), Some("tab"));
        assert_eq!(emulator.icon_title(), Some("hello;world"));
        let _ = emulator.feed(b"\x1b]1;new;icon\x9c");
        assert!(emulator.take_pending_title().is_none());
        assert_eq!(emulator.icon_title(), Some("new;icon"));
        let _ = emulator.feed(b"\x1b]1;\xff\x07");
        assert_eq!(emulator.icon_title(), Some("new;icon"));
        let _ = emulator.feed(b"\x1b]0;\x07");
        assert_eq!(emulator.take_pending_title().as_deref(), Some(""));
        assert_eq!(emulator.icon_title(), Some(""));
    }

    #[test]
    fn osc_pointer_shape_survives_a_snapshot_and_resets_independently_of_mouse_mode() {
        let mut emulator = Emulator::new(12, 1, 0);
        emulator.feed(b"\x1b[?1000h\x1b]22;hand2\x1b");
        assert_eq!(emulator.pointer_shape(), None);
        emulator.feed(b"\\\x1b]0;editor\x07\x1b]1;toolbar\x07");
        let state = emulator.export_state().unwrap();
        let snapshot = serde_json::to_vec(&state).unwrap();
        let mut client =
            Emulator::import_state(serde_json::from_slice(&snapshot).unwrap()).unwrap();
        assert_eq!(client.window_title(), Some("editor"));
        assert_eq!(client.icon_title(), Some("toolbar"));
        assert_eq!(client.pointer_shape(), Some(PointerShape::Pointer));
        client.feed(b"\x1b]22;\x07");
        assert_eq!(client.pointer_shape(), None);
        assert_eq!(client.mouse_tracking(), MouseTracking::Click);
        client.feed(b"\x1b]22;crosshair\x9c");
        assert_eq!(client.pointer_shape(), Some(PointerShape::Crosshair));
        client.feed(b"\x1bc");
        assert_eq!(client.pointer_shape(), None);
    }

    #[test]
    fn classic_path_does_not_collect_apc() {
        let mut emulator = Emulator::new(16, 1, 0);
        assert!(!emulator.collects_apc());
        let events = emulator.feed(b"left\x1b_Prismattyc;cap;q;id=1;max=0.1\x1b\\right");
        assert!(events.is_empty());
        // VTE swallows APC; classic grid only sees surrounding text.
        assert_eq!(row_text(&emulator, 0), "leftright       ");
    }

    #[test]
    fn experimental_apc_bodies_are_collected_without_leaking_into_the_grid() {
        let mut emulator = Emulator::new_experimental(16, 1, 0);
        assert!(emulator.collects_apc());
        let events = emulator.feed(b"left\x1b_Prismattyc;cap;q;id=1;max=0.1\x1b\\right");
        assert_eq!(row_text(&emulator, 0), "leftright       ");
        assert_eq!(events.len(), 1);
        assert!(
            matches!(&events[0], CollectedApc::Body(body) if body.starts_with("Prismattyc;cap;q"))
        );
    }

    #[test]
    fn alternate_screen_switches_buffers() {
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"MAIN");
        let _ = emulator.feed(b"\x1b[?1049h");
        assert!(emulator.screen().alt_active());
        let _ = emulator.feed(b"ALT!");
        assert_eq!(row_text(&emulator, 0), "ALT!");
        let _ = emulator.feed(b"\x1b[?1049l");
        assert!(!emulator.screen().alt_active());
        assert_eq!(row_text(&emulator, 0), "MAIN");
    }

    #[test]
    fn decstbm_is_accepted_without_leaking() {
        let mut emulator = Emulator::new(4, 4, 0);
        let _ = emulator.feed(b"\x1b[2;3r\x1b[2;1Habcd");
        let joined: String = (0..4).map(|r| row_text(&emulator, r)).collect();
        assert!(!joined.contains('['));
        assert!(joined.contains('a') || joined.contains('b'));
    }

    #[test]
    fn esc_m_reverse_index_scrolls_decstbm_region_down() {
        // Fill rows 0..=3 with a/b/c/d, set region rows 1..=2, cursor at top margin, ESC M.
        let mut emulator = Emulator::new(1, 4, 0);
        let _ = emulator.feed(b"a\r\nb\r\nc\r\nd");
        let _ = emulator.feed(b"\x1b[2;3r"); // DECSTBM rows 2..3 (1-based)
        let _ = emulator.feed(b"\x1b[2;1H"); // cursor to top of region
        let _ = emulator.feed(b"\x1bM"); // RI
        assert_eq!(row_text(&emulator, 0), "a");
        assert_eq!(row_text(&emulator, 1), " "); // blank at top of region
        assert_eq!(row_text(&emulator, 2), "b");
        assert_eq!(row_text(&emulator, 3), "d"); // below region preserved
        assert_eq!(emulator.screen().cursor().row, 1);
    }

    #[test]
    fn csi_d_vpa_with_cha_positions_write() {
        // terminfo VPA+CHA: CSI 10 d + CSI 5 G → zero-based (9, 4).
        let mut emulator = Emulator::new(10, 12, 0);
        let _ = emulator.feed(b"\x1b[10d\x1b[5G*");
        assert_eq!(
            emulator.screen().cursor(),
            Cursor { row: 9, column: 5 },
            "after write, cursor advances one column from (9,4)"
        );
        assert_eq!(
            emulator.screen().row(9).unwrap()[4].character,
            '*',
            "VPA+CHA should place glyph at (9,4)"
        );
    }

    #[test]
    fn csi_il_dl_within_decstbm() {
        // 1-col × 4-row grid: fill a/b/c/d, DECSTBM rows 2–3, IL then DL.
        let mut emulator = Emulator::new(1, 4, 0);
        let _ = emulator.feed(b"a\r\nb\r\nc\r\nd");
        // DECSTBM 2;3, cursor to row 2 col 1, insert one line.
        let _ = emulator.feed(b"\x1b[2;3r\x1b[2;1H\x1b[L");
        assert_eq!(row_text(&emulator, 0), "a");
        assert_eq!(row_text(&emulator, 1), " ");
        assert_eq!(row_text(&emulator, 2), "b");
        assert_eq!(row_text(&emulator, 3), "d");
        // Delete the blank line at cursor (row 2): region becomes b + blank.
        let _ = emulator.feed(b"\x1b[M");
        assert_eq!(row_text(&emulator, 0), "a");
        assert_eq!(row_text(&emulator, 1), "b");
        assert_eq!(row_text(&emulator, 2), " ");
        assert_eq!(row_text(&emulator, 3), "d");
    }

    #[test]
    fn csi_il_param_zero_defaults_to_one() {
        let mut emulator = Emulator::new(1, 3, 0);
        let _ = emulator.feed(b"a\r\nb\r\nc\x1b[1;1H\x1b[0L");
        assert_eq!(row_text(&emulator, 0), " ");
        assert_eq!(row_text(&emulator, 1), "a");
        assert_eq!(row_text(&emulator, 2), "b");
    }

    #[test]
    fn csi_dl_blanks_use_current_sgr() {
        let mut emulator = Emulator::new(2, 3, 0);
        let _ = emulator.feed(b"aa\r\nbb\r\ncc\x1b[1;1H\x1b[1;41m\x1b[M");
        assert_eq!(row_text(&emulator, 0), "bb");
        assert_eq!(row_text(&emulator, 1), "cc");
        assert_eq!(row_text(&emulator, 2), "  ");
        let cell = &emulator.screen().row(2).unwrap()[0];
        assert!(cell.style.bold);
        assert_eq!(cell.style.background, Color::Ansi(1));
    }

    #[test]
    fn csi_su_sd_within_decstbm() {
        // 1-col × 4-row: a/b/c/d, DECSTBM 2;3, CSI S then CSI T.
        let mut emulator = Emulator::new(1, 4, 0);
        let _ = emulator.feed(b"a\r\nb\r\nc\r\nd");
        let _ = emulator.feed(b"\x1b[2;3r"); // DECSTBM rows 2..3 (1-based)
        let _ = emulator.feed(b"\x1b[S"); // SU 1
        assert_eq!(row_text(&emulator, 0), "a");
        assert_eq!(row_text(&emulator, 1), "c");
        assert_eq!(row_text(&emulator, 2), " ");
        assert_eq!(row_text(&emulator, 3), "d");
        let _ = emulator.feed(b"\x1b[T"); // SD 1 — undo region scroll
        assert_eq!(row_text(&emulator, 0), "a");
        assert_eq!(row_text(&emulator, 1), " ");
        assert_eq!(row_text(&emulator, 2), "c");
        assert_eq!(row_text(&emulator, 3), "d");
    }

    #[test]
    fn csi_su_count_and_sd_default() {
        let mut emulator = Emulator::new(1, 5, 0);
        let _ = emulator.feed(b"a\r\nb\r\nc\r\nd\r\ne");
        // Full screen; SU 2 lines.
        let _ = emulator.feed(b"\x1b[2S");
        assert_eq!(row_text(&emulator, 0), "c");
        assert_eq!(row_text(&emulator, 1), "d");
        assert_eq!(row_text(&emulator, 2), "e");
        assert_eq!(row_text(&emulator, 3), " ");
        assert_eq!(row_text(&emulator, 4), " ");
        // Bare SD (default 1).
        let _ = emulator.feed(b"\x1b[T");
        assert_eq!(row_text(&emulator, 0), " ");
        assert_eq!(row_text(&emulator, 1), "c");
        assert_eq!(row_text(&emulator, 2), "d");
        assert_eq!(row_text(&emulator, 3), "e");
        assert_eq!(row_text(&emulator, 4), " ");
    }

    #[test]
    fn csi_t_multi_param_is_not_sd() {
        // xterm highlight-mouse form CSI Ps;Ps;Ps;Ps;Ps T must not scroll.
        let mut emulator = Emulator::new(1, 3, 0);
        let _ = emulator.feed(b"a\r\nb\r\nc");
        let before: Vec<String> = (0..3).map(|r| row_text(&emulator, r)).collect();
        let _ = emulator.feed(b"\x1b[1;2;3;4;5T");
        let after: Vec<String> = (0..3).map(|r| row_text(&emulator, r)).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn csi_ich_dch_ech() {
        // ICH (CSI @): insert blanks at cursor, shift right (right edge discarded).
        // 6-col: "abcdef", CUP 1;3 → col index 2, insert 1 → "ab cde".
        let mut emulator = Emulator::new(6, 1, 0);
        let _ = emulator.feed(b"abcdef\x1b[1;3H\x1b[@");
        assert_eq!(row_text(&emulator, 0), "ab cde");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 0, column: 2 });

        // DCH (CSI P): delete at cursor, shift left, blank tail.
        let mut emulator = Emulator::new(6, 1, 0);
        let _ = emulator.feed(b"abcdef\x1b[1;2H\x1b[2P");
        assert_eq!(row_text(&emulator, 0), "adef  ");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 0, column: 1 });

        // ECH (CSI X): erase without shifting.
        let mut emulator = Emulator::new(6, 1, 0);
        let _ = emulator.feed(b"abcdef\x1b[1;3H\x1b[2X");
        assert_eq!(row_text(&emulator, 0), "ab  ef");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 0, column: 2 });

        // Default param is 1 (CSI @ with no number).
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"wxyz\x1b[1;2H\x1b[@");
        assert_eq!(row_text(&emulator, 0), "w xy");
    }

    #[test]
    fn csi_3_j_clears_scrollback_via_erase_display() {
        // CSI 3 J maps to erase_display(3): viewport + scrollback.
        let mut emulator = Emulator::new(2, 1, 4);
        let _ = emulator.feed(b"abcdef");
        assert_eq!(emulator.screen().scrollback().len(), 2);
        assert_eq!(row_text(&emulator, 0), "ef");
        let epoch = emulator.screen().content_epoch();
        let _ = emulator.feed(b"\x1b[3J");
        assert_eq!(row_text(&emulator, 0), "  ");
        assert!(emulator.screen().scrollback().is_empty());
        assert!(emulator.screen().content_epoch() > epoch);
        // CSI 2 J clears viewport only (rebuild scrollback first from home).
        let _ = emulator.feed(b"\x1b[Habcdef");
        assert_eq!(emulator.screen().scrollback().len(), 2);
        let _ = emulator.feed(b"\x1b[2J");
        assert_eq!(row_text(&emulator, 0), "  ");
        assert_eq!(
            emulator.screen().scrollback().len(),
            2,
            "CSI 2 J must leave scrollback intact"
        );
    }

    #[test]
    fn damage_tracks_scroll_clear_wide_chars_and_cursor_moves_without_stale_cells() {
        let mut emulator = Emulator::new(6, 4, 8);
        let _ = emulator.take_damage();
        let _ = emulator.feed("A宽B".as_bytes());
        let continuation = (0..emulator.screen().columns())
            .find(|col| emulator.screen().view_cell(0, 0, *col).wide_cont)
            .expect("wide character occupies a continuation cell");
        let typed = emulator.take_damage();
        assert!(typed.is_cell_dirty(0, 0), "A");
        assert!(
            typed.is_cell_dirty(0, continuation),
            "wide continuation must be dirty or the next paint keeps the old cell"
        );
        assert!(
            !typed.is_cell_dirty(0, continuation + 3),
            "cells past the cursor stay clean"
        );
        assert!(!typed.is_cell_dirty(1, 0), "the next row is untouched");

        let before = emulator.screen().cursor();
        let _ = emulator.feed(b"\x1b[4;1H");
        let after = emulator.screen().cursor();
        let moved = emulator.take_damage();
        assert!(
            moved.is_cell_dirty(before.row, before.column),
            "old cursor cell {before:?}"
        );
        assert!(
            moved.is_cell_dirty(after.row, after.column),
            "new cursor cell {after:?}"
        );
        assert!(
            !moved.is_cell_dirty(1, 5),
            "a cursor move does not dirty an untouched cell"
        );
        assert!(moved.scroll_events().is_empty());

        let _ = emulator.feed(b"\n");
        let scrolled = emulator.take_damage();
        assert_eq!(scrolled.scroll_events().len(), 1);
        assert!(
            scrolled.is_cell_dirty(3, 0),
            "the blank row opened by the scroll is dirty"
        );
        assert!(
            !scrolled.is_cell_dirty(0, 1),
            "a cell that only moved by scrolling is not left dirty in its new row"
        );
        let _ = emulator.feed(b"\x1b[2J");
        let cleared = emulator.take_damage();
        assert_eq!(cleared.dirty_row_count(), 4);
        for row in 0..4 {
            for col in 0..6 {
                assert!(
                    cleared.is_cell_dirty(row, col),
                    "clear must dirty {row},{col}"
                );
            }
        }
        let _ = emulator.take_damage();
        assert_eq!(
            emulator.take_damage().dirty_cell_count(),
            0,
            "damage does not stick after it is taken"
        );
    }

    #[test]
    fn take_damage_after_key_newline_and_clear() {
        let mut emulator = Emulator::new(4, 3, 10);
        let _ = emulator.take_damage();
        let _ = emulator.feed(b"x");
        let key = emulator.take_damage();
        assert!(key.dirty_cell_count() <= 2);
        let _ = emulator.feed(b"\x1b[3;1Hxxxx");
        let _ = emulator.take_damage();
        let _ = emulator.feed(b"\n");
        let scroll = emulator.take_damage();
        assert_eq!(scroll.scroll_events().len(), 1);
        assert_eq!(scroll.scroll_events()[0].delta, 1);
        let _ = emulator.feed(b"\x1b[2J");
        let clear = emulator.take_damage();
        assert_eq!(clear.dirty_row_count(), 3);
    }

    #[test]
    fn soft_reset_csi_bang_p_resets_style_region_wrap_keeps_grid() {
        // DECSTR: CSI ! p — keep glyphs; clear SGR, DECSTBM, pending wrap.
        let mut emulator = Emulator::new(4, 3, 0);
        let _ = emulator.feed(b"ABCD\x1b[2;3r\x1b[1;31m\x1b[2;2H");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 1, column: 1 });
        assert_ne!(emulator.screen().style(), Style::default());
        let _ = emulator.feed(b"\x1b[!p");
        assert_eq!(emulator.screen().style(), Style::default());
        assert_eq!(
            emulator.screen().cursor(),
            Cursor { row: 1, column: 1 },
            "soft reset preserves cursor"
        );
        assert_eq!(row_text(&emulator, 0), "ABCD");
        // Full region again: LF at bottom scrolls entire screen.
        let _ = emulator.feed(b"\x1b[3;1H\n");
        assert_eq!(row_text(&emulator, 0).chars().next(), Some(' '));
    }

    #[test]
    fn ris_esc_c_leaves_alt_clears_modes_display_and_scrollback() {
        // RIS: leave 1049 alt, home, ED3 (viewport+scrollback), default SGR, clear paste.
        let mut emulator = Emulator::new(4, 2, 20);
        let _ = emulator.feed(b"MAIN\r\nLINE\r\nMORE\r\n");
        assert!(!emulator.screen().scrollback().is_empty());
        let _ = emulator.feed(b"\x1b[?1049h\x1b[1;33mALT!\x1b[?2004h\x1b[1;2r");
        assert!(emulator.screen().alt_active());
        assert!(emulator.bracketed_paste());
        assert_ne!(emulator.screen().style(), Style::default());
        let _ = emulator.feed(b"\x1bc");
        assert!(!emulator.screen().alt_active());
        assert!(!emulator.bracketed_paste());
        assert_eq!(emulator.screen().style(), Style::default());
        assert_eq!(emulator.screen().cursor(), Cursor { row: 0, column: 0 });
        // Primary restored then erased; scrollback wiped (RIS subset).
        assert_eq!(row_text(&emulator, 0), "    ");
        assert!(
            emulator.screen().scrollback().is_empty(),
            "RIS must clear primary scrollback"
        );
        assert_eq!(row_text(&emulator, 1), "    ");
    }

    #[test]
    fn ris_esc_c_on_primary_erases_without_alt() {
        let mut emulator = Emulator::new(4, 2, 0);
        let _ = emulator.feed(b"\x1b[1;41mTEXT\x1b[?2004h\x1bc");
        assert!(!emulator.bracketed_paste());
        assert_eq!(emulator.screen().style(), Style::default());
        assert_eq!(row_text(&emulator, 0), "    ");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 0, column: 0 });
    }

    #[test]
    fn resize_updates_dimensions() {
        let mut emulator = Emulator::new(8, 4, 0);
        let _ = emulator.feed(b"hello");
        emulator.resize(4, 2);
        assert_eq!(emulator.screen().columns(), 4);
        assert_eq!(emulator.screen().rows(), 2);
        assert!(row_text(&emulator, 0).starts_with("hell"));
    }

    #[test]
    fn csi_6_n_queues_cursor_position_report() {
        // Cursor at (0,0) → CPR `\x1b[1;1R`. No real PTY: host drains pending_replies.
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b[6n");
        let replies = emulator.take_pending_replies();
        assert_eq!(replies, vec![b"\x1b[1;1R".to_vec()]);
        assert!(emulator.take_pending_replies().is_empty());
    }

    #[test]
    fn csi_6_n_reports_current_cursor_after_cup() {
        let mut emulator = Emulator::new(80, 24, 0);
        // CUP row 3 col 5 (1-based) → zero-based (2, 4) → CPR 3;5
        let _ = emulator.feed(b"\x1b[3;5H\x1b[6n");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 2, column: 4 });
        let replies = emulator.take_pending_replies();
        assert_eq!(replies, vec![b"\x1b[3;5R".to_vec()]);
    }

    #[test]
    fn csi_5_n_queues_device_status_ok() {
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b[5n");
        assert_eq!(
            emulator.take_pending_replies(),
            vec![b"\x1b[0n".to_vec()],
            "CSI 5 n → status ready"
        );
    }

    #[cfg(feature = "pty")]
    #[test]
    fn pty_size_with_cell_pixels_is_window_not_per_cell() {
        let size = pty_size_with_cell_pixels(80, 24, 10, 23);
        assert_eq!(size.cols, 80);
        assert_eq!(size.rows, 24);
        assert_eq!(size.pixel_width, 800);
        assert_eq!(size.pixel_height, 552);
        let tiny = pty_size_with_cell_pixels(80, 24, 0, 0);
        assert_eq!(tiny.pixel_width, 80);
        assert_eq!(tiny.pixel_height, 24);
    }

    #[test]
    fn cell_pixel_changes_report_each_dimension_and_normalize_zero() {
        let mut emulator = Emulator::new(80, 24, 0);
        for (width, height, changed) in [
            (10, 23, true),
            (11, 23, true),
            (11, 24, true),
            (11, 24, false),
            (0, 0, true),
            (1, 1, false),
            (0, 1, false),
        ] {
            assert_eq!(emulator.set_cell_pixels(width, height), changed);
            emulator.feed(b"\x1b[16t");
            assert_eq!(
                emulator.take_pending_replies(),
                vec![format!("\x1b[6;{};{}t", height.max(1), width.max(1)).into_bytes()]
            );
        }
    }

    #[test]
    fn csi_xtwinops_matches_ghostty_size_report() {
        // Ghostty size_report.zig: 14 t window pixels (h,w), 16 t cell (h,w), 18 t cells.
        let mut emulator = Emulator::new(80, 24, 0);
        emulator.set_cell_pixels(10, 23);
        let _ = emulator.feed(b"\x1b[14t\x1b[16t\x1b[18t");
        let replies = emulator.take_pending_replies();
        assert_eq!(
            replies,
            vec![
                b"\x1b[4;552;800t".to_vec(),
                b"\x1b[6;23;10t".to_vec(),
                b"\x1b[8;24;80t".to_vec(),
            ]
        );
        // Unknown XTWINOPS is a no-op (not SD — that is CSI T).
        let _ = emulator.feed(b"\x1b[13t");
        assert!(emulator.take_pending_replies().is_empty());
    }

    /// SCO CSI s / CSI u share the DECSC/DECRC saved slot (incl. SGR).
    #[test]
    fn sco_csi_s_u_save_restore_cursor_and_sgr() {
        let mut emulator = Emulator::new(40, 10, 0);
        // Bold, CUP (3,5) 1-based → (2,4), save with CSI s.
        let _ = emulator.feed(b"\x1b[1m\x1b[3;5H\x1b[s");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 2, column: 4 });
        assert!(emulator.screen().style().bold);
        // Move + clear bold, then SCO restore.
        let _ = emulator.feed(b"\x1b[0m\x1b[8;10H\x1b[u");
        assert_eq!(
            emulator.screen().cursor(),
            Cursor { row: 2, column: 4 },
            "CSI u restores SCOSC position"
        );
        assert!(
            emulator.screen().style().bold,
            "CSI u restores SGR like DECRC"
        );
        // Round-trip with DECSC slot: CSI s then ESC 8 should restore same.
        let _ = emulator.feed(b"\x1b[1;1H\x1b[0m\x1b[s\x1b[5;6H\x1b8");
        assert_eq!(emulator.screen().cursor(), Cursor { row: 0, column: 0 });
    }

    #[test]
    fn csi_unknown_dsr_does_not_queue_reply() {
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b[0n\x1b[n");
        assert!(
            emulator.take_pending_replies().is_empty(),
            "unknown DSR params stay silent"
        );
    }

    /// grok 1.0.5 blocks on DA1. Reply VT100+AVO (`CSI ? 1;2 c`).
    #[test]
    fn csi_c_queues_da1_vt100_avo() {
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b[c");
        assert_eq!(
            emulator.take_pending_replies(),
            vec![b"\x1b[?1;2c".to_vec()]
        );
        assert!(emulator.take_pending_replies().is_empty());
    }

    #[test]
    fn csi_0_c_queues_same_da1_as_bare_c() {
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b[0c");
        assert_eq!(
            emulator.take_pending_replies(),
            vec![b"\x1b[?1;2c".to_vec()]
        );
    }

    #[test]
    fn decscusr_sets_cursor_shape_and_ris_restores_block() {
        let mut emulator = Emulator::new(80, 24, 0);
        assert_eq!(emulator.cursor_shape(), CursorShape::Block);
        let _ = emulator.feed(b"\x1b[4 q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Underline);
        let _ = emulator.feed(b"\x1b[6 q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Bar);
        let _ = emulator.feed(b"\x1b[0 q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Block);
        let _ = emulator.feed(b"\x1b[4 q\x1bc");
        assert_eq!(emulator.cursor_shape(), CursorShape::Block);
        let _ = emulator.feed(b"\x1b[6 q\x1b[!p");
        assert_eq!(emulator.cursor_shape(), CursorShape::Block);
        let _ = emulator.feed(b"\x1b[6 q\x1b[7 q");
        assert_eq!(
            emulator.cursor_shape(),
            CursorShape::Bar,
            "unknown DECSCUSR Ps leaves the current shape"
        );
        let _ = emulator.feed(b"\x1b[ q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Block);
        let _ = emulator.feed(b"\x1b[1 q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Block);
        let _ = emulator.feed(b"\x1b[2 q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Block);
        let _ = emulator.feed(b"\x1b[3 q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Underline);
        let _ = emulator.feed(b"\x1b[5 q");
        assert_eq!(emulator.cursor_shape(), CursorShape::Bar);
        assert!(emulator.cursor_blink(), "Ps 5 blinks");
        let _ = emulator.feed(b"\x1b[6 q");
        assert!(!emulator.cursor_blink(), "Ps 6 is a steady bar");
        let _ = emulator.feed(b"\x1b[1 q");
        assert!(emulator.cursor_blink(), "Ps 1 blinks");
        let _ = emulator.feed(b"\x1b[2 q");
        assert!(!emulator.cursor_blink(), "Ps 2 is a steady block");
        let _ = emulator.feed(b"\x1b[3 q");
        assert!(emulator.cursor_blink(), "Ps 3 blinks");
        let _ = emulator.feed(b"\x1b[5 q");
        assert!(emulator.cursor_blink() && emulator.cursor_shape() == CursorShape::Bar);
        let _ = emulator.feed(b"\x1bc");
        assert!(!emulator.cursor_blink(), "RIS clears blink");
        assert_eq!(CursorShape::Block.decscusr_steady_bytes(), b"\x1b[2 q");
        assert_eq!(CursorShape::Underline.decscusr_steady_bytes(), b"\x1b[4 q");
        assert_eq!(CursorShape::Bar.decscusr_steady_bytes(), b"\x1b[6 q");
    }

    #[test]
    fn identical_rewrite_that_returns_home_leaves_no_damage() {
        let mut emulator = Emulator::new(8, 3, 0);
        let _ = emulator.feed(b"hello\r\n");
        let _ = emulator.take_damage();
        let epoch = emulator.screen().content_epoch();
        let cursor = emulator.screen().cursor();
        let _ = emulator.feed(b"\x1b[Hhello\r\n");
        assert_eq!(emulator.screen().cursor(), cursor);
        assert_eq!(emulator.screen().content_epoch(), epoch);
        assert_eq!(emulator.screen().damage().dirty_row_count(), 0);
        assert!(emulator.screen().damage().scroll_events().is_empty());
    }

    #[test]
    fn changed_cell_still_marks_damage_and_bumps_epoch() {
        let mut emulator = Emulator::new(8, 3, 0);
        let _ = emulator.feed(b"hello");
        let _ = emulator.take_damage();
        let epoch = emulator.screen().content_epoch();
        let _ = emulator.feed(b"!");
        assert!(emulator.screen().content_epoch() > epoch);
        assert!(emulator.screen().damage().dirty_row_count() > 0);
    }

    #[test]
    fn cup_to_the_current_cell_does_not_mark_damage() {
        let mut emulator = Emulator::new(8, 3, 0);
        let _ = emulator.take_damage();
        let _ = emulator.feed(b"\x1b[H");
        assert_eq!(
            emulator.screen().cursor(),
            prismattyc_core::Cursor::default()
        );
        assert_eq!(emulator.screen().damage().dirty_row_count(), 0);
        assert!(emulator.screen().damage().scroll_events().is_empty());
    }

    #[test]
    fn csi_1_c_does_not_queue_da1() {
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b[1c");
        assert!(
            emulator.take_pending_replies().is_empty(),
            "xterm answers DA1 only for Ps=0 / omitted"
        );
    }

    #[test]
    fn graphics_query_then_da1_both_reply() {
        // Kitty graphics clients send a=q then CSI c and wait for DA1.
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
        let replies = emulator.take_pending_replies();
        assert_eq!(
            replies,
            vec![b"\x1b_Gi=31;OK\x1b\\".to_vec(), b"\x1b[?1;2c".to_vec()],
            "graphics OK must precede DA1 so clients do not time out"
        );
    }

    #[cfg(all(unix, feature = "pty"))]
    #[test]
    fn real_pty_captures_child_output() {
        let mut session = PtySession::spawn(
            "/bin/sh",
            ["-c", "printf 'pty-ok\\n'"],
            PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        )
        .unwrap();
        let mut buffer = [0_u8; 128];
        let count = session.read_output(&mut buffer).unwrap();
        assert!(String::from_utf8_lossy(&buffer[..count]).contains("pty-ok"));
        session.wait().unwrap();
    }

    /// second take_reader must error (not silent empty EOF cursor).
    #[cfg(all(unix, feature = "pty"))]
    #[test]
    fn take_reader_is_one_shot() {
        let mut session = PtySession::spawn(
            "/bin/sh",
            ["-c", "printf x; sleep 0.05"],
            PtySize {
                rows: 8,
                cols: 40,
                pixel_width: 0,
                pixel_height: 0,
            },
        )
        .unwrap();
        let mut r1 = session.take_reader().expect("first take");
        match session.take_reader() {
            Ok(_) => panic!("second take_reader must fail"),
            Err(err) => assert!(err.to_string().contains("already taken"), "got {err}"),
        }
        let mut buf = [0u8; 8];
        let _ = r1.read(&mut buf);
        let read_err = session
            .read_output(&mut buf)
            .expect_err("read after take must fail");
        assert_eq!(read_err.kind(), std::io::ErrorKind::Other);
        session.wait().ok();
    }

    #[cfg(all(unix, feature = "pty"))]
    #[test]
    fn real_pty_resize_updates_child_winsize() {
        // Child prints TIOCGWINSZ rows/cols after a short wait so the host can resize first.
        let mut session = PtySession::spawn(
            "/bin/sh",
            [
                "-c",
                "sleep 0.2; stty size 2>/dev/null || true; printf 'done\\n'",
            ],
            PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            },
        )
        .unwrap();
        session
            .resize(PtySize {
                rows: 40,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut buffer = [0_u8; 256];
        let mut collected = String::new();
        loop {
            match session.read_output(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    collected.push_str(&String::from_utf8_lossy(&buffer[..n]));
                    if collected.contains("done") {
                        break;
                    }
                }
                Err(error) if error.raw_os_error() == Some(5) => break,
                Err(error) => panic!("pty read: {error}"),
            }
        }
        let _ = session.wait();
        // `stty size` prints "rows cols".
        assert!(
            collected.contains("40 100") || collected.contains("40\t100"),
            "expected child winsize 40x100, got {collected:?}"
        );
    }

    /// Drop/kill_and_reap must terminate an abandoned child (no zombies).
    #[cfg(all(unix, feature = "pty"))]
    #[test]
    fn pty_session_drop_kills_and_reaps_child() {
        let size = PtySize {
            rows: 8,
            cols: 40,
            pixel_width: 0,
            pixel_height: 0,
        };
        let mut session = PtySession::spawn("sleep", ["60"], size).expect("spawn sleep");
        let pid = session.child.process_id().expect("child pid");
        // Explicit reap path (same as Drop).
        session.kill_and_reap();
        assert!(session.reaped);
        assert!(
            !test_pid_alive(pid),
            "child pid {pid} should be gone after kill_and_reap"
        );
        // Second call is idempotent (no panic).
        session.kill_and_reap();
    }

    // dual-sign: successful wait then Drop must not call kill again.
    #[cfg(all(unix, feature = "pty"))]
    #[test]
    fn pty_session_wait_then_drop_does_not_re_kill() {
        let size = PtySize {
            rows: 8,
            cols: 40,
            pixel_width: 0,
            pixel_height: 0,
        };
        let mut session = PtySession::spawn("true", [] as [&str; 0], size).expect("spawn true");
        let _status = session.wait().expect("wait");
        assert!(session.reaped, "wait must mark reaped");
        // kill_and_reap / Drop must be no-ops — would race PID reuse if kill ran.
        session.kill_and_reap();
        assert!(session.reaped);
        drop(session);
    }

    #[cfg(feature = "pty")]
    #[test]
    fn apply_child_term_env_forces_prism_identity() {
        let _guard = TERMINFO_ENV_LOCK.lock().expect("lock");
        let old_color = std::env::var_os("PRISMATTYC_COLOR");
        unsafe {
            std::env::remove_var("PRISMATTYC_COLOR");
        }
        let mut command = CommandBuilder::new("/bin/sh");
        // Simulate an outer host that would otherwise leak into the child.
        command.env("TERM", "xterm-kitty");
        command.env("TERM_PROGRAM", "ghostty");
        command.env("COLORTERM", "noforce");
        command.env("KITTY_WINDOW_ID", "42");
        command.env("TERMINFO_DIRS", "/extra/terminfo");
        command.env("VTE_VERSION", "7600");
        command.env("TERM_PROGRAM_VERSION", "1.2.3");

        apply_child_term_env(&mut command);

        let expected_term = effective_child_term();
        assert_eq!(command.get_env("TERM"), Some(OsStr::new(expected_term)));
        if expected_term == CHILD_TERM {
            assert!(
                command.get_env("TERMINFO").is_some(),
                "bundled terminfo must set TERMINFO for prismattyc-kitty"
            );
        }
        if let Some(dir) = command.get_env("TERMINFO") {
            let dirs: Vec<_> =
                std::env::split_paths(command.get_env("TERMINFO_DIRS").unwrap()).collect();
            assert_eq!(dirs[0], std::path::PathBuf::from(dir));
            assert!(dirs.contains(&std::path::PathBuf::from("/extra/terminfo")));
            assert_eq!(dirs.last(), Some(&std::path::PathBuf::new()));
        }
        assert_eq!(
            command.get_env("TERM_PROGRAM"),
            Some(OsStr::new(CHILD_TERM_PROGRAM))
        );
        assert_eq!(
            command.get_env("COLORTERM"),
            Some(OsStr::new(CHILD_COLORTERM))
        );
        // Prismattyc advertises its own Kitty-graphics capability marker, overriding
        // any outer value, so producers (e.g. Claude Code) emit real graphics.
        assert_eq!(
            command.get_env("KITTY_WINDOW_ID"),
            Some(OsStr::new(CHILD_KITTY_WINDOW_ID))
        );
        assert_eq!(command.get_env("VTE_VERSION"), None);
        assert_eq!(command.get_env("TERM_PROGRAM_VERSION"), None);
        unsafe {
            match old_color {
                Some(v) => std::env::set_var("PRISMATTYC_COLOR", v),
                None => std::env::remove_var("PRISMATTYC_COLOR"),
            }
        }
    }

    #[cfg(feature = "pty")]
    #[test]
    fn apply_child_term_env_strips_inherited_color_suppressors() {
        let mut command = CommandBuilder::new("/bin/sh");
        // Simulate a daemon started from an agent-sandboxed shell.
        command.env("NO_COLOR", "1");
        command.env("CLICOLOR", "0");
        command.env("CLICOLOR_FORCE", "0");
        command.env("FORCE_COLOR", "0");
        command.env("PIP_NO_COLOR", "1");
        command.env("NPM_CONFIG_COLOR", "false");
        command.env("CARGO_TERM_COLOR", "never");

        apply_child_term_env(&mut command);

        for key in [
            "NO_COLOR",
            "CLICOLOR",
            "CLICOLOR_FORCE",
            "FORCE_COLOR",
            "PIP_NO_COLOR",
            "NPM_CONFIG_COLOR",
            "CARGO_TERM_COLOR",
        ] {
            assert_eq!(command.get_env(key), None, "{key} must not reach the child");
        }
    }

    #[test]
    fn child_color_depth_parses_and_defaults_to_truecolor() {
        assert_eq!(ChildColorDepth::parse(None), ChildColorDepth::Truecolor);
        assert_eq!(ChildColorDepth::parse(Some("")), ChildColorDepth::Truecolor);
        assert_eq!(
            ChildColorDepth::parse(Some("direct")),
            ChildColorDepth::Truecolor
        );
        assert_eq!(
            ChildColorDepth::parse(Some("256")),
            ChildColorDepth::Indexed256
        );
        assert_eq!(
            ChildColorDepth::parse(Some("ansi")),
            ChildColorDepth::Indexed16
        );
        assert_eq!(
            ChildColorDepth::parse(Some("nope")),
            ChildColorDepth::Truecolor
        );
    }

    #[cfg(feature = "pty")]
    #[test]
    fn prism_color_env_selects_256_and_16() {
        let _guard = TERMINFO_ENV_LOCK.lock().expect("lock");
        let old = std::env::var_os("PRISMATTYC_COLOR");
        let restore = || unsafe {
            match &old {
                Some(v) => std::env::set_var("PRISMATTYC_COLOR", v),
                None => std::env::remove_var("PRISMATTYC_COLOR"),
            }
        };
        unsafe {
            std::env::set_var("PRISMATTYC_COLOR", "256");
        }
        let mut command = CommandBuilder::new("/bin/sh");
        apply_child_term_env(&mut command);
        assert_eq!(command.get_env("TERM"), Some(OsStr::new(CHILD_TERM_256)));
        assert_eq!(
            command.get_env("COLORTERM"),
            Some(OsStr::new(CHILD_COLORTERM)),
            "256 mode keeps COLORTERM"
        );
        unsafe {
            std::env::set_var("PRISMATTYC_COLOR", "16");
        }
        let mut command = CommandBuilder::new("/bin/sh");
        command.env("COLORTERM", "leftover");
        apply_child_term_env(&mut command);
        assert_eq!(command.get_env("TERM"), Some(OsStr::new(CHILD_TERM_16)));
        assert_eq!(command.get_env("COLORTERM"), None);
        restore();
    }

    #[test]
    fn bundled_prism_terminfo_resolves_in_workspace() {
        let _guard = TERMINFO_ENV_LOCK.lock().expect("lock");
        let old_color = std::env::var_os("PRISMATTYC_COLOR");
        unsafe {
            std::env::remove_var("PRISMATTYC_COLOR");
        }
        let dir = resolve_child_terminfo_dir().expect("baked terminfo must resolve");
        assert!(
            dir.join("p").join(CHILD_TERM).is_file(),
            "compiled {CHILD_TERM} missing under {dir:?}"
        );
        assert!(
            dir.join("p").join("prismattyc-direct").is_file(),
            "compiled prismattyc-direct alias missing under {dir:?}"
        );
        assert!(
            dir.join("p").join("prismattyc-256color").is_file(),
            "compiled prismattyc-256color missing under {dir:?}"
        );
        let kitty = std::fs::read(dir.join("p").join(CHILD_TERM)).expect("read kitty terminfo");
        assert_eq!(
            &kitty[..2],
            super::TERMINFO_MAGIC_EXTENDED,
            "letter-dir {CHILD_TERM} must be 32-bit extended so extra caps load"
        );
        assert_eq!(effective_child_term(), CHILD_TERM);
        assert!(
            CHILD_TERM.contains("kitty"),
            "truecolor TERM must contain kitty so producers enable graphics"
        );
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(
            !dir.starts_with(manifest),
            "TERMINFO must not point at the crate build directory: {dir:?}"
        );
        unsafe {
            match old_color {
                Some(v) => std::env::set_var("PRISMATTYC_COLOR", v),
                None => std::env::remove_var("PRISMATTYC_COLOR"),
            }
        }
    }

    #[test]
    fn app_database_requires_complete_entries_and_resolves_without_user_cache() {
        let root = std::env::temp_dir().join(format!("prism-app-terminfo-{}", std::process::id()));
        let exe = root.join("Prismattyc.app/Contents/MacOS/prismattyc-host");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let resources = root.join("Prismattyc.app/Contents/Resources/terminfo");
        assert_eq!(super::app_terminfo_dir(&exe), None);
        materialize_bundled_terminfo(&resources).unwrap();
        assert_eq!(
            super::app_terminfo_dir(&exe),
            Some(resources.canonicalize().unwrap())
        );
        std::fs::remove_file(resources.join("70/prismattyc-256color")).unwrap();
        assert_eq!(super::app_terminfo_dir(&exe), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn materialize_bundled_terminfo_writes_missing_and_refreshes_stale() {
        let root = std::env::temp_dir().join(format!(
            "prism-pm102-materialize-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let dest = root.join("p").join(CHILD_TERM);
        let dest_hex = root.join("70").join(CHILD_TERM);
        assert!(!dest.exists());
        materialize_bundled_terminfo(&root).expect("materialize missing");
        for name in [
            "prismattyc-kitty",
            "prismattyc-direct",
            "prismattyc-256color",
            "prismattyc-16color",
        ] {
            assert!(
                root.join("p").join(name).is_file(),
                "missing baked letter entry {name}"
            );
            assert!(
                root.join("70").join(name).is_file(),
                "missing baked hex entry {name}"
            );
        }
        let first = std::fs::read(&dest).expect("read dest");
        assert_eq!(first, super::BUNDLED_PRISMATTYC_KITTY_EXTENDED);
        assert_eq!(&first[..2], super::TERMINFO_MAGIC_EXTENDED);
        let hex = std::fs::read(&dest_hex).expect("read hex");
        assert_eq!(hex, super::BUNDLED_PRISMATTYC_KITTY_LEGACY);
        assert_eq!(&hex[..2], super::TERMINFO_MAGIC_LEGACY);
        assert_ne!(
            first, hex,
            "letter dir must be 32-bit extras; hex dir is 16-bit Apple ncurses"
        );
        std::fs::write(&dest, b"stale").expect("stale");
        materialize_bundled_terminfo(&root).expect("refresh stale");
        let refreshed = std::fs::read(&dest).expect("read refreshed");
        assert_eq!(refreshed, super::BUNDLED_PRISMATTYC_KITTY_EXTENDED);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_child_terminfo_prefers_prism_terminfo_then_xdg() {
        let _guard = TERMINFO_ENV_LOCK.lock().expect("lock");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let override_root = std::env::temp_dir().join(format!(
            "prism-pm102-override-{}-{stamp}",
            std::process::id()
        ));
        let xdg =
            std::env::temp_dir().join(format!("prism-pm102-xdg-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(override_root.join("p")).unwrap();
        std::fs::write(
            override_root.join("p").join("prismattyc-256color"),
            b"override",
        )
        .unwrap();
        let old_override = std::env::var_os("PRISMATTYC_TERMINFO");
        let old_xdg = std::env::var_os("XDG_DATA_HOME");
        // SAFETY: lock serializes env mutation in this test process.
        unsafe {
            std::env::set_var("PRISMATTYC_TERMINFO", &override_root);
            std::env::set_var("XDG_DATA_HOME", &xdg);
        }
        let resolved = resolve_child_terminfo_dir().expect("override must resolve");
        assert_eq!(
            resolved.canonicalize().unwrap(),
            override_root.canonicalize().unwrap()
        );
        unsafe {
            std::env::remove_var("PRISMATTYC_TERMINFO");
        }
        let via_xdg = resolve_child_terminfo_dir().expect("xdg materialize must resolve");
        assert!(
            via_xdg.starts_with(&xdg)
                || via_xdg
                    .canonicalize()
                    .unwrap()
                    .starts_with(xdg.canonicalize().unwrap()),
            "expected XDG path, got {via_xdg:?}"
        );
        assert!(via_xdg.join("p").join("prismattyc-256color").is_file());
        // An unusable user cache must not prevent a child from finding the
        // installed or bundled terminal description.
        let blocked = xdg.join("not-a-directory");
        std::fs::write(&blocked, b"blocked").unwrap();
        unsafe {
            std::env::set_var("PRISMATTYC_TERMINFO", &blocked);
            std::env::set_var("XDG_DATA_HOME", &blocked);
        }
        let fallback = resolve_child_terminfo_dir().expect("unwritable cache must fall back");
        assert!(super::has_terminfo_entry(&fallback));
        assert!(!fallback.starts_with(&blocked));
        unsafe {
            match old_override {
                Some(v) => std::env::set_var("PRISMATTYC_TERMINFO", v),
                None => std::env::remove_var("PRISMATTYC_TERMINFO"),
            }
            match old_xdg {
                Some(v) => std::env::set_var("XDG_DATA_HOME", v),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
        }
        let _ = std::fs::remove_dir_all(&override_root);
        let _ = std::fs::remove_dir_all(&xdg);
    }

    #[cfg(all(unix, feature = "pty"))]
    #[test]
    fn spawned_child_terminfo_uses_stable_xdg_path() {
        let _guard = TERMINFO_ENV_LOCK.lock().expect("lock");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let xdg = std::env::temp_dir().join(format!(
            "prism-pm102-live-xdg-{}-{stamp}",
            std::process::id()
        ));
        let old_xdg = std::env::var_os("XDG_DATA_HOME");
        let old_override = std::env::var_os("PRISMATTYC_TERMINFO");
        unsafe {
            std::env::set_var("XDG_DATA_HOME", &xdg);
            std::env::remove_var("PRISMATTYC_TERMINFO");
        }
        let result = (|| {
            let mut session = PtySession::spawn(
                "/bin/sh",
                ["-c", "printf 'TERMINFO=%s\\n' \"${TERMINFO-}\""],
                PtySize {
                    rows: 8,
                    cols: 40,
                    pixel_width: 0,
                    pixel_height: 0,
                },
            )?;
            let mut buffer = [0_u8; 256];
            let mut collected = String::new();
            loop {
                match session.read_output(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        collected.push_str(&String::from_utf8_lossy(&buffer[..n]));
                        if collected.contains("TERMINFO=") {
                            break;
                        }
                    }
                    Err(error) if error.raw_os_error() == Some(5) => break,
                    Err(error) => return Err(anyhow!("pty read: {error}")),
                }
            }
            let _ = session.wait();
            Ok::<_, anyhow::Error>(collected)
        })();
        unsafe {
            match old_xdg {
                Some(v) => std::env::set_var("XDG_DATA_HOME", v),
                None => std::env::remove_var("XDG_DATA_HOME"),
            }
            match old_override {
                Some(v) => std::env::set_var("PRISMATTYC_TERMINFO", v),
                None => std::env::remove_var("PRISMATTYC_TERMINFO"),
            }
        }
        let expected = xdg.join("prismattyc").join("terminfo");
        let collected = result.expect("spawn/read TERMINFO");
        assert!(
            collected.contains(&format!("TERMINFO={}", expected.display()))
                || expected
                    .canonicalize()
                    .ok()
                    .is_some_and(|c| collected.contains(&format!("TERMINFO={}", c.display()))),
            "child TERMINFO must be the stable XDG prismattyc/terminfo dir, got {collected:?}"
        );
        assert!(
            !collected.contains("/tmp/claude"),
            "child TERMINFO must not use a scratchpad: {collected:?}"
        );
        let _ = std::fs::remove_dir_all(&xdg);
    }

    #[cfg(all(unix, feature = "pty"))]
    #[test]
    fn real_pty_child_sees_prism_term_not_outer() {
        // Even if the host process env looks like a richer outer terminal, the
        // child must observe Prismattyc's forced identity.
        let _guard = TERMINFO_ENV_LOCK.lock().expect("lock");
        let previous_prism_color = std::env::var_os("PRISMATTYC_COLOR");
        let previous_term = std::env::var_os("TERM");
        let previous_term_program = std::env::var_os("TERM_PROGRAM");
        let previous_colorterm = std::env::var_os("COLORTERM");
        let previous_kitty = std::env::var_os("KITTY_WINDOW_ID");
        // SAFETY: single-threaded test process; vars restored before return.
        unsafe {
            std::env::remove_var("PRISMATTYC_COLOR");
            std::env::set_var("TERM", "xterm-kitty");
            std::env::set_var("TERM_PROGRAM", "iTerm.app");
            std::env::set_var("COLORTERM", "outer-host");
            std::env::set_var("KITTY_WINDOW_ID", "99");
        }

        let result = (|| {
            let mut session = PtySession::spawn(
                "/bin/sh",
                [
                    "-c",
                    "printf 'TERM=%s\\nTERM_PROGRAM=%s\\nCOLORTERM=%s\\nKITTY=%s\\n' \
                     \"${TERM-}\" \"${TERM_PROGRAM-}\" \"${COLORTERM-}\" \"${KITTY_WINDOW_ID-}\"",
                ],
                PtySize {
                    rows: 24,
                    cols: 80,
                    pixel_width: 0,
                    pixel_height: 0,
                },
            )?;
            let mut buffer = [0_u8; 256];
            let mut collected = String::new();
            loop {
                match session.read_output(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        collected.push_str(&String::from_utf8_lossy(&buffer[..n]));
                        if collected.contains("KITTY=") {
                            break;
                        }
                    }
                    Err(error) if error.raw_os_error() == Some(5) => break,
                    Err(error) => return Err(anyhow!("pty read: {error}")),
                }
            }
            let _ = session.wait();
            Ok::<_, anyhow::Error>(collected)
        })();

        // SAFETY: restore process env after the spawn test.
        unsafe {
            match previous_term {
                Some(v) => std::env::set_var("TERM", v),
                None => std::env::remove_var("TERM"),
            }
            match previous_term_program {
                Some(v) => std::env::set_var("TERM_PROGRAM", v),
                None => std::env::remove_var("TERM_PROGRAM"),
            }
            match previous_colorterm {
                Some(v) => std::env::set_var("COLORTERM", v),
                None => std::env::remove_var("COLORTERM"),
            }
            match previous_kitty {
                Some(v) => std::env::set_var("KITTY_WINDOW_ID", v),
                None => std::env::remove_var("KITTY_WINDOW_ID"),
            }
            match previous_prism_color {
                Some(v) => std::env::set_var("PRISMATTYC_COLOR", v),
                None => std::env::remove_var("PRISMATTYC_COLOR"),
            }
        }

        let collected = result.expect("spawn/read child env");
        assert!(
            collected.contains(&format!("TERM={CHILD_TERM}")),
            "child must see forced TERM={CHILD_TERM}, got {collected:?}"
        );
        assert!(
            collected.contains(&format!("TERM_PROGRAM={CHILD_TERM_PROGRAM}")),
            "child must see TERM_PROGRAM={CHILD_TERM_PROGRAM}, got {collected:?}"
        );
        assert!(
            collected.contains(&format!("COLORTERM={CHILD_COLORTERM}")),
            "child must see COLORTERM={CHILD_COLORTERM}, got {collected:?}"
        );
        assert!(
            collected.contains(&format!("KITTY={CHILD_KITTY_WINDOW_ID}")),
            "child must see Prismattyc's KITTY_WINDOW_ID={CHILD_KITTY_WINDOW_ID}, got {collected:?}"
        );
        assert!(
            !collected.contains("KITTY=99"),
            "outer KITTY_WINDOW_ID must not reach the child, got {collected:?}"
        );
        assert!(
            !collected.contains("xterm-kitty"),
            "outer TERM must not reach the child, got {collected:?}"
        );
    }

    #[test]
    fn parse_osc7_file_uri_and_bare_path() {
        assert_eq!(
            parse_osc7_cwd(b"file:///home/brandan/Hive"),
            Some(PathBuf::from("/home/brandan/Hive"))
        );
        assert_eq!(
            parse_osc7_cwd(b"file://localhost/tmp/foo%20bar"),
            Some(PathBuf::from("/tmp/foo bar"))
        );
        assert_eq!(parse_osc7_cwd(b"/var/tmp"), Some(PathBuf::from("/var/tmp")));
        assert!(parse_osc7_cwd(b"http://example.com/x").is_none());
        assert!(parse_osc7_cwd(b"").is_none());
    }

    #[test]
    fn osc7_keeps_the_host_it_names() {
        assert_eq!(
            parse_osc7_location(b"file://build-box/srv/app"),
            Some((Some("build-box".into()), PathBuf::from("/srv/app")))
        );
        assert_eq!(
            parse_osc7_location(b"file:///tmp/x"),
            Some((None, PathBuf::from("/tmp/x")))
        );
        assert_eq!(
            parse_osc7_location(b"/var/tmp"),
            Some((None, PathBuf::from("/var/tmp")))
        );
        let mut emulator = Emulator::new(20, 4, 10);
        let _ = emulator.feed(b"\x1b]7;file://build-box/srv/app\x07");
        assert_eq!(emulator.cwd(), Some(Path::new("/srv/app")));
        assert_eq!(emulator.cwd_host(), Some("build-box"));
        let restored = Emulator::import_state(emulator.export_state().unwrap()).unwrap();
        assert_eq!(
            restored.cwd_host(),
            Some("build-box"),
            "a snapshot keeps the host"
        );
        let _ = emulator.feed(b"\x1b]7;file:///home/me\x07");
        assert_eq!(
            emulator.cwd_host(),
            None,
            "a later local report clears the host"
        );
    }

    #[test]
    fn osc_st_and_abort_preserve_following_text() {
        let cases: [(&[u8], Option<&str>); 8] = [
            (b"\x1b]2;title\x07z", Some("title")),
            (b"\x1b]2;title\x1b\\z", Some("title")),
            ("\x1b]2;Ü\x07z".as_bytes(), Some("Ü")),
            (b"\x1b]2;title\x9cz", Some("title")),
            (b"\x1b]2;discard\x18z", None),
            (b"\x1b]2;discard\x1az", None),
            (b"\x1b]2;discard\x1b[1mz", None),
            (
                b"\x1b]2;discard\x1b]2;replacement\x07z",
                Some("replacement"),
            ),
        ];
        for (bytes, title) in cases {
            for split in 0..=bytes.len() {
                let mut emulator = Emulator::new(20, 2, 0);
                emulator.feed(&bytes[..split]);
                emulator.feed(&bytes[split..]);
                assert_eq!(
                    emulator.take_pending_title().as_deref(),
                    title,
                    "{bytes:?} at {split}"
                );
                assert_eq!(row_text(&emulator, 0).trim_end(), "z");
                assert!(emulator.export_state().is_ok());
            }
        }
    }

    #[test]
    fn osc_handlers_accept_all_read_boundaries() {
        type Verify = fn(&mut Emulator);
        let cases: [(&[u8], Verify); 9] = [
            (b"0;icon", |emulator| {
                assert_eq!(emulator.take_pending_title().as_deref(), Some("icon"));
            }),
            (b"2;title", |emulator| {
                assert_eq!(emulator.take_pending_title().as_deref(), Some("title"));
            }),
            (b"7;file:///tmp", |emulator| {
                assert_eq!(emulator.cwd(), Some(Path::new("/tmp")));
            }),
            (b"8;;https://example.com/", |emulator| {
                assert_eq!(
                    emulator.screen().hyperlink_uri_at_view(0, 0, 0),
                    Some("https://example.com/")
                );
            }),
            (b"9;1;2;3;4;5;6;7;8;9;10;11;12;13;14;15;16;17", |emulator| {
                assert_eq!(
                    emulator.take_pending_attention().as_deref(),
                    Some("1;2;3;4;5;6;7;8;9;10;11;12;13;14;15;16;17")
                );
            }),
            (b"99;i=1;notice", |emulator| {
                assert_eq!(emulator.take_pending_attention().as_deref(), Some("notice"));
            }),
            (b"777;notify;subject;body", |emulator| {
                assert_eq!(
                    emulator.take_pending_attention().as_deref(),
                    Some("subject: body")
                );
            }),
            (b"7577;x;y", |emulator| {
                assert_eq!(emulator.take_resume_reports(), [b"x;y".to_vec()]);
            }),
            (b"9876;unknown", |emulator| {
                assert_eq!(emulator.take_pending_title(), None);
                assert_eq!(emulator.take_pending_attention(), None);
                assert!(emulator.take_resume_reports().is_empty());
            }),
        ];
        for (payload, verify) in cases {
            for terminator in [&b"\x07"[..], b"\x1b\\", b"\x9c"] {
                let bytes = [b"\x1b]", payload, terminator, b"z"].concat();
                let check = |chunks: &mut dyn Iterator<Item = &[u8]>| {
                    let mut emulator = Emulator::new(20, 2, 0);
                    for chunk in chunks {
                        emulator.feed(chunk);
                    }
                    verify(&mut emulator);
                    assert!(!emulator.take_pending_bell());
                    assert_eq!(row_text(&emulator, 0).trim_end(), "z");
                };
                for split in 0..=bytes.len() {
                    check(&mut [&bytes[..split], &bytes[split..]].into_iter());
                }
                check(&mut bytes.chunks(1));
            }
        }
    }

    #[test]
    fn feed_osc_attention_protocols_and_latest_wins() {
        let mut emulator = Emulator::new(40, 10, 100);
        let _ = emulator.feed(b"\x1b]9;permission needed\x07");
        let _ = emulator.feed(b"\x1b]777;notify;Claude;needs input\x1b\\");
        let _ = emulator.feed(b"\x1b]99;i=1;question for you\x1b\\");
        assert_eq!(
            emulator.take_pending_attention().as_deref(),
            Some("question for you")
        );
        assert!(emulator.take_pending_attention().is_none());
    }

    #[test]
    fn feed_osc99_ignores_incomplete_chunks() {
        let mut emulator = Emulator::new(40, 10, 100);
        let _ = emulator.feed(b"\x1b]99;i=1;m=1;partial\x1b\\");
        assert!(emulator.take_pending_attention().is_none());
        let _ = emulator.feed(b"\x1b]99;i=1;complete\x1b\\");
        assert_eq!(
            emulator.take_pending_attention().as_deref(),
            Some("complete")
        );
    }

    #[test]
    fn feed_osc_attention_rejects_oversized_non_utf8_and_controls() {
        let oversized = format!("\x1b]9;{}\x1b\\", "x".repeat(MAX_ATTENTION_BYTES + 1));
        let mut emulator = Emulator::new(40, 10, 100);
        let _ = emulator.feed(oversized.as_bytes());
        assert!(emulator.take_pending_attention().is_none());

        let mut emulator = Emulator::new(40, 10, 100);
        let _ = emulator.feed(b"\x1b]9;\xff\x1b\\");
        assert!(emulator.take_pending_attention().is_none());

        assert!(validated_attention(b"bad\nmessage").is_none());
        assert!(validated_attention(b"bad\tmessage").is_none());
    }

    #[test]
    fn bell_termination_does_not_create_attention() {
        let mut emulator = Emulator::new(40, 10, 100);
        let _ = emulator.feed(b"\x1b]9;needs input\x07");
        assert_eq!(
            emulator.take_pending_attention().as_deref(),
            Some("needs input")
        );
        assert!(!emulator.take_pending_bell());

        let _ = emulator.feed(b"\x07");
        assert!(emulator.take_pending_attention().is_none());
        assert!(emulator.take_pending_bell());
    }

    /// Progress reports share OSC 9 with attention messages. None of them,
    /// well formed or not, becomes attention or reaches the screen.
    #[test]
    fn osc9_progress_is_neither_attention_nor_painted() {
        let bodies: [&[u8]; 14] = [
            b"4;1;50",
            b"4;0",
            b"4;0;0",
            b"4;2;10",
            b"4;3",
            b"4;4;75",
            b"4",
            b"4;",
            b"4;1",
            b"4;1;99999999999999999999",
            b"4;-1;-5",
            b"4;x;y;z",
            b"4;\xff;\x01",
            b"4;1;50;extra",
        ];
        for body in bodies {
            for terminator in [&b"\x07"[..], b"\x1b\\"] {
                let mut emulator = Emulator::new(20, 2, 10);
                let mut bytes = b"a\x1b]9;".to_vec();
                bytes.extend_from_slice(body);
                bytes.extend_from_slice(terminator);
                bytes.push(b'b');
                emulator.feed(&bytes);
                let case = String::from_utf8_lossy(&bytes).into_owned();
                assert_eq!(emulator.take_pending_attention(), None, "{case:?}");
                assert!(!emulator.take_pending_bell(), "{case:?}");
                assert_eq!(row_text(&emulator, 0).trim_end(), "ab", "{case:?}");
            }
        }
        let long = format!("\x1b]9;4;1;{}\x07", "9".repeat(MAX_ATTENTION_BYTES * 2));
        let mut emulator = Emulator::new(20, 2, 10);
        emulator.feed(long.as_bytes());
        assert_eq!(emulator.take_pending_attention(), None);
    }

    /// Only a first field of exactly `4` is progress. A message that starts
    /// with 4, or any other OSC 9 text, is still attention.
    #[test]
    fn osc9_messages_that_start_with_4_are_still_attention() {
        for (body, message) in [
            ("4 files changed", "4 files changed"),
            ("42", "42"),
            ("4x;1;50", "4x;1;50"),
            (" 4;1;50", " 4;1;50"),
            ("needs input", "needs input"),
        ] {
            for terminator in ["\x07", "\x1b\\"] {
                let mut emulator = Emulator::new(20, 2, 10);
                emulator.feed(format!("\x1b]9;{body}{terminator}").as_bytes());
                assert_eq!(
                    emulator.take_pending_attention().as_deref(),
                    Some(message),
                    "{body:?}"
                );
            }
        }
    }

    /// The same holds when the sequence arrives over several reads.
    #[test]
    fn osc9_progress_and_messages_split_across_reads() {
        let cases: [(&[u8], Option<&str>); 4] = [
            (b"\x1b]9;4;1;50\x07", None),
            (b"\x1b]9;4;3\x1b\\", None),
            (b"\x1b]9;4 files changed\x1b\\", Some("4 files changed")),
            (b"\x1b]9;needs input\x07", Some("needs input")),
        ];
        for (sequence, message) in cases {
            for split in 1..sequence.len() {
                let mut emulator = Emulator::new(20, 2, 10);
                emulator.feed(&sequence[..split]);
                emulator.feed(&sequence[split..]);
                emulator.feed(b"z");
                let case = String::from_utf8_lossy(sequence).into_owned();
                assert_eq!(
                    emulator.take_pending_attention().as_deref(),
                    message,
                    "{case:?} split at {split}"
                );
                assert_eq!(
                    row_text(&emulator, 0).trim_end(),
                    "z",
                    "{case:?} split at {split}"
                );
            }
            // One byte at a time.
            let mut emulator = Emulator::new(20, 2, 10);
            for byte in sequence {
                emulator.feed(std::slice::from_ref(byte));
            }
            assert_eq!(emulator.take_pending_attention().as_deref(), message);
        }
    }

    #[test]
    fn osc7577_reports_are_kept_whole_and_never_painted() {
        let mut emulator = Emulator::new(40, 2, 10);
        emulator.feed(b"a\x1b]7577;pid=7:time=9:clear=1:mac=00\x07b");
        emulator.feed(b"\x1b]7577;pid=8:argv=bnZpbQ==:mac=11\x1b\\c");
        assert_eq!(
            emulator.take_resume_reports(),
            [
                b"pid=7:time=9:clear=1:mac=00".to_vec(),
                b"pid=8:argv=bnZpbQ==:mac=11".to_vec()
            ]
        );
        assert!(emulator.take_resume_reports().is_empty());
        let row: String = (0..3)
            .map(|col| emulator.screen().view_cell(0, 0, col).character)
            .collect();
        assert_eq!(row, "abc");
    }

    #[test]
    fn osc7577_keeps_a_body_with_semicolons_as_sent() {
        let mut emulator = Emulator::new(40, 2, 10);
        emulator.feed(b"\x1b]7577;pid=7;x:mac=00\x07");
        assert_eq!(emulator.take_resume_reports(), [b"pid=7;x:mac=00".to_vec()]);
    }

    #[test]
    fn osc7577_takes_a_report_at_the_size_limit_and_ignores_a_longer_one() {
        let report = |body_len: usize, terminator: &[u8]| {
            let mut bytes = b"\x1b]7577;".to_vec();
            bytes.extend(std::iter::repeat_n(b'a', body_len));
            bytes.extend_from_slice(terminator);
            bytes
        };
        let mut emulator = Emulator::new(40, 2, 10);
        // The protocol's limit: 2 + 4 + 1 + body + terminator = 2048.
        emulator.feed(&report(2040, b"\x07"));
        emulator.feed(&report(2039, b"\x1b\\"));
        let taken = emulator.take_resume_reports();
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].len(), 2040);
        emulator.feed(&report(2041, b"\x07"));
        emulator.feed(&report(2040, b"\x1b\\"));
        assert!(emulator.take_resume_reports().is_empty());
    }

    #[test]
    fn osc7577_chunking_preserves_complete_reports_and_both_size_boundaries() {
        let mut seed = 7577u32;
        let widths: [usize; 48] = std::array::from_fn(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 16) % 97 + 1) as usize
        });
        for terminator in [&b"\x07"[..], &b"\x1b\\"[..]] {
            for length in [2048, 2049] {
                let body = vec![b'x'; length - 7 - terminator.len()];
                let packet = [&b"\x1b]7577;"[..], body.as_slice(), terminator].concat();
                for pattern in [&[1usize][..], &widths[..], &[2048, 1][..], &[2049][..]] {
                    let mut em = Emulator::new(10, 2, 0);
                    let mut offset = 0;
                    for &width in pattern.iter().cycle() {
                        let end = (offset + width).min(packet.len());
                        em.feed(&packet[offset..end]);
                        offset = end;
                        if end == packet.len() {
                            break;
                        }
                    }
                    let reports = em.take_resume_reports();
                    if length == 2048 {
                        assert_eq!(reports.as_slice(), std::slice::from_ref(&body));
                    } else {
                        assert!(reports.is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn osc7577_keeps_the_first_raw_reports_between_takes() {
        let mut emulator = Emulator::new(40, 2, 10);
        for index in 0..12 {
            emulator.feed(format!("\x1b]7577;n={index}\x07").as_bytes());
        }
        let taken = emulator.take_resume_reports();
        assert_eq!(taken.len(), 8);
        assert_eq!(taken[0], b"n=0");
        assert_eq!(taken[7], b"n=7");
    }

    #[test]
    fn osc7577_junk_cannot_crowd_out_a_well_formed_signed_report() {
        let mut emulator = Emulator::new(40, 2, 10);
        for _ in 0..100 {
            emulator.feed(b"\x1b]7577;junk\x07");
        }
        let valid = b"pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
        emulator.feed(&[b"\x1b]7577;".as_slice(), valid, b"\x07"].concat());

        let reports = emulator.take_resume_reports();
        assert_eq!(reports.len(), 8);
        assert_eq!(reports.last().map(Vec::as_slice), Some(valid.as_slice()));
    }

    #[test]
    fn feed_osc7_updates_emulator_cwd() {
        let mut emulator = Emulator::new(40, 10, 100);
        assert!(emulator.cwd().is_none());
        // BEL-terminated OSC 7
        let _ = emulator.feed(b"\x1b]7;file:///home/user/project\x07");
        assert_eq!(emulator.cwd(), Some(Path::new("/home/user/project")));
        // ST-terminated update
        let _ = emulator.feed(b"\x1b]7;file:///tmp\x1b\\");
        assert_eq!(emulator.cwd(), Some(Path::new("/tmp")));
    }

    #[test]
    fn feed_osc8_marks_cells_until_close_and_crosses_wrap() {
        let mut emulator = Emulator::new(4, 2, 10);
        let _ = emulator
            .feed(b"\x1b]8;id=manual;https://example.com/manual\x1b\\abcdef\x1b]8;;\x1b\\x");
        for (row, col) in [(0, 0), (0, 3), (1, 0), (1, 1)] {
            assert_eq!(
                emulator.screen().hyperlink_uri_at_view(0, row, col),
                Some("https://example.com/manual"),
                "linked cell at {row},{col}"
            );
        }
        assert_eq!(emulator.screen().hyperlink_uri_at_view(0, 1, 2), None);
    }

    #[test]
    fn feed_osc8_preserves_semicolons_and_accepts_bel_termination() {
        let mut emulator = Emulator::new(8, 1, 0);
        let _ = emulator.feed(b"\x1b]8;foo=bar:id=semi;https://example.com/a;b\x07L\x1b]8;;\x07");
        assert_eq!(
            emulator.screen().hyperlink_uri_at_view(0, 0, 0),
            Some("https://example.com/a;b")
        );
    }

    #[test]
    fn malformed_osc8_clears_the_previous_active_target() {
        let mut emulator = Emulator::new(4, 1, 0);
        let _ = emulator.feed(b"\x1b]8;;https://example.com\x1b\\a");
        let _ = emulator.feed(b"\x1b]8;only-params\x1b\\b");
        assert!(emulator.screen().row(0).unwrap()[0]
            .hyperlink_id()
            .is_some());
        assert_eq!(emulator.screen().row(0).unwrap()[1].hyperlink_id(), None);
    }

    #[test]
    fn feed_renders_kitty_query_reply_in_classic_mode() {
        // Classic (non-experimental) emulator must still answer the graphics query.
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
        let replies = emulator.take_pending_replies();
        assert!(
            replies.iter().any(|r| r == b"\x1b_Gi=31;OK\x1b\\"),
            "expected graphics OK reply, got {replies:?}"
        );
    }

    #[test]
    fn feed_stores_inline_png_image() {
        const RED_1X1_PNG_B64: &str =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mP4z8AAAAMBAQD3A0FDAAAAAElFTkSuQmCC";
        let mut emulator = Emulator::new(80, 24, 0);
        let seq = format!("\x1b_Ga=T,t=d,f=100,i=7;{RED_1X1_PNG_B64}\x1b\\");
        let _ = emulator.feed(seq.as_bytes());
        assert_eq!(emulator.images().len(), 1);
        assert_eq!(emulator.images()[0].id, 7);
    }

    #[test]
    fn feed_renders_lunatui_raw_rgba_upload_and_placement() {
        let mut emulator = Emulator::new(80, 24, 0);
        let stream = b"\x1b_Ga=t,i=7,f=32,s=1,v=1,q=2;AQIDBA==\x1b\\\
                       \x1b[3;4H\x1b_Ga=p,i=7,p=1,c=10,r=4,z=-1,C=1,q=2\x1b\\";
        let _ = emulator.feed(stream);

        let stored = emulator.image_by_id(7).expect("Lunatui raw upload");
        assert_eq!(&*stored.rgba, &[1, 2, 3, 4]);
        let placed = emulator.images().first().expect("Lunatui placement");
        assert_eq!(placed.id, 7);
        assert_eq!(placed.placement_id, 1);
        assert_eq!(placed.z, -1);
        assert_eq!((placed.cols, placed.rows), (10, 4));
        assert_eq!((placed.anchor_abs_line, placed.anchor_col), (2, 3));
    }

    fn feed_raw_rgba_image(emulator: &mut Emulator, id: u32, width: u32, height: u32, value: u8) {
        let len = usize::try_from(width)
            .unwrap()
            .checked_mul(usize::try_from(height).unwrap())
            .and_then(|pixels| pixels.checked_mul(4))
            .unwrap();
        let rgba = vec![value; len];
        let payload = graphics::base64::base64_encode_for_test(&rgba);
        let mut sequence = format!("\x1b_Ga=t,i={id},f=32,s={width},v={height},q=2;").into_bytes();
        sequence.extend_from_slice(payload.as_bytes());
        sequence.extend_from_slice(b"\x1b\\");
        let _ = emulator.feed(&sequence);
    }

    #[test]
    fn raw_rgba_replacement_evicts_oldest_raster_to_stay_within_retained_cap() {
        let mut emulator = Emulator::new(80, 24, 0);
        for id in 1..=5 {
            feed_raw_rgba_image(&mut emulator, id, 1000, 750, id as u8);
        }
        feed_raw_rgba_image(&mut emulator, 6, 500, 500, 6);
        {
            let state = emulator.export_state().unwrap();
            assert_eq!(state.graphics.retained_bytes, 16_000_000);
            assert_eq!(state.graphics.registry.len(), 6);
        }

        feed_raw_rgba_image(&mut emulator, 6, 1249, 750, 7);

        let state = emulator.export_state().unwrap();
        let ids: Vec<u32> = state
            .graphics
            .registry
            .iter()
            .map(|image| image.id)
            .collect();
        assert_eq!(ids, vec![2, 3, 4, 5, 6]);
        assert_eq!(state.graphics.retained_bytes, 15_747_000);
        let replacement = state.graphics.registry.last().unwrap();
        assert_eq!((replacement.width, replacement.height), (1249, 750));
        assert_eq!(replacement.rgba.first(), Some(&7));
    }

    #[test]
    fn feed_unicode_virtual_placement_and_placeholder_cells() {
        const RED_1X1_PNG_B64: &str =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mP4z8AAAAMBAQD3A0FDAAAAAElFTkSuQmCC";
        let mut emulator = Emulator::new(4, 2, 0);
        let transmit = format!("\x1b_Ga=t,t=d,f=100,i=7;{RED_1X1_PNG_B64}\x1b\\");
        let _ = emulator.feed(transmit.as_bytes());
        let _ = emulator.feed(b"\x1b_Ga=p,U=1,i=7,c=2,r=1\x1b\\");
        let cells =
            format!("\x1b[38:2:0:0:7m{KITTY_PLACEHOLDER}\u{0305}\u{0305}{KITTY_PLACEHOLDER}");
        let _ = emulator.feed(cells.as_bytes());
        assert!(emulator.images().is_empty());
        assert_eq!(emulator.image_by_id(7).map(|i| i.width), Some(1));
        let v = emulator.virtual_placement(7, 0).expect("virtual");
        assert_eq!((v.cols, v.rows), (2, 1));
        let row = emulator.screen().row(0).unwrap();
        assert_eq!(row[0].character, KITTY_PLACEHOLDER);
        assert_eq!(
            emulator.screen().view_cell(0, 0, 0).combining_marks(),
            &['\u{0305}', '\u{0305}']
        );
        assert_eq!(row[1].character, KITTY_PLACEHOLDER);
        assert!(emulator
            .screen()
            .view_cell(0, 0, 1)
            .combining_marks()
            .is_empty());
        assert_eq!(row[0].style.foreground, Color::Rgb { r: 0, g: 0, b: 7 });
    }

    #[test]
    fn resize_invalidates_images() {
        const B64: &str =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mP4z8AAAAMBAQD3A0FDAAAAAElFTkSuQmCC";
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(format!("\x1b_Ga=T,t=d,f=100,i=1;{B64}\x1b\\").as_bytes());
        assert_eq!(emulator.images().len(), 1);
        emulator.resize(100, 30);
        assert!(
            emulator.images().is_empty(),
            "resize must invalidate images"
        );
    }

    #[test]
    fn full_clear_invalidates_images() {
        const B64: &str =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mP4z8AAAAMBAQD3A0FDAAAAAElFTkSuQmCC";
        let mut emulator = Emulator::new(80, 24, 0);
        let _ = emulator.feed(format!("\x1b_Ga=T,t=d,f=100,i=1;{B64}\x1b\\").as_bytes());
        let _ = emulator.feed(b"\x1b[2J");
        assert!(emulator.images().is_empty());
    }

    fn feed_retained_alt_history() -> Emulator {
        let mut emulator = Emulator::new(80, 24, 10_000);
        emulator.set_retain_alt_history(true);
        let mut bytes = b"\x1b[?1049h\x1b[H".to_vec();
        for i in 1..=100 {
            bytes.extend_from_slice(format!("line-{i:03}\r\n").as_bytes());
        }
        let _ = emulator.feed(&bytes);
        assert!(emulator.screen().alt_active());
        assert_eq!(emulator.screen().history_len(), 77);
        emulator
    }

    fn history_row_text(emulator: &Emulator, depth: usize) -> String {
        (0..8)
            .map(|col| emulator.screen().history_view_cell(depth, 0, col).character)
            .collect()
    }

    #[test]
    fn alt_resize_keeps_retained_history() {
        // B2: reflowing against the stale primary cursor used to drain and
        // clip retained alt rows. Every geometry must keep all 77 rows.
        for (cols, rows) in [(100, 30), (100, 24), (60, 20)] {
            let mut emulator = feed_retained_alt_history();
            emulator.resize(cols, rows);
            assert_eq!(emulator.screen().history_len(), 77, "{cols}x{rows}");
            assert_eq!(emulator.screen().max_view_scroll(), 77, "{cols}x{rows}");
            assert_eq!(history_row_text(&emulator, 0), "line-078", "{cols}x{rows}");
            assert_eq!(history_row_text(&emulator, 76), "line-002", "{cols}x{rows}");
        }
    }
}

#[cfg(all(test, unix, feature = "pty"))]
mod child_fd_tests {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    fn wait_for_file(path: &Path) -> String {
        for _ in 0..500 {
            if let Ok(text) = std::fs::read_to_string(path) {
                if !text.is_empty() {
                    return text;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("child did not write {}", path.display());
    }

    fn fd_is_cloexec(fd: i32) -> bool {
        // SAFETY: F_GETFD only reads the descriptor's flags.
        unsafe { libc::fcntl(fd, libc::F_GETFD) & libc::FD_CLOEXEC != 0 }
    }

    /// A pipe whose descriptors are close-on-exec from the moment they exist.
    /// Linux creates them atomically. Other unix targets mark them straight after
    /// pipe, a window the API's check refuses to hide.
    fn cloexec_pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0i32; 2];
        #[cfg(target_os = "linux")]
        // SAFETY: pipe2 fills two fresh descriptors on success; checked below.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: pipe fills two fresh descriptors on success; checked below.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            for fd in fds {
                // SAFETY: fd was just returned by pipe; F_SETFD only changes its flags.
                assert_eq!(
                    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                    0
                );
            }
        }
        // SAFETY: both descriptors were just returned by pipe and are owned here.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn mapped_fd_is_seen_only_by_its_child_during_a_concurrent_spawn() {
        let dir = std::env::temp_dir().join(format!("pty-childfd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (read_end, write_end) = cloexec_pipe();
        drop(write_end);
        // The source is checked itself, before the API takes it.
        assert!(
            fd_is_cloexec(read_end.as_raw_fd()),
            "source must be created close-on-exec"
        );
        // The parent keeps its own copy open across the concurrent spawn below.
        let held = read_end.try_clone().unwrap();
        // A leaked inheritance would expose the source number, so the unmapped child
        // checks it as well as the target number.
        let source_num = read_end.as_raw_fd();

        let script = |name: &str| {
            format!(
                "if [ -e /dev/fd/3 ] || [ -e /dev/fd/{source_num} ]; then echo mapped > {d}/{name}; else echo missing > {d}/{name}; fi",
                d = dir.display()
            )
        };
        let env = BTreeMap::new();
        let size = portable_pty::PtySize::default();
        let mut mapped = PtySession::spawn_config_with_fds(
            "/bin/sh",
            &["-c".to_string(), script("mapped")],
            None,
            &env,
            size,
            vec![(read_end, 3)],
        )
        .unwrap();
        let mut plain = PtySession::spawn_config(
            "/bin/sh",
            &["-c".to_string(), script("plain")],
            None,
            &env,
            size,
        )
        .unwrap();

        assert_eq!(wait_for_file(&dir.join("mapped")), "mapped\n");
        assert_eq!(wait_for_file(&dir.join("plain")), "missing\n");
        mapped.wait().unwrap();
        plain.wait().unwrap();
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The concurrent handoff: the mapped spawn and an unmapped spawn fork at the same
    /// time while the parent still holds the source and a second close-on-exec
    /// descriptor for the same open file. The mapped child must see its target; the
    /// unmapped child must see neither the target nor the retained descriptor number.
    #[cfg(target_os = "linux")]
    #[test]
    fn concurrent_unmapped_spawn_does_not_inherit_the_mapped_source() {
        let dir = std::env::temp_dir().join(format!("pty-childfd-conc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (created, write_end) = cloexec_pipe();
        drop(write_end);
        // Move the source to a number distinct from the child target 3.
        // SAFETY: F_DUPFD_CLOEXEC returns a new close-on-exec descriptor >= 10 for an open fd.
        let moved = unsafe { libc::fcntl(created.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
        assert!(
            moved >= 10,
            "could not move the source above the target range"
        );
        // SAFETY: moved is a fresh descriptor owned by this test.
        let source = unsafe { OwnedFd::from_raw_fd(moved) };
        drop(created);
        // A second close-on-exec descriptor for the same open file, kept by the parent.
        let retained = source.try_clone().unwrap();
        let retained_num = retained.as_raw_fd();
        assert!(fd_is_cloexec(retained_num));
        assert_ne!(source.as_raw_fd(), 3);

        let mapped_script = format!(
            "if [ -e /dev/fd/3 ]; then echo target > {d}/mapped; else echo missing > {d}/mapped; fi",
            d = dir.display()
        );
        let plain_script = format!(
            "if [ -e /dev/fd/3 ] || [ -e /dev/fd/{retained_num} ]; then echo leaked > {d}/plain; else echo clean > {d}/plain; fi",
            d = dir.display()
        );
        let env = BTreeMap::new();
        let size = portable_pty::PtySize::default();
        let barrier = std::sync::Barrier::new(2);
        let (mut mapped, mut plain) = std::thread::scope(|scope| {
            let mapped_thread = scope.spawn(|| {
                barrier.wait();
                PtySession::spawn_config_with_fds(
                    "/bin/sh",
                    &["-c".to_string(), mapped_script],
                    None,
                    &env,
                    size,
                    vec![(source, 3)],
                )
                .unwrap()
            });
            let plain_thread = scope.spawn(|| {
                barrier.wait();
                PtySession::spawn_config(
                    "/bin/sh",
                    &["-c".to_string(), plain_script],
                    None,
                    &env,
                    size,
                )
                .unwrap()
            });
            (mapped_thread.join().unwrap(), plain_thread.join().unwrap())
        });

        assert_eq!(wait_for_file(&dir.join("mapped")), "target\n");
        assert_eq!(wait_for_file(&dir.join("plain")), "clean\n");
        mapped.wait().unwrap();
        plain.wait().unwrap();
        drop(retained);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inheritable_source_is_refused_before_any_child_starts() {
        let mut fds = [0i32; 2];
        // SAFETY: pipe fills two fresh descriptors on success; checked below.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: both descriptors were just returned by pipe and are owned here.
        let source = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: as above.
        drop(unsafe { OwnedFd::from_raw_fd(fds[1]) });
        assert!(
            !fd_is_cloexec(source.as_raw_fd()),
            "a plain pipe starts inheritable"
        );
        let env = BTreeMap::new();
        let result = PtySession::spawn_config_with_fds(
            "/bin/sh",
            &["-c".to_string(), "true".to_string()],
            None,
            &env,
            portable_pty::PtySize::default(),
            vec![(source, 3)],
        );
        assert!(result.is_err(), "an inheritable source must be refused");
    }

    #[test]
    fn duplicate_or_low_targets_are_rejected_before_spawn() {
        let (a, b) = cloexec_pipe();
        let env = BTreeMap::new();
        let size = portable_pty::PtySize::default();
        let low = PtySession::spawn_config_with_fds(
            "/bin/sh",
            &["-c".to_string(), "true".to_string()],
            None,
            &env,
            size,
            vec![(a, 2)],
        );
        assert!(low.is_err());
        let dup = PtySession::spawn_config_with_fds(
            "/bin/sh",
            &["-c".to_string(), "true".to_string()],
            None,
            &env,
            size,
            vec![(b.try_clone().unwrap(), 4), (b, 4)],
        );
        assert!(dup.is_err());
    }

    #[cfg(unix)]
    mod tty_state {
        use super::*;
        use std::time::{Duration, Instant};

        fn sh(script: &str) -> PtySession {
            PtySession::spawn("/bin/sh", ["-c", script], portable_pty::PtySize::default())
                .expect("spawn")
        }

        fn wait_for(mut done: impl FnMut() -> bool) -> bool {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end {
                if done() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }

        #[test]
        fn a_new_pty_is_canonical_with_echo() {
            let mut s = sh("sleep 30");
            assert_eq!(
                s.tty_modes(),
                Some(TtyModes {
                    canonical: true,
                    echo: true
                })
            );
            s.kill_and_reap();
        }

        #[test]
        fn the_flags_follow_what_the_program_sets_and_each_is_read_on_its_own() {
            for (set, want) in [
                ("-icanon -echo", (false, false)),
                ("-icanon echo", (false, true)),
                ("icanon -echo", (true, false)),
            ] {
                let mut s = sh(&format!("stty {set}; sleep 30"));
                let want = TtyModes {
                    canonical: want.0,
                    echo: want.1,
                };
                assert!(
                    wait_for(|| s.tty_modes() == Some(want)),
                    "stty {set}: {:?}",
                    s.tty_modes()
                );
                s.kill_and_reap();
            }
        }

        #[test]
        fn the_foreground_group_is_the_child_without_job_control() {
            let mut s = sh("sleep 30");
            let pid = i32::try_from(s.process_id().expect("pid")).expect("pid fits");
            assert_eq!(s.foreground_process_group(), Some(pid));
            s.kill_and_reap();
        }

        #[test]
        fn a_job_in_front_has_its_own_group() {
            // With job control on, the shell runs a command in a group of its
            // own and gives it the terminal.
            let mut s = sh("set -m; sleep 30");
            let pid = i32::try_from(s.process_id().expect("pid")).expect("pid fits");
            assert!(
                wait_for(|| s
                    .foreground_process_group()
                    .is_some_and(|group| group != pid)),
                "the group stayed {:?}, the shell's {pid}",
                s.foreground_process_group()
            );
            s.kill_and_reap();
        }

        fn read_until_contains(session: &mut PtySession, acc: &mut String, needle: &str) {
            let mut buf = [0u8; 256];
            while !acc.contains(needle) {
                let n = session.read_output(&mut buf).expect("read PTY output");
                assert!(
                    n > 0,
                    "unexpected EOF before observing {needle:?} in {acc:?}"
                );
                acc.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        }

        fn drain_to_eof(session: &mut PtySession, acc: &mut String) {
            let mut buf = [0u8; 256];
            loop {
                match session.read_output(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
                    Err(err) if err.raw_os_error() == Some(libc::EIO) => break,
                    Err(err) => panic!("drain PTY output: {err}"),
                }
            }
        }

        fn advance_gate(gate_write: &OwnedFd) {
            use std::os::fd::AsRawFd;
            let go = b"1\n";
            // SAFETY: `gate_write` is an open pipe write end; writing 2 bytes is valid.
            assert_eq!(
                unsafe { libc::write(gate_write.as_raw_fd(), go.as_ptr().cast(), go.len()) },
                2
            );
        }

        #[test]
        fn unread_input_bytes_reports_queued_canonical_input_until_child_reads() {
            let (gate_read, gate_write) = cloexec_pipe();
            let env = BTreeMap::new();
            let mut session = PtySession::spawn_config_with_fds(
                "/bin/sh",
                &[
                    "-c".to_string(),
                    "printf 'READY\\n'; read _ <&3; IFS= read -r line; printf 'GOT:%s\\n' \"$line\"; read _ <&3 || true"
                        .to_string(),
                ],
                None,
                &env,
                portable_pty::PtySize::default(),
                vec![(gate_read, 3)],
            )
            .expect("spawn gated shell");

            let mut output = String::new();
            read_until_contains(&mut session, &mut output, "READY");
            assert_eq!(session.unread_input_bytes(), Some(0));

            let mut writer = session.take_input_writer().expect("take writer");
            writer.write_all(b"hello-pty\n").expect("write input");
            writer.flush().expect("flush input");

            // Waiting for the PTY echo ensures the line discipline has queued
            // the input bytes for the slave on both macOS and Linux.
            read_until_contains(&mut session, &mut output, "hello-pty");
            assert_eq!(session.unread_input_bytes(), Some(10));

            // Advance the child past the first gate while keeping it alive on
            // the second gate so we assert `Some(0)` while the slave is open.
            advance_gate(&gate_write);
            read_until_contains(&mut session, &mut output, "GOT:hello-pty");
            assert_eq!(session.unread_input_bytes(), Some(0));

            drop(gate_write);
            drain_to_eof(&mut session, &mut output);
            drop(writer);
            let status = session.wait().expect("wait child");
            assert!(status.success(), "child failed: {status:?}");
            assert_eq!(session.unread_input_bytes(), None);
        }

        #[test]
        fn unread_input_bytes_reports_partial_noncanonical_input() {
            let (gate_read, gate_write) = cloexec_pipe();
            let env = BTreeMap::new();
            let mut session = PtySession::spawn_config_with_fds(
                "/bin/sh",
                &[
                    "-c".to_string(),
                    "stty -icanon min 1; printf 'RAWREADY\\n'; read _ <&3; dd bs=3 count=1 2>/dev/null | { IFS= read -r part; printf 'PART:%s\\n' \"$part\"; }; read _ <&3 || true"
                        .to_string(),
                ],
                None,
                &env,
                portable_pty::PtySize::default(),
                vec![(gate_read, 3)],
            )
            .expect("spawn raw-mode shell");

            let mut output = String::new();
            read_until_contains(&mut session, &mut output, "RAWREADY");

            let mut writer = session.take_input_writer().expect("take writer");
            writer.write_all(b"abc").expect("write partial input");
            writer.flush().expect("flush partial input");

            read_until_contains(&mut session, &mut output, "abc");
            assert_eq!(session.unread_input_bytes(), Some(3));

            advance_gate(&gate_write);
            read_until_contains(&mut session, &mut output, "PART:abc");
            assert_eq!(session.unread_input_bytes(), Some(0));

            drop(gate_write);
            drain_to_eof(&mut session, &mut output);
            drop(writer);
            let status = session.wait().expect("wait child");
            assert!(status.success(), "child failed: {status:?}");
        }

        #[test]
        fn unread_input_bytes_returns_none_for_missing_or_non_tty_paths() {
            assert_eq!(
                unread_input_bytes_on_tty(Path::new("/nonexistent/prismattyc-pt212-tty")),
                None
            );
            assert_eq!(unread_input_bytes_on_tty(Path::new("/dev/null")), None);
        }
    }
}

#[cfg(all(test, unix, feature = "pty"))]
mod handoff_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn size() -> PtySize {
        PtySize {
            rows: 8,
            cols: 40,
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    fn alive(pid: u32) -> bool {
        // SAFETY: signal 0 only checks that the pid exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    /// Read from `session` until `needle` shows up, or panic after a few seconds.
    fn read_until(session: &mut PtySession, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        let mut buffer = [0u8; 256];
        while Instant::now() < deadline {
            match session.read_output(&mut buffer) {
                Ok(0) => break,
                Ok(count) => seen.extend_from_slice(&buffer[..count]),
                Err(error) => panic!("read failed: {error}"),
            }
            if String::from_utf8_lossy(&seen).contains(needle) {
                return String::from_utf8_lossy(&seen).into_owned();
            }
        }
        panic!(
            "{needle:?} never arrived: {:?}",
            String::from_utf8_lossy(&seen)
        );
    }

    /// A released session leaves its program running, and the adopting session
    /// can write to it, read from it and reap it.
    #[test]
    fn a_released_program_keeps_running_and_the_adopter_drives_and_reaps_it() {
        let mut first = PtySession::spawn("cat", [] as [&str; 0], size()).expect("spawn cat");
        let pid = first.process_id().expect("pid");
        let mut writer = first.take_input_writer().expect("writer");
        writer.write_all(b"before\n").expect("write");
        read_until(&mut first, "before\r\nbefore");
        release_writer(writer);
        let (master, released_pid) = first.release().expect("release");
        assert_eq!(released_pid, Some(pid));
        // Dropping the first session neither signalled cat nor sent it EOF.
        // cat also still echoes below.
        assert!(alive(pid), "cat ended when its session was released");

        let mut second = PtySession::adopt(master, pid, false).expect("adopt");
        assert_eq!(second.process_id(), Some(pid));
        assert!(second.try_wait().expect("try_wait").is_none());
        let mut writer = second.take_input_writer().expect("writer");
        writer.write_all(b"after\n").expect("write");
        read_until(&mut second, "after\r\nafter");

        drop(writer);
        second.kill_and_reap();
        assert!(!alive(pid), "the adopter did not end and reap cat");
    }

    /// The adopter reads the real exit status of a program that ends on its own.
    #[test]
    fn an_adopted_program_reports_its_exit_code() {
        let mut first = PtySession::spawn("sh", ["-c", "read x; exit 7"], size()).expect("spawn");
        let pid = first.process_id().expect("pid");
        let writer = first.take_input_writer().expect("writer");
        release_writer(writer);
        let (master, _) = first.release().expect("release");
        let mut second = PtySession::adopt(master, pid, false).expect("adopt");
        // Keep reading output: a program cannot finish exiting while its echo
        // waits in the PTY (macOS drains the tty on exit).
        let mut reader = second.take_reader().expect("reader");
        let drain = std::thread::spawn(move || {
            let mut buffer = [0u8; 256];
            while matches!(reader.read(&mut buffer), Ok(count) if count > 0) {}
        });
        let mut writer = second.take_input_writer().expect("writer");
        writer.write_all(b"go\n").expect("write");
        let status = second.wait().expect("wait");
        drop(second);
        drain.join().expect("drain");
        assert_eq!(status.exit_code(), 7);
        release_writer(writer);
    }

    /// An already reaped program's pid may name another process now, so the
    /// adopter never signals it.
    #[test]
    fn an_adopted_exited_pane_never_signals_its_old_pid() {
        let mut stand_in = PtySession::spawn("sleep", ["30"], size()).expect("spawn sleep");
        let other = stand_in.process_id().expect("pid");
        let first = PtySession::spawn("true", [] as [&str; 0], size()).expect("spawn true");
        let (master, _) = first.release().expect("release");
        // Pretend `true` was reaped and its pid reused by `sleep`.
        let mut adopted = PtySession::adopt(master, other, true).expect("adopt");
        assert!(adopted.try_wait().expect("try_wait").is_none());
        adopted.kill_and_reap();
        drop(adopted);
        assert!(
            alive(other),
            "the adopter signalled a pid it had been told was reaped"
        );
        stand_in.kill_and_reap();
    }

    #[test]
    fn the_reader_fd_is_close_on_exec_and_reads_output() {
        let mut session =
            PtySession::spawn("sh", ["-c", "printf ready; sleep 5"], size()).expect("spawn");
        let fd = session.take_reader_fd().expect("reader fd");
        use std::os::fd::AsRawFd;
        // SAFETY: F_GETFD only reads the descriptor's flags.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
        let mut file = std::fs::File::from(fd);
        let mut seen = Vec::new();
        let mut buffer = [0u8; 64];
        let deadline = Instant::now() + Duration::from_secs(10);
        while !String::from_utf8_lossy(&seen).contains("ready") && Instant::now() < deadline {
            let count = file.read(&mut buffer).expect("read");
            seen.extend_from_slice(&buffer[..count]);
        }
        assert!(String::from_utf8_lossy(&seen).contains("ready"));
        assert!(session.take_reader_fd().is_err(), "a second take must fail");
    }
}
