//! Optional user config file with hot reload.
//!
//! `$PRISMATTYC_CONFIG`, else `$XDG_CONFIG_HOME/prismattyc/config.toml`, else
//! `~/.config/prismattyc/config.toml`. CLI flags and `PRISMATTYC_*` env vars always win
//! over the file, at startup and across reloads. Reload delivery is a 1s
//! mtime poller on the file path (not the parent directory). Rename-replace
//! flips the inode, so editor saves are caught without inotify.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::MAX_INITIAL_PANES;

pub const FONT_PX_RANGE: std::ops::RangeInclusive<f32> = 6.0..=72.0;
pub const SPACING_PX_RANGE: std::ops::RangeInclusive<usize> = 0..=128;
pub const DEFAULT_WINDOW_PADDING_PX: usize = 3;
pub const DEFAULT_PANE_GAP_PX: usize = 3;
pub const DEFAULT_PANE_PADDING_PX: usize = 5;
pub const DEFAULT_BELL_TOASTER_MS: u64 = 10_000;
pub const BELL_TOASTER_MS_RANGE: std::ops::RangeInclusive<u64> = 500..=60_000;
pub const PTY_DRAIN_BUDGET_MS_RANGE: std::ops::RangeInclusive<u64> = 1..=1_000;
pub const DEFAULT_PTY_DRAIN_BUDGET_MS: u64 = 8;
pub const DEFAULT_BACKGROUND_OPACITY: f32 = 0.35;
pub const BACKGROUND_OPACITY_RANGE: std::ops::RangeInclusive<f32> = 0.0..=1.0;
pub const DEFAULT_BACKGROUND_BLUR_PX: u32 = 0;
pub const BACKGROUND_BLUR_PX_RANGE: std::ops::RangeInclusive<u32> = 0..=64;
pub const DEFAULT_PANE_OPACITY: f32 = 1.0;
/// Fully opaque window. Below 1.0 the window ground carries alpha (PT-87).
pub const DEFAULT_WINDOW_OPACITY: f32 = 1.0;
pub const DEFAULT_WINDOW_BLUR: bool = false;
/// Immediate chrome-hover blend. Dark themes brighten; light themes darken.
pub const DEFAULT_HOVER_BLEND: f32 = 0.10;
pub const HOVER_BLEND_RANGE: std::ops::RangeInclusive<f32> = 0.0..=0.3;
/// Spaces rail edge (PT-91).
pub const DEFAULT_SPACE_RAIL: &str = "bottom";
/// Widest spaces-rail chip in cells; chips fit their labels (PT-123).
/// `0` means the built-in cap of 28.
pub const DEFAULT_SPACE_RAIL_CHIP_COLS: usize = 0;
pub const SPACE_RAIL_CHIP_COLS_RANGE: std::ops::RangeInclusive<usize> = 6..=40;
pub const DEFAULT_WALKTHROUGH_VOICE: &str = "default";

/// Render instrumentation output. Off keeps the hot path silent; `osd` paints
/// the last frame on screen; `log` writes it to stderr; `both` does both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum RenderTimer {
    #[default]
    Off,
    Osd,
    Log,
    Both,
}

impl RenderTimer {
    pub fn shows_osd(self) -> bool {
        matches!(self, Self::Osd | Self::Both)
    }

    pub fn logs(self) -> bool {
        matches!(self, Self::Log | Self::Both)
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MacosPresent {
    #[default]
    Tiles,
    Iosurface,
}

#[cfg(any(target_os = "macos", test))]
impl MacosPresent {
    pub fn parse(raw: Option<&str>) -> std::result::Result<Self, &str> {
        match raw {
            None | Some("tiles") => Ok(Self::Tiles),
            Some("iosurface") => Ok(Self::Iosurface),
            Some(other) => Err(other),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum TabStripMode {
    #[default]
    Auto,
    Always,
    Multi,
}

/// Host chrome look (#104, #114). `graphite` (default) is the tabs bar, pane
/// title rows, and spaces bar. `classic` keeps the original chrome and stays
/// selectable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum ChromeStyle {
    Classic,
    #[default]
    Graphite,
}

/// Graphite bar background preset (#108). `graphite` (default) is the
/// shipped look; `harbor` and `moss` recolor both bars, and `plum` renders
/// Plum on dark themes and Sand on light ones. Only read when
/// `chrome_style = "graphite"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum BarColor {
    #[default]
    Graphite,
    Harbor,
    Moss,
    Plum,
}

/// Multi-pane title row (PT-190). `focused` shows the focused pane's OSC
/// title; `hover` keeps the PT-148 handle-hover preview only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum PaneTitlesMode {
    #[default]
    Focused,
    Hover,
}

/// Chrome arrangement (issue #113). `bars` (default) keeps the tabs rail
/// plus spaces bar; `sidebar` replaces both with one collapsible tree.
/// Only read when `chrome_style = "graphite"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum LayoutMode {
    #[default]
    Bars,
    Sidebar,
}

impl LayoutMode {
    /// The `layout` value as written in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            LayoutMode::Bars => "bars",
            LayoutMode::Sidebar => "sidebar",
        }
    }
}

/// Which status toasts show (#171). `all` (default) shows every status
/// message; `errors` shows only failures; `off` shows none. Hidden messages
/// stay in Recent messages. Bell, paste, and drag chips have their own keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum ToastLevel {
    #[default]
    All,
    Errors,
    Off,
}

impl ToastLevel {
    pub fn parse(raw: &str) -> Option<Self> {
        [ToastLevel::All, ToastLevel::Errors, ToastLevel::Off]
            .into_iter()
            .find(|level| level.as_str() == raw)
    }

    /// The `toasts` value as written in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            ToastLevel::All => "all",
            ToastLevel::Errors => "errors",
            ToastLevel::Off => "off",
        }
    }
}

macro_rules! config_choice {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize, schemars::JsonSchema)]
        pub enum $name {
            $(#[serde(rename = $value)] $variant),+
        }
        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }
        }
    };
}
/// How terminal panes are drawn. Absent means `gpu`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum RendererMode {
    #[default]
    Gpu,
    Cpu,
}

config_choice!(FocusBorderAnimation { None => "none", LightCycle => "light-cycle" });
config_choice!(SessionNaming { Ask => "ask", Auto => "auto", Blank => "blank" });
config_choice!(SpaceStartup { Ask => "ask", Restore => "restore", Fresh => "fresh" });

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub struct ConfigFile {
    /// Tab strip visibility: `auto`, `always`, or `multi` (default `auto`).
    pub tab_strip: Option<TabStripMode>,
    /// Enable the complete settings editor. Off by default during rollout.
    pub settings_panel: Option<bool>,
    /// Open links with a plain click (default) or require Cmd/Ctrl-click.
    pub link_click: Option<crate::link_click::Mode>,
    /// Deliver pastes on the pane writer thread and encode image pastes off
    /// the main thread (#195). Default false.
    pub async_paste: Option<bool>,
    /// Multi-pane title row: `focused` (default) or `hover`. Sibling of
    /// `tab_strip` because TOML cannot nest a table under `tab_strip = "auto"`.
    pub pane_titles: Option<PaneTitlesMode>,
    /// Host chrome look: `graphite` (default) or `classic`. Hot-reloaded.
    /// A missing key follows this default, so a later flip reaches installs
    /// that did not pin the key.
    pub chrome_style: Option<ChromeStyle>,
    /// Graphite bar background: `graphite`, `harbor`, `moss`, or `plum` (Sand
    /// on light themes). Unset follows the theme's chrome (#160). Only read
    /// for `graphite` chrome.
    pub bar_color: Option<BarColor>,
    /// Chrome arrangement: `bars` (default) or `sidebar` (issue #113).
    /// Graphite and classic both honor `sidebar`.
    pub layout: Option<LayoutMode>,
    /// Expanded Spaces sidebar width in design pixels (issue #174). Default 256.
    /// The collapsed strip uses a fixed width and does not write this key.
    pub sidebar_width_px: Option<u32>,
    /// Spaces sidebar collapsed to the icon strip (issue #174). Default false.
    pub sidebar_collapsed: Option<bool>,
    /// Show harness-specific glyphs on sidebar pane rows (default true).
    pub sidebar_harness_icons: Option<bool>,
    /// Render timing output. Default `off`; hot-reloaded.
    pub render_timer: Option<RenderTimer>,
    /// macOS present path: `tiles` (default) or `iosurface`. Startup only.
    pub macos_present: Option<String>,
    /// Pane renderer. Absent or `gpu` draws terminal cells on the GPU and
    /// falls back to softbuffer when no adapter is available. `cpu` keeps
    /// the CPU rasterizer. Startup only.
    pub renderer: Option<RendererMode>,
    /// Maximum PTY parsing time per event-loop pump in milliseconds. Default 8; hot-reloaded.
    pub pty_drain_budget_ms: Option<u64>,
    /// Log every rendered frame when `render_timer` includes `log`. Default false.
    pub render_timer_log_every_frame: Option<bool>,
    /// Write host files on a worker thread. Startup only; default false.
    pub async_file_writes: Option<bool>,
    /// Named built-in theme, display name, config-local theme name, or an
    /// absolute path to a Prismattyc theme TOML file.
    pub theme: Option<String>,
    /// Parsed palette captured with this config delivery. Keeping the data in
    /// the snapshot means re-saving an unchanged config reloads a custom theme
    /// whose file contents changed.
    #[serde(skip)]
    pub(crate) resolved_theme: Option<crate::theme::Theme>,
    /// Focus border color: spectrum name (`coral`…`ink`) or 0-based index
    /// (bare integer or string). Validated by [`load`].
    #[serde(default, deserialize_with = "focus_border_spec")]
    #[schemars(with = "Option<FocusBorderSpec>")]
    pub focus_border: Option<String>,
    /// Focus border animation: `"light-cycle"` traces the border like a Tron
    /// light cycle on focus change; `"none"` (default) keeps it static.
    pub focus_border_animation: Option<FocusBorderAnimation>,
    /// Light-cycle sweep duration in milliseconds (50–5000; default 280).
    pub focus_border_animation_ms: Option<u64>,
    /// Draw the bright "vehicle" box at the sweep's leading edge (default
    /// true); `false` leaves only the growing trail.
    pub focus_border_animation_head: Option<bool>,
    /// Show the launch splash on the first window. Default true.
    /// Startup only. `--no-splash` and `PRISMATTYC_NO_SPLASH` still hide it.
    pub splash: Option<bool>,
    /// Start the daemon at login and restore the saved workspace. An absent
    /// choice migrates existing saved workspaces on, and new installs off.
    pub start_at_login: Option<bool>,
    /// Animate the launch splash's word art (beam sweep, reflection passes,
    /// lens flares). Default true; `false` shows the art static.
    pub splash_animation: Option<bool>,
    /// Reduced motion (issue #111): the focus ring appears instantly on
    /// focus change instead of sweeping. Default false.
    pub reduced_motion: Option<bool>,
    /// Install the pmux Agent Skill for detected agents on the first launch
    /// of each app version. Default true; `PRISMATTYC_NO_AGENT_SKILLS=1` wins.
    pub install_agent_skills: Option<bool>,
    /// Check for signed app releases automatically on launch and daily. Default true.
    pub automatic_update_checks: Option<bool>,
    /// Primary font path. `PRISMATTYC_HOST_FONT` still wins when set.
    pub font: Option<PathBuf>,
    /// Extra fallback faces, tried after the built-in chain.
    pub font_fallback: Option<Vec<PathBuf>>,
    /// Cell font size in px before display scaling.
    pub font_px: Option<f32>,
    /// Enable host-only OpenType shaping for eligible terminal-grid runs.
    /// Default false so the legacy ASCII raster path remains unchanged.
    pub font_ligatures: Option<bool>,
    /// OpenType feature tags. A tag may be prefixed with `-` to disable it.
    /// Defaults to `calt` and `liga` when ligatures are enabled.
    pub font_features: Option<Vec<String>>,
    /// Initial pane count. Startup only — never hot-applied.
    pub panes: Option<usize>,
    /// Window edge to pane chrome, in physical pixels.
    pub window_padding_px: Option<usize>,
    /// Gap between pane chrome rectangles, in physical pixels.
    pub pane_gap_px: Option<usize>,
    /// Pane chrome to terminal cell content, in physical pixels.
    pub pane_padding_px: Option<usize>,
    /// Spaces rail edge: `bottom` (default), `left`, `top`, `right`, `off`.
    pub space_rail: Option<crate::space_rail::RailSide>,
    /// Enable dragging and keyboard reordering of saved spaces. Default false.
    pub space_reorder: Option<bool>,
    /// Keep one pmuxd snapshot connection for periodic polls.
    /// Default true. Startup only: a reload does not start or stop the client.
    pub snapshot_client: Option<bool>,
    /// Partial frames restore and re-stroke only border rings that change.
    /// Default false. Hot-reloaded.
    pub selective_border_rings: Option<bool>,
    /// Widest spaces-rail chip in cells (6–40); chips fit their labels up
    /// to it. `0` (default) means 28.
    pub space_rail_chip_cols: Option<usize>,
    /// Fixed side rail width in cells. Default 18.
    pub space_rail_width_cols: Option<usize>,
    /// Recreate blank terminal layouts and working directories on restore.
    pub restore_blank_terminals: Option<bool>,
    /// Keep alternate-screen (full-screen TUI) scrollback reachable in host
    /// scroll and selection. Default false: classic live-only alt view.
    /// `--alt-screen-scrollback` and `PRISMATTYC_ALT_SCREEN_SCROLLBACK` win.
    pub alt_screen_scrollback: Option<bool>,
    /// Show live pane names below each Space name. Default true.
    pub space_rail_pane_names: Option<bool>,
    /// Legacy flat opt-out. `[spaces].autosave` wins when it is set.
    /// Missing both means on.
    pub space_autosave: Option<bool>,
    /// Ask for session names or assign suggested names automatically.
    pub session_naming: Option<SessionNaming>,
    /// Startup behavior: ask (default), restore, or fresh.
    pub space_startup: Option<SpaceStartup>,
    /// Flash the window on BEL (invert for ~120ms). Default true.
    pub visual_bell: Option<bool>,
    /// Use a static pane perimeter instead of the full-window visual flash and
    /// visible-pane BEL toast. Requires visual_bell; default false.
    pub pane_visual_bell: Option<bool>,
    /// Play the bundled "Zen" bell sound on BEL. Default true. Linux tries
    /// `paplay`, `pw-play`, `aplay`; macOS uses `afplay`.
    pub audible_bell: Option<bool>,
    /// Show a toast on the pane that rang BEL (" bell ", top-right).
    /// Default true.
    pub bell_toaster: Option<bool>,
    /// Bell toast linger in milliseconds (500–60000). Default 10000.
    pub bell_toaster_ms: Option<u64>,
    /// Show "Moving tab NAME → …" while a tab chip or pane handle is being
    /// dragged (PT-79). Default true.
    pub drag_toaster: Option<bool>,
    /// Status toasts: `all` (default), `errors`, or `off` (#171). Hot-reloaded.
    pub toasts: Option<ToastLevel>,
    /// Raise an OS notification on BEL while the window is unfocused.
    /// Default false. Linux: `notify-send`; macOS: `osascript`.
    pub os_notify_bell: Option<bool>,
    /// Play the attention cue when an agent asks for human input. Default true.
    pub attention_sound: Option<bool>,
    /// Draw the attention badge in the tab strip. Default true.
    pub attention_badge: Option<bool>,
    /// Raise an OS notification for attention when the pane is not selected or
    /// the window is unfocused. Default true.
    pub os_notify_attention: Option<bool>,
    /// Play bundled walkthrough narration clips. Default true. Missing clips
    /// stay silent. Hot-reloaded.
    pub walkthrough_audio: Option<bool>,
    /// Narration profile used when clips are regenerated. Generation
    /// time only; playback uses whatever clips are bundled. Default `default`.
    pub walkthrough_voice: Option<String>,
    /// Absolute path to a PNG painted under the cell grid. PNG only.
    pub background_image: Option<PathBuf>,
    /// How much of the image shows through (0 = flat theme bg). Default 0.35.
    pub background_opacity: Option<f32>,
    /// Box-blur radius in pixels (0..=64). Default 0.
    pub background_blur_px: Option<u32>,
    /// Cell-background opacity of the focused (or zoomed) pane. Default 1.0.
    pub pane_opacity_active: Option<f32>,
    /// Host-owned overlay surface opacity. When unset, follows the active
    /// pane opacity. Default 1.0 when set explicitly.
    pub overlay_opacity: Option<f32>,
    /// Cell-background opacity of every other pane. Default 1.0.
    pub pane_opacity_inactive: Option<f32>,
    /// Opacity of the window ground and default-background cells (0.0-1.0).
    /// Below 1.0 the window is created with an alpha visual so the desktop
    /// shows through. Default 1.0. Needs a present path that carries alpha.
    pub window_opacity: Option<f32>,
    /// Opacity of the chrome bars (tab strip, footer rail). Defaults to
    /// `window_opacity`.
    pub chrome_opacity: Option<f32>,
    /// Ask the compositor to blur what is behind the window. Default false.
    /// No-op where no blur protocol is reachable.
    pub window_blur: Option<bool>,
    /// Immediate interactive-chrome hover blend (0.0-0.3). Default 0.10.
    pub hover_blend: Option<f32>,
    /// Mux defaults. Host does not apply these; accepted so a shared
    /// `config.toml` with `[mux]` is not rejected.
    #[serde(default)]
    pub mux: Option<prismattyc_mux::MuxSection>,
    /// `[keys]`: host action name → chord string or array of chord strings
    /// (keybindings). Validated by [`load`]; an entry replaces that action's
    /// default chords. See `crate::keybind`.
    #[serde(default)]
    pub keys: Option<std::collections::BTreeMap<String, crate::keybind::KeysValue>>,
    /// `[key_contexts.<context>]`: bindings that act in one part of the app
    /// (the terminal, the macOS menu). Same values as `[keys]`, plus tables
    /// with `match`, `when` and `confirm_reserved`.
    #[serde(default)]
    pub key_contexts: Option<crate::keybind::KeyContexts>,
    /// `[[key_sends]]`: chords that send fixed bytes to the program in the
    /// terminal (at most 16 bytes each). Only a person edits these.
    #[serde(default)]
    pub key_sends: Option<Vec<crate::keybind::KeySend>>,
    /// Add standard macOS Command-key bindings before applying `[keys]`.
    /// Defaults off so these new shortcuts can be enabled explicitly.
    pub macos_shortcuts: Option<bool>,
    /// Plain Ctrl+C copies a multi-cell selection instead of sending the
    /// interrupt. Defaults off: Ctrl+C must stay a reliable interrupt.
    pub smart_ctrl_c: Option<bool>,
    /// `[a11y]` (accessibility). Defaults on when the table is absent.
    #[serde(default)]
    pub a11y: Option<A11ySection>,
    /// `[spaces]` arrangement autosave. See [`ConfigFile::space_autosave_enabled`].
    #[serde(default)]
    pub spaces: SpacesSection,
    /// `[theme_overrides]` (PT-207). Recolours keys of the named theme;
    /// applied by [`load`] so hot reload and the picker both keep them.
    #[serde(default)]
    pub theme_overrides: Option<crate::theme::ThemeOverrides>,
    /// `[[remote]]` SSH destinations for remote Spaces (issue #24).
    /// Validated by [`load`]; see [`ConfigFile::remote_destinations`].
    #[serde(default)]
    pub remote: Option<Vec<prismattyc_mux::remote_catalog::RemoteDestinationEntry>>,
    /// Ignored future field names from the parsed file. Not a config key.
    #[serde(skip)]
    pub(crate) unknown_warnings: Vec<String>,
}

/// Host accessibility switches (PT-173 / PT-175).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub struct A11ySection {
    pub os_tree: Option<bool>,
    pub announce: Option<bool>,
}

/// Space arrangement autosave (issue #161).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub struct SpacesSection {
    /// Save after a structural change. `None` follows [`ConfigFile::space_autosave`], then on.
    pub autosave: Option<bool>,
}

impl ConfigFile {
    /// The effective key table. Falls back to the defaults if the table
    /// somehow fails validation (it cannot after [`load`], but never panic).
    /// Validated `[[remote]]` destinations. Empty when none are configured.
    pub fn remote_destinations(
        &self,
    ) -> Result<Vec<prismattyc_mux::remote_catalog::SshDestination>> {
        prismattyc_mux::remote_catalog::parse_destinations(self.remote.as_deref().unwrap_or(&[]))
    }

    pub fn loaded_keymap(&self) -> crate::keybind::KeyMap {
        // macOS moves focus_left/right to Ctrl+Option+arrows unless [keys]
        // sets them. The generated template leaves those two keys commented
        // so this overlay applies to a fresh config on every OS.
        crate::keybind::KeyMap::from_config_full(
            self.keys.as_ref(),
            self.key_contexts.as_ref(),
            self.key_sends.as_deref(),
            self.macos_shortcuts.unwrap_or(false),
            cfg!(target_os = "macos"),
        )
        .unwrap_or_else(|_| crate::keybind::KeyMap::default())
    }

    pub fn macos_shortcuts(&self) -> bool {
        self.macos_shortcuts.unwrap_or(false)
    }

    pub fn smart_ctrl_c(&self) -> bool {
        self.smart_ctrl_c.unwrap_or(false)
    }

    /// Human-readable warnings for explicit `[keys]` entries that suppress
    /// the macOS Command shortcuts enabled by `macos_shortcuts = true`.
    /// Empty when the flag is off or every explicit entry keeps (or
    /// intentionally unbinds with `[]`) its Command chord.
    /// Warnings for future fields this build does not read. Values are never
    /// included, and unknown action names never enter the executable keymap.
    pub fn unknown_key_warnings(&self) -> &[String] {
        &self.unknown_warnings
    }

    /// Warnings from building the keymap: reserved keys bound on purpose,
    /// an unbound command palette.
    pub fn keymap_warnings(&self) -> Vec<String> {
        crate::keybind::KeyMap::from_config_full(
            self.keys.as_ref(),
            self.key_contexts.as_ref(),
            self.key_sends.as_deref(),
            self.macos_shortcuts(),
            cfg!(target_os = "macos"),
        )
        .map(|map| map.warnings().to_vec())
        .unwrap_or_default()
    }

    pub fn macos_override_warnings(&self) -> Vec<String> {
        if !self.macos_shortcuts() {
            return Vec::new();
        }
        crate::keybind::KeyMap::macos_suppressed_actions(self.keys.as_ref())
            .into_iter()
            .map(|(action, chord)| {
                format!(
                    "keys.{} replaces the macOS shortcut {chord}; add {chord:?} to keep both, or use {} = [] to leave it unbound",
                    action.name(),
                    action.name()
                )
            })
            .collect()
    }

    pub fn loaded_theme(&self) -> crate::theme::Theme {
        self.resolved_theme
            .clone()
            .unwrap_or_else(crate::theme::shipped_default)
    }

    pub fn render_timer(&self) -> RenderTimer {
        self.render_timer.unwrap_or_default()
    }

    pub fn pty_drain_budget_ms(&self) -> u64 {
        self.pty_drain_budget_ms
            .unwrap_or(DEFAULT_PTY_DRAIN_BUDGET_MS)
    }

    /// Long-lived snapshot cache. Missing means on; set false to opt out.
    pub fn snapshot_client_enabled(&self) -> bool {
        self.snapshot_client.unwrap_or(true)
    }

    pub fn render_timer_log_every_frame(&self) -> bool {
        self.render_timer_log_every_frame.unwrap_or(false)
    }

    pub fn async_file_writes(&self) -> bool {
        self.async_file_writes.unwrap_or(true)
    }

    pub fn tab_strip(&self) -> TabStripMode {
        self.tab_strip.unwrap_or_default()
    }

    pub fn pane_titles(&self) -> PaneTitlesMode {
        self.pane_titles.unwrap_or_default()
    }

    pub fn chrome_style(&self) -> ChromeStyle {
        self.chrome_style.unwrap_or_default()
    }

    pub fn layout(&self) -> LayoutMode {
        self.layout.unwrap_or_default()
    }

    /// Show the launch splash on the first window. Default true.
    pub fn splash(&self) -> bool {
        self.splash.unwrap_or(true)
    }

    /// Light-cycle sweep on focus change. Default on; an explicit
    /// `focus_border_animation = "none"` turns it off.
    pub fn light_cycle(&self) -> bool {
        !matches!(
            self.focus_border_animation,
            Some(FocusBorderAnimation::None)
        )
    }

    /// Automatically install the pmux Agent Skill. Default true.
    #[cfg(target_os = "macos")]
    pub fn install_agent_skills(&self) -> bool {
        self.install_agent_skills.unwrap_or(true)
    }

    /// Alternate-screen scrollback retention. Default false.
    pub fn alt_screen_scrollback(&self) -> bool {
        self.alt_screen_scrollback.unwrap_or(false)
    }

    /// accessibility: AccessKit registration. Default on.
    pub fn a11y_os_tree(&self) -> bool {
        self.a11y
            .as_ref()
            .and_then(|section| section.os_tree)
            .unwrap_or(true)
    }

    /// accessibility: live-region speech. Default on.
    pub fn a11y_announce(&self) -> bool {
        self.a11y
            .as_ref()
            .and_then(|section| section.announce)
            .unwrap_or(true)
    }

    pub fn window_padding_px(&self) -> usize {
        self.window_padding_px.unwrap_or(DEFAULT_WINDOW_PADDING_PX)
    }

    pub fn pane_gap_px(&self) -> usize {
        self.pane_gap_px.unwrap_or(DEFAULT_PANE_GAP_PX)
    }

    pub fn pane_padding_px(&self) -> usize {
        self.pane_padding_px.unwrap_or(DEFAULT_PANE_PADDING_PX)
    }

    /// `[spaces] autosave` when set, otherwise the legacy `space_autosave`
    /// key, otherwise on.
    pub fn space_autosave_enabled(&self) -> bool {
        match (self.spaces.autosave, self.space_autosave) {
            (Some(value), _) => value,
            (None, Some(value)) => value,
            (None, None) => true,
        }
    }

    /// Validated by [`load`]; an unknown spelling never reaches here.
    pub fn space_rail(&self) -> crate::space_rail::RailSide {
        self.space_rail.unwrap_or_default()
    }

    pub fn space_rail_chip_cols(&self) -> usize {
        self.space_rail_chip_cols
            .unwrap_or(DEFAULT_SPACE_RAIL_CHIP_COLS)
    }

    pub fn visual_bell(&self) -> bool {
        self.visual_bell.unwrap_or(true)
    }

    pub fn audible_bell(&self) -> bool {
        self.audible_bell.unwrap_or(true)
    }

    pub fn bell_toaster(&self) -> bool {
        self.bell_toaster.unwrap_or(true)
    }

    pub fn bell_toaster_ms(&self) -> u64 {
        self.bell_toaster_ms.unwrap_or(DEFAULT_BELL_TOASTER_MS)
    }

    pub fn drag_toaster(&self) -> bool {
        self.drag_toaster.unwrap_or(true)
    }

    pub fn toasts(&self) -> ToastLevel {
        self.toasts.unwrap_or_default()
    }

    pub fn link_click(&self) -> crate::link_click::Mode {
        self.link_click.unwrap_or_default()
    }

    pub fn async_paste(&self) -> bool {
        self.async_paste.unwrap_or(true)
    }

    pub fn os_notify_bell(&self) -> bool {
        self.os_notify_bell.unwrap_or(false)
    }

    pub fn attention_sound(&self) -> bool {
        self.attention_sound.unwrap_or(true)
    }

    pub fn attention_badge(&self) -> bool {
        self.attention_badge.unwrap_or(true)
    }

    pub fn os_notify_attention(&self) -> bool {
        self.os_notify_attention.unwrap_or(true)
    }

    pub fn walkthrough_audio(&self) -> bool {
        self.walkthrough_audio.unwrap_or(true)
    }

    pub fn background_opacity(&self) -> f32 {
        self.background_opacity
            .unwrap_or(DEFAULT_BACKGROUND_OPACITY)
    }

    pub fn background_blur_px(&self) -> u32 {
        self.background_blur_px
            .unwrap_or(DEFAULT_BACKGROUND_BLUR_PX)
    }

    pub fn pane_opacity_active(&self) -> f32 {
        self.pane_opacity_active.unwrap_or(DEFAULT_PANE_OPACITY)
    }

    /// Overlay surfaces follow the focused pane unless they have their own
    /// configured opacity. Clamp direct snapshots as a final safety net.
    pub fn overlay_opacity(&self) -> f32 {
        self.overlay_opacity
            .unwrap_or_else(|| self.pane_opacity_active())
            .clamp(0.0, 1.0)
    }

    pub fn pane_opacity_inactive(&self) -> f32 {
        self.pane_opacity_inactive.unwrap_or(DEFAULT_PANE_OPACITY)
    }

    pub fn window_opacity(&self) -> f32 {
        self.window_opacity.unwrap_or(DEFAULT_WINDOW_OPACITY)
    }

    /// Chrome bars follow `window_opacity` unless the key is set explicitly.
    pub fn chrome_opacity(&self) -> f32 {
        self.chrome_opacity.unwrap_or_else(|| self.window_opacity())
    }

    pub fn window_blur(&self) -> bool {
        self.window_blur.unwrap_or(DEFAULT_WINDOW_BLUR)
    }

    /// `renderer = "cpu"` keeps the CPU rasterizer. Anything else tries the GPU.
    pub fn forces_cpu_renderer(&self) -> bool {
        matches!(self.renderer, Some(RendererMode::Cpu))
    }

    pub fn hover_blend(&self) -> f32 {
        self.hover_blend.unwrap_or(DEFAULT_HOVER_BLEND)
    }

    pub fn font_ligatures(&self) -> bool {
        self.font_ligatures.unwrap_or(false)
    }

    pub fn font_features(&self) -> Vec<String> {
        self.font_features
            .clone()
            .unwrap_or_else(|| vec!["calt".to_string(), "liga".to_string()])
    }
}

/// OpenType feature tags use four ASCII alphanumeric characters or spaces.
/// A leading `-` disables the feature.
fn valid_feature_tag(tag: &str) -> bool {
    let body = tag.strip_prefix('-').unwrap_or(tag);
    body.len() == 4
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b' ')
}

/// `focus_border = "violet"` and `focus_border = 4` both work: TOML integers
/// are folded into the string form that `parse_focus_border` accepts.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum FocusBorderSpec {
    Text(String),
    Index(i64),
}

fn focus_border_spec<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(
        Option::<FocusBorderSpec>::deserialize(deserializer)?.map(|spec| match spec {
            FocusBorderSpec::Text(text) => text,
            FocusBorderSpec::Index(index) => index.to_string(),
        }),
    )
}

pub fn config_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os("PRISMATTYC_CONFIG") {
        return PathBuf::from(explicit);
    }
    let base = prismattyc_mux::platform::config_home()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            prismattyc_mux::platform::home_dir().map(|home| Path::new(&home).join(".config"))
        });
    base.map_or_else(
        || PathBuf::from("prismattyc-config.toml"),
        |base| base.join("prismattyc").join("config.toml"),
    )
}

/// Missing file is not an error (all defaults); unreadable or invalid is.
pub fn load(path: &Path) -> Result<ConfigFile> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ConfigFile::default())
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    parse(&raw, path)
}

/// Persist a built-in theme choice without reformatting the rest of the user
/// config. A sibling temporary file is fsynced and renamed so the config
/// poller sees one complete snapshot.
pub fn save_theme(path: &Path, theme_id: &str) -> Result<()> {
    crate::theme::load(Some(theme_id), path)?;
    save_preference(path, "theme", toml_edit::value(theme_id))
}

/// Save one preference atomically and preserve unrelated settings and comments.
pub fn save_preference(path: &Path, key: &str, value: toml_edit::Item) -> Result<()> {
    let value = crate::config_document::item_value(value)?;
    mutate_preference(path, |document| {
        crate::config_document::set_value(document, &[key.to_string()], Some(value))
    })
}

/// Write the canonical autosave path without replacing inline tables or siblings.
pub fn save_spaces_autosave(path: &Path, enabled: bool) -> Result<()> {
    mutate_preference(path, |document| {
        crate::config_document::set_value(
            document,
            &["spaces".into(), "autosave".into()],
            Some(enabled.into()),
        )
    })
}

/// Remove one top-level override while keeping its comments and other values.
pub fn clear_preference(path: &Path, key: &str) -> Result<()> {
    mutate_preference(path, |document| {
        crate::config_document::set_value(document, &[key.to_string()], None)
    })
}

fn mutate_preference(
    path: &Path,
    mutate: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<()>,
) -> Result<()> {
    prismattyc_mux::transact_config(path, |document| {
        mutate(document)?;
        parse(&document.to_string(), path)?;
        Ok(())
    })?
    .report();
    Ok(())
}

/// One host warning line. The key name is the whole extra detail.
pub fn host_warning_line(warning: &str) -> String {
    format!("prismattyc-host: warning: {warning}")
}

pub(crate) fn parse(raw: &str, path: &Path) -> Result<ConfigFile> {
    let raw_value: toml::Value =
        toml::from_str(raw).with_context(|| format!("parse {}", path.display()))?;
    let (known, mut warnings) = crate::config_schema::known(raw_value);
    warnings.extend(prismattyc_mux::mux_unknown_key_warnings(raw)?);
    let mut config: ConfigFile = known
        .try_into()
        .with_context(|| format!("parse {}", path.display()))?;
    config.unknown_warnings = warnings;
    for font in config
        .font
        .iter()
        .chain(config.font_fallback.iter().flatten())
    {
        if let Some(id) = font.to_str().filter(|id| id.starts_with("bundled:")) {
            anyhow::ensure!(
                crate::bundled_fonts::find(id).is_some(),
                "unknown bundled font {id:?}"
            );
        }
    }

    if let Some(spec) = config.focus_border.as_deref() {
        anyhow::ensure!(
            crate::raster::parse_focus_border(spec).is_some(),
            "focus_border {spec:?} is not a spectrum name or 0-6 index"
        );
    }
    config.remote_destinations()?;
    let mut theme = crate::theme::load(config.theme.as_deref(), path)?;
    if let Some(overrides) = &config.theme_overrides {
        crate::theme::apply_overrides(&mut theme, overrides)?;
    }
    config.resolved_theme = Some(theme);
    if let Some(animation) = config
        .focus_border_animation
        .map(crate::config::FocusBorderAnimation::as_str)
    {
        anyhow::ensure!(
            matches!(animation, "light-cycle" | "none"),
            "focus_border_animation {animation:?} is not \"light-cycle\" or \"none\""
        );
    }
    if let Some(ms) = config.focus_border_animation_ms {
        anyhow::ensure!(
            (50..=5000).contains(&ms),
            "focus_border_animation_ms {ms} outside 50..=5000"
        );
    }
    if let Some(ms) = config.bell_toaster_ms {
        anyhow::ensure!(
            BELL_TOASTER_MS_RANGE.contains(&ms),
            "bell_toaster_ms {ms} outside {:?}",
            BELL_TOASTER_MS_RANGE
        );
    }
    if let Some(ms) = config.pty_drain_budget_ms {
        anyhow::ensure!(
            PTY_DRAIN_BUDGET_MS_RANGE.contains(&ms),
            "pty_drain_budget_ms {ms} outside {:?}",
            PTY_DRAIN_BUDGET_MS_RANGE
        );
    }
    if let Some(px) = config.font_px {
        anyhow::ensure!(
            FONT_PX_RANGE.contains(&px),
            "font_px {px} outside {:?}",
            FONT_PX_RANGE
        );
    }
    if let Some(features) = config.font_features.as_ref() {
        for feature in features {
            anyhow::ensure!(
                valid_feature_tag(feature),
                "font_features tag {feature:?} must be four ASCII alphanumeric characters or spaces, optionally prefixed with '-'"
            );
        }
    }
    if let Some(panes) = config.panes {
        anyhow::ensure!(
            (1..=MAX_INITIAL_PANES).contains(&panes),
            "panes {panes} outside 1..={MAX_INITIAL_PANES}"
        );
    }
    crate::keybind::KeyMap::from_config_full(
        config.keys.as_ref(),
        config.key_contexts.as_ref(),
        config.key_sends.as_deref(),
        config.macos_shortcuts(),
        cfg!(target_os = "macos"),
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    for (name, value) in [
        ("window_padding_px", config.window_padding_px),
        ("pane_gap_px", config.pane_gap_px),
        ("pane_padding_px", config.pane_padding_px),
    ] {
        if let Some(value) = value {
            anyhow::ensure!(
                SPACING_PX_RANGE.contains(&value),
                "{name} {value} outside {:?}",
                SPACING_PX_RANGE
            );
        }
    }
    if let Some(mode) = config
        .session_naming
        .map(crate::config::SessionNaming::as_str)
    {
        anyhow::ensure!(
            matches!(mode, "ask" | "auto" | "blank"),
            "session_naming must be ask, auto, or blank"
        );
    }
    if let Some(startup) = config
        .space_startup
        .map(crate::config::SpaceStartup::as_str)
    {
        anyhow::ensure!(
            matches!(startup, "ask" | "restore" | "fresh"),
            "space_startup must be ask, restore, or fresh"
        );
    }
    if let Some(spec) = config.space_rail.map(crate::space_rail::RailSide::as_str) {
        anyhow::ensure!(
            crate::space_rail::RailSide::parse(spec).is_some(),
            "space_rail {spec:?} must be bottom, left, top, right, or off"
        );
    }
    if let Some(cols) = config.space_rail_width_cols {
        anyhow::ensure!(
            (8..=60).contains(&cols),
            "space_rail_width_cols must be between 8 and 60"
        );
    }
    if let Some(px) = config.sidebar_width_px {
        anyhow::ensure!(
            crate::sidebar_width::stored_width_ok(px),
            "sidebar_width_px must be between 200 and 2000"
        );
    }
    if let Some(cols) = config.space_rail_chip_cols {
        anyhow::ensure!(
            cols == 0 || SPACE_RAIL_CHIP_COLS_RANGE.contains(&cols),
            "space_rail_chip_cols {cols} must be 0 (auto) or inside {:?}",
            SPACE_RAIL_CHIP_COLS_RANGE
        );
    }
    if let Some(path) = config.background_image.as_ref() {
        anyhow::ensure!(
            path.is_absolute(),
            "background_image {:?} must be absolute",
            path
        );
    }
    if let Some(opacity) = config.background_opacity {
        anyhow::ensure!(
            BACKGROUND_OPACITY_RANGE.contains(&opacity),
            "background_opacity {opacity} outside {:?}",
            BACKGROUND_OPACITY_RANGE
        );
    }
    if let Some(blend) = config.hover_blend {
        anyhow::ensure!(
            HOVER_BLEND_RANGE.contains(&blend),
            "hover_blend {blend} outside {:?}",
            HOVER_BLEND_RANGE
        );
    }
    if let Some(blur) = config.background_blur_px {
        anyhow::ensure!(
            BACKGROUND_BLUR_PX_RANGE.contains(&blur),
            "background_blur_px {blur} outside {:?}",
            BACKGROUND_BLUR_PX_RANGE
        );
    }
    for (name, value) in [
        ("pane_opacity_active", config.pane_opacity_active),
        ("overlay_opacity", config.overlay_opacity),
        ("pane_opacity_inactive", config.pane_opacity_inactive),
        ("window_opacity", config.window_opacity),
        ("chrome_opacity", config.chrome_opacity),
    ] {
        if let Some(opacity) = value {
            anyhow::ensure!(
                BACKGROUND_OPACITY_RANGE.contains(&opacity),
                "{name} {opacity} outside {:?}",
                BACKGROUND_OPACITY_RANGE
            );
        }
    }
    Ok(config)
}

/// Watch for config changes. Each successful re-parse is sent as `Ok`; a
/// parse/validation failure of real file content is sent as `Err(message)` so
/// the host can surface it to the user (footer bar) instead of stderr only.
/// Mid-save transients (editor rename-away leaving the path briefly missing,
/// zero-length truncate-then-write) are silently skipped, never applied and
/// never reported — a delivery only ever comes from real file content. To
/// reset to defaults at runtime, save a file containing just a comment. The
/// returned watcher must be kept alive.
pub type WatchDelivery = std::result::Result<ConfigFile, String>;

const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Keep-alive for the config poller thread. Dropping it stops the loop.
pub struct ConfigWatch {
    _stop: mpsc::Sender<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    mtime: SystemTime,
    len: u64,
    ino: u64,
}

fn stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        mtime: meta.modified().ok()?,
        len: meta.len(),
        ino: {
            #[cfg(unix)]
            {
                std::os::unix::fs::MetadataExt::ino(&meta)
            }
            #[cfg(not(unix))]
            {
                0
            }
        },
    })
}

/// 1s mtime poller on the config *file*. `wake`, when set, rings a
/// `ControlFlow::Wait` host so a reload applies without waiting for the next
/// window event.
pub fn watch_with_wake(
    path: PathBuf,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(ConfigWatch, mpsc::Receiver<WatchDelivery>)> {
    if let Some(dir) = path.parent() {
        // Ensure the directory exists so a config created later still hot-loads.
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let (tx, rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel();
    let mut last = stamp(&path);
    thread::Builder::new()
        .name("prism-config-poll".into())
        .spawn(move || loop {
            match stop_rx.recv_timeout(POLL_INTERVAL) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let now = stamp(&path);
            if now == last {
                continue;
            }
            last = now;
            // ENOENT: keep polling so a late-created file still hot-loads.
            if now.is_none() {
                continue;
            }
            // Re-read here (not via `load`) so mid-save transients are separable:
            // a missing or zero-length file is an editor in mid-flight, not intent.
            let raw = match std::fs::read_to_string(&path) {
                Ok(raw) if raw.is_empty() => continue,
                Ok(raw) => raw,
                Err(_) => continue,
            };
            match parse(&raw, &path) {
                Ok(config) => {
                    let _ = tx.send(Ok(config));
                }
                Err(error) => {
                    eprintln!("prismattyc-host: config reload skipped: {error:#}");
                    let _ = tx.send(Err(format!("{error:#}")));
                }
            }
            if let Some(wake) = &wake {
                wake();
            }
        })?;
    Ok((ConfigWatch { _stop: stop_tx }, rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("prism-config-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn link_click_defaults_to_plain_and_accepts_modifier_mode() {
        assert_eq!(
            ConfigFile::default().link_click(),
            crate::link_click::Mode::Plain
        );
        let dir = temp_dir("link-click");
        let path = dir.join("config.toml");
        std::fs::write(&path, "link_click = \"modifier\"\n").unwrap();
        assert_eq!(
            load(&path).unwrap().link_click(),
            crate::link_click::Mode::Modifier
        );
        std::fs::write(&path, "link_click = \"unsupported\"\n").unwrap();
        assert!(load(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_destinations_load_and_invalid_entries_are_rejected() {
        let dir = temp_dir("remote");
        let path = dir.join("config.toml");
        assert!(ConfigFile::default()
            .remote_destinations()
            .unwrap()
            .is_empty());

        std::fs::write(
            &path,
            "[[remote]]\nid = \"devbox\"\nssh = \"devbox.lan\"\nlabel = \"Dev box\"\n\n[[remote]]\nid = \"lab\"\nssh = \"lab\"\n",
        )
        .unwrap();
        let destinations = load(&path).unwrap().remote_destinations().unwrap();
        assert_eq!(destinations.len(), 2);
        assert_eq!(destinations[0].ssh_alias.as_str(), "devbox.lan");
        assert_eq!(destinations[0].label, "Dev box");
        assert_eq!(destinations[1].label, "lab");

        for bad in [
            "[[remote]]\nid = \"x\"\nssh = \"-oProxyCommand=sh\"\n",
            "[[remote]]\nid = \"Bad Id\"\nssh = \"x\"\n",
            "[[remote]]\nid = \"x\"\nssh = \"a\"\n[[remote]]\nid = \"x\"\nssh = \"b\"\n",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(load(&path).is_err(), "{bad:?} must be rejected");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_paste_is_on_unless_disabled() {
        assert!(ConfigFile::default().async_paste());
        let dir = temp_dir("async-paste");
        let path = dir.join("config.toml");
        std::fs::write(&path, "async_paste = false\n").unwrap();
        assert!(!load(&path).unwrap().async_paste());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn macos_present_defaults_to_tiles_and_accepts_iosurface() {
        assert_eq!(MacosPresent::parse(None), Ok(MacosPresent::Tiles));
        assert_eq!(
            MacosPresent::parse(ConfigFile::default().macos_present.as_deref()),
            Ok(MacosPresent::Tiles)
        );
        assert_eq!(MacosPresent::parse(Some("tiles")), Ok(MacosPresent::Tiles));
        assert_eq!(
            MacosPresent::parse(Some("iosurface")),
            Ok(MacosPresent::Iosurface)
        );
        assert_eq!(MacosPresent::parse(Some("metal")), Err("metal"));

        let dir = temp_dir("macos-present");
        let path = dir.join("config.toml");
        std::fs::write(&path, "macos_present = \"iosurface\"\n").unwrap();
        assert_eq!(
            load(&path).unwrap().macos_present.as_deref(),
            Some("iosurface")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pty_drain_budget_defaults_to_eight_and_loads_override() {
        let dir = temp_dir("pty-drain-budget");
        let path = dir.join("config.toml");
        assert_eq!(ConfigFile::default().pty_drain_budget_ms(), 8);
        std::fs::write(&path, "pty_drain_budget_ms = 16\n").unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.pty_drain_budget_ms, Some(16));
        assert_eq!(loaded.pty_drain_budget_ms(), 16);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `smart_ctrl_c` is opt-in: Ctrl+C stays an interrupt unless enabled.
    #[test]
    fn smart_ctrl_c_is_off_unless_enabled() {
        let dir = temp_dir("smart-ctrl-c");
        let path = dir.join("config.toml");
        std::fs::write(&path, "").unwrap();
        assert!(!load(&path).unwrap().smart_ctrl_c());
        std::fs::write(&path, "smart_ctrl_c = true\n").unwrap();
        assert!(load(&path).unwrap().smart_ctrl_c());
    }

    #[test]
    fn missing_file_is_defaults_and_partial_files_parse() {
        let dir = temp_dir("parse");
        let path = dir.join("config.toml");
        assert_eq!(load(&path).unwrap(), ConfigFile::default());
        assert!(ConfigFile::default().install_agent_skills.unwrap_or(true));
        assert!(!ConfigFile::default().space_reorder.unwrap_or(false));
        assert!(ConfigFile::default().async_file_writes());
        assert!(ConfigFile::default().snapshot_client_enabled());
        assert!(!ConfigFile::default()
            .selective_border_rings
            .unwrap_or(false));

        std::fs::write(&path, "space_reorder = true\n").unwrap();
        assert!(load(&path).unwrap().space_reorder.unwrap_or(false));

        std::fs::write(&path, "async_file_writes = false\n").unwrap();
        assert!(!load(&path).unwrap().async_file_writes());
        std::fs::write(&path, "snapshot_client = true\n").unwrap();
        assert!(load(&path).unwrap().snapshot_client_enabled());
        std::fs::write(&path, "snapshot_client = false\n").unwrap();
        assert!(!load(&path).unwrap().snapshot_client_enabled());
        std::fs::write(&path, "selective_border_rings = true\n").unwrap();
        assert!(load(&path).unwrap().selective_border_rings.unwrap_or(false));

        std::fs::write(&path, "install_agent_skills = false\n").unwrap();
        assert!(!load(&path).unwrap().install_agent_skills.unwrap_or(true));

        std::fs::write(
            &path,
            "focus_border = \"violet\"\nfont_px = 18.0\nwindow_padding_px = 7\npane_gap_px = 9\npane_padding_px = 11\n",
        )
        .unwrap();
        let config = load(&path).unwrap();
        assert_eq!(config.focus_border.as_deref(), Some("violet"));
        assert_eq!(config.font_px, Some(18.0));
        assert_eq!(config.font, None);
        assert_eq!(config.window_padding_px(), 7);
        assert_eq!(config.pane_gap_px(), 9);
        assert_eq!(config.pane_padding_px(), 11);
        assert_eq!(config.font_ligatures, None);
        assert_eq!(config.font_features, None);
        assert!(!ConfigFile::default().font_ligatures());
        assert_eq!(
            ConfigFile::default().font_features(),
            vec!["calt".to_string(), "liga".to_string()]
        );

        // Bare-integer spelling folds into the index string form.
        std::fs::write(&path, "focus_border = 4\n").unwrap();
        assert_eq!(load(&path).unwrap().focus_border.as_deref(), Some("4"));
        // Both animation values load; anything else is rejected above.
        std::fs::write(
            &path,
            "[keys]\nsplit_right = \"ctrl+alt+enter\"\nfind = [\"ctrl+shift+f\", \"ctrl+alt+f\"]\n",
        )
        .unwrap();
        let keys = load(&path).unwrap();
        let map = keys.loaded_keymap();
        assert_eq!(
            map.spellings(crate::keybind::Action::SplitRight),
            vec!["ctrl+alt+enter".to_string()]
        );
        assert_eq!(map.chords(crate::keybind::Action::Find).len(), 2);
        std::fs::write(
            &path,
            "macos_shortcuts = true\n[keys]\ncopy = []\nnew_tab = \"ctrl+alt+t\"\n",
        )
        .unwrap();
        let mac_keys = load(&path).unwrap();
        let mac_map = mac_keys.loaded_keymap();
        assert!(mac_keys.macos_shortcuts());
        assert!(mac_map.chords(crate::keybind::Action::Copy).is_empty());
        assert_eq!(
            mac_map.spellings(crate::keybind::Action::NewTab),
            vec!["ctrl+alt+t".to_string()]
        );
        assert_eq!(
            mac_map.spellings(crate::keybind::Action::Paste),
            vec!["ctrl+shift+v".to_string(), "super+v".to_string()]
        );
        assert_eq!(
            ConfigFile::default().loaded_keymap(),
            crate::keybind::KeyMap::from_config_with_platform(
                None,
                false,
                cfg!(target_os = "macos")
            )
            .unwrap()
        );
        for bad in [
            "[keys]\nfind = \"ctrl+bogus\"\n",
            "[keys]\nfind = \"shift+f\"\n",
            "[keys]\nsplit_right = \"ctrl+shift+w\"\n",
            "[keys]\ncopy = \"ctrl+c\"\n",
        ] {
            std::fs::write(&path, bad).unwrap();
            let err = load(&path).unwrap_err().to_string();
            assert!(err.contains("keys"), "{bad}: {err}");
        }
        std::fs::write(
            &path,
            "font_ligatures = true\nfont_features = [\"liga\", \"-calt\"]\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(
            loaded.font_features,
            Some(vec!["liga".to_string(), "-calt".to_string()])
        );
        assert!(loaded.font_ligatures());
        assert_eq!(loaded.font_features(), vec!["liga", "-calt"]);
        std::fs::write(&path, "splash = false\n").unwrap();
        assert_eq!(load(&path).unwrap().splash, Some(false));
        assert!(!load(&path).unwrap().splash());
        assert_eq!(ConfigFile::default().splash, None);
        assert!(ConfigFile::default().splash());
        std::fs::write(&path, "splash_animation = false\n").unwrap();
        assert_eq!(load(&path).unwrap().splash_animation, Some(false));
        assert_eq!(ConfigFile::default().splash_animation, None);
        std::fs::write(&path, "focus_border_animation = \"light-cycle\"\n").unwrap();
        assert_eq!(
            load(&path)
                .unwrap()
                .focus_border_animation
                .map(crate::config::FocusBorderAnimation::as_str),
            Some("light-cycle")
        );
        std::fs::write(&path, "render_timer = \"osd\"\n").unwrap();
        assert_eq!(load(&path).unwrap().render_timer(), RenderTimer::Osd);
        std::fs::write(&path, "render_timer_log_every_frame = true\n").unwrap();
        assert!(load(&path).unwrap().render_timer_log_every_frame());
        assert!(!ConfigFile::default().render_timer_log_every_frame());
        // B1: alt-screen scrollback retention is off by default, opt-in by key.
        assert_eq!(ConfigFile::default().alt_screen_scrollback, None);
        assert!(!ConfigFile::default().alt_screen_scrollback());
        std::fs::write(&path, "alt_screen_scrollback = true\n").unwrap();
        assert_eq!(load(&path).unwrap().alt_screen_scrollback, Some(true));
        assert!(load(&path).unwrap().alt_screen_scrollback());
        for value in ["log", "both", "off"] {
            std::fs::write(&path, format!("render_timer = \"{value}\"\n")).unwrap();
            assert_eq!(load(&path).unwrap().render_timer().logs(), value != "off");
        }
        std::fs::write(&path, "render_timer = \"bogus\"\n").unwrap();
        assert!(load(&path).is_err());
        std::fs::write(&path, "focus_border_animation = \"none\"\n").unwrap();
        assert_eq!(
            load(&path)
                .unwrap()
                .focus_border_animation
                .map(crate::config::FocusBorderAnimation::as_str),
            Some("none")
        );
        std::fs::write(
            &path,
            "focus_border_animation_ms = 500\nfocus_border_animation_head = false\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.focus_border_animation_ms, Some(500));
        assert_eq!(loaded.focus_border_animation_head, Some(false));
        std::fs::write(&path, "theme = \"Rosé Pine Moon\"\n").unwrap();
        assert_eq!(
            load(&path).unwrap().theme.as_deref(),
            Some("Rosé Pine Moon")
        );
        std::fs::write(&path, "[mux]\ninstance = \"work\"\n").unwrap();
        assert_eq!(
            load(&path).unwrap().mux.and_then(|mux| mux.instance),
            Some("work".into())
        );
        // Bell keys: defaults, then explicit values.
        assert!(ConfigFile::default().visual_bell());
        assert!(ConfigFile::default().audible_bell());
        assert!(ConfigFile::default().bell_toaster());
        assert_eq!(ConfigFile::default().bell_toaster_ms(), 10_000);
        assert!(!ConfigFile::default().os_notify_bell());
        assert!(ConfigFile::default().attention_sound());
        assert!(ConfigFile::default().attention_badge());
        assert!(ConfigFile::default().os_notify_attention());
        assert_eq!(
            ConfigFile::default().background_opacity(),
            DEFAULT_BACKGROUND_OPACITY
        );
        assert_eq!(ConfigFile::default().background_blur_px(), 0);
        assert_eq!(ConfigFile::default().pane_opacity_active(), 1.0);
        assert_eq!(ConfigFile::default().overlay_opacity(), 1.0);
        assert_eq!(ConfigFile::default().pane_opacity_inactive(), 1.0);
        assert_eq!(
            ConfigFile::default().window_opacity(),
            DEFAULT_WINDOW_OPACITY
        );
        assert_eq!(
            ConfigFile::default().chrome_opacity(),
            DEFAULT_WINDOW_OPACITY
        );
        assert!(!ConfigFile::default().window_blur());
        assert_eq!(ConfigFile::default().hover_blend(), DEFAULT_HOVER_BLEND);
        assert_eq!(ConfigFile::default().chrome_style(), ChromeStyle::Graphite);
        assert_eq!(ConfigFile::default().pane_titles(), PaneTitlesMode::Focused);
        std::fs::write(&path, "pane_titles = \"hover\"\n").unwrap();
        assert_eq!(load(&path).unwrap().pane_titles(), PaneTitlesMode::Hover);
        std::fs::write(&path, "chrome_style = \"classic\"\n").unwrap();
        assert_eq!(load(&path).unwrap().chrome_style(), ChromeStyle::Classic);
        std::fs::write(&path, "chrome_style = \"graphite\"\n").unwrap();
        assert_eq!(load(&path).unwrap().chrome_style(), ChromeStyle::Graphite);
        assert_eq!(ConfigFile::default().layout(), LayoutMode::Bars);
        std::fs::write(&path, "layout = \"sidebar\"\n").unwrap();
        assert_eq!(load(&path).unwrap().layout(), LayoutMode::Sidebar);
        assert_eq!(ConfigFile::default().reduced_motion, None);
        assert!(!load(&path).unwrap().reduced_motion.unwrap_or(false));
        std::fs::write(&path, "reduced_motion = true\n").unwrap();
        assert!(load(&path).unwrap().reduced_motion.unwrap_or(false));
        assert_eq!(ConfigFile::default().bar_color, None);
        std::fs::write(&path, "bar_color = \"harbor\"\n").unwrap();
        assert_eq!(load(&path).unwrap().bar_color, Some(BarColor::Harbor));
        // chrome_opacity follows window_opacity unless set explicitly.
        let follows = ConfigFile {
            window_opacity: Some(0.8),
            ..ConfigFile::default()
        };
        assert_eq!(follows.chrome_opacity(), 0.8);
        let explicit = ConfigFile {
            window_opacity: Some(0.8),
            chrome_opacity: Some(0.5),
            ..ConfigFile::default()
        };
        assert_eq!(explicit.chrome_opacity(), 0.5);
        std::fs::write(&path, "window_opacity = 0.8\nchrome_opacity = 0.5\n").unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.window_opacity(), 0.8);
        assert_eq!(loaded.chrome_opacity(), 0.5);
        assert!(ConfigFile::default().background_image.is_none());
        std::fs::write(
            &path,
            "visual_bell = false\naudible_bell = false\nbell_toaster = false\nbell_toaster_ms = 15000\nos_notify_bell = true\nattention_sound = false\nattention_badge = false\nos_notify_attention = false\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert!(!loaded.visual_bell());
        assert!(!loaded.audible_bell());
        assert!(!loaded.bell_toaster());
        assert_eq!(loaded.bell_toaster_ms(), 15_000);
        assert!(loaded.os_notify_bell());
        assert!(!loaded.attention_sound());
        assert!(!loaded.attention_badge());
        assert!(!loaded.os_notify_attention());
        assert!(ConfigFile::default().walkthrough_audio());
        assert!(ConfigFile::default().walkthrough_voice.is_none());
        std::fs::write(&path, "walkthrough_voice = \"narrator-b\"\n").unwrap();
        assert_eq!(
            load(&path).unwrap().walkthrough_voice.as_deref(),
            Some("narrator-b")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_opacity_follows_pane_unless_explicit_and_clamps() {
        let follows = ConfigFile {
            pane_opacity_active: Some(0.65),
            ..ConfigFile::default()
        };
        assert_eq!(follows.overlay_opacity(), 0.65);

        let explicit = ConfigFile {
            pane_opacity_active: Some(0.65),
            overlay_opacity: Some(0.35),
            ..ConfigFile::default()
        };
        assert_eq!(explicit.overlay_opacity(), 0.35);

        let high = ConfigFile {
            overlay_opacity: Some(1.5),
            ..ConfigFile::default()
        };
        let low = ConfigFile {
            overlay_opacity: Some(-0.5),
            ..ConfigFile::default()
        };
        assert_eq!(high.overlay_opacity(), 1.0);
        assert_eq!(low.overlay_opacity(), 0.0);
    }

    #[test]
    fn macos_override_warnings_name_suppressed_command_shortcuts() {
        let dir = temp_dir("macos-warnings");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "macos_shortcuts = true\n[keys]\ncopy = \"ctrl+shift+c\"\n",
        )
        .unwrap();
        let config = load(&path).unwrap();
        let warnings = config.macos_override_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("keys.copy"), "{}", warnings[0]);
        assert!(warnings[0].contains("super+c"), "{}", warnings[0]);

        // Keeping the Command chord (or unbinding with []) stays silent.
        std::fs::write(
            &path,
            "macos_shortcuts = true\n[keys]\ncopy = [\"ctrl+shift+c\", \"super+c\"]\npaste = []\n",
        )
        .unwrap();
        assert!(load(&path).unwrap().macos_override_warnings().is_empty());

        // Flag off: explicit entries never warn.
        std::fs::write(&path, "[keys]\ncopy = \"ctrl+shift+c\"\n").unwrap();
        assert!(load(&path).unwrap().macos_override_warnings().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `toasts` (#171): default all; each mode loads; a Settings save
    /// survives a restart (a fresh load of the same file).
    #[test]
    fn toasts_level_defaults_to_all_and_round_trips_through_save() {
        assert_eq!(ConfigFile::default().toasts(), ToastLevel::All);
        let dir = temp_dir("toasts");
        let path = dir.join("config.toml");
        for (raw, level) in [
            ("all", ToastLevel::All),
            ("errors", ToastLevel::Errors),
            ("off", ToastLevel::Off),
        ] {
            std::fs::write(&path, format!("toasts = \"{raw}\"\n")).unwrap();
            assert_eq!(load(&path).unwrap().toasts(), level);
            assert_eq!(level.as_str(), raw);
        }
        std::fs::write(&path, "# mine\nbell_toaster = false\n").unwrap();
        save_preference(&path, "toasts", toml_edit::value(ToastLevel::Off.as_str())).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            raw.contains("# mine") && raw.contains("toasts = \"off\""),
            "{raw}"
        );
        let restarted = load(&path).unwrap();
        assert_eq!(restarted.toasts(), ToastLevel::Off);
        assert!(!restarted.bell_toaster());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_known_values_are_rejected() {
        let dir = temp_dir("invalid");
        let path = dir.join("config.toml");
        for bad in [
            "font_px = 200.0",
            "panes = 0",
            "panes = 99",
            "font_px = \"large\"",
            "focus_border = \"nope\"",
            "focus_border = 99",
            "window_padding_px = 129",
            "pane_gap_px = 129",
            "pane_padding_px = 129",
            "focus_border_animation = \"strobe\"",
            "focus_border_animation = 1",
            "focus_border_animation_ms = 10",
            "focus_border_animation_ms = 9000",
            "focus_border_animation_head = \"yes\"",
            "visual_bell = \"yes\"",
            "audible_bell = \"loud\"",
            "bell_toaster = 0",
            "bell_toaster_ms = 100",
            "bell_toaster_ms = 300000",
            "pty_drain_budget_ms = 0",
            "pty_drain_budget_ms = 1001",
            "os_notify_bell = 1",
            "font_features = [\"ligatures\"]",
            "font_features = [\"ca!t\"]",
            "theme = \"not-a-theme\"",
            "theme = \"../relative/theme.toml\"",
            "background_opacity = 1.5",
            "background_opacity = -0.1",
            "background_blur_px = 999",
            "background_image = \"relative.png\"",
            "pane_opacity_active = 1.5",
            "pane_opacity_active = -0.1",
            "overlay_opacity = 1.5",
            "overlay_opacity = -0.1",
            "pane_opacity_inactive = 2.0",
            "pane_opacity_inactive = -0.01",
            "window_opacity = 1.5",
            "window_opacity = -0.1",
            "chrome_opacity = 1.01",
            "window_blur = \"yes\"",
            "hover_blend = -0.01",
            "hover_blend = 0.31",
            "pane_titles = \"always\"",
            "chrome_style = \"glass\"",
            "bar_color = \"teal\"",
            "toasts = \"some\"",
            "toasts = false",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(load(&path).is_err(), "should reject: {bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn future_fields_and_actions_survive_known_edits_and_reload() {
        let dir = temp_dir("future-preservation");
        let path = dir.join("config.toml");
        let original = r##"# keep the introduction
future_root = { enabled = true, values = [1, 2] } # future root note
font_px = 15.0 # size note
[a11y]
announce = true
future_tree = { mode = "later" }
[spaces]
autosave = true
future_space = ["first", "second"]
[theme_overrides]
attention_badge = "#123456"
future_color = "#abcdef"
[mux]
instance = "work"
future_policy = { mode = "later" }
[keys]
copy = "ctrl+shift+c"
future_action = { not_a_chord = true }
[[remote]]
id = "devbox"
ssh = "devbox"
label = "Dev box"
future_remote = { values = [3, 4] }
"##;
        std::fs::write(&path, original).unwrap();
        save_preference(&path, "font_px", toml_edit::value(17.5)).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.font_px, Some(17.5));
        assert!(loaded.a11y_announce());
        assert_eq!(loaded.remote_destinations().unwrap()[0].label, "Dev box");
        assert!(loaded.keys.as_ref().unwrap().contains_key("copy"));
        assert!(!loaded.keys.as_ref().unwrap().contains_key("future_action"));
        assert_eq!(loaded.unknown_key_warnings().len(), 7);
        let raw = std::fs::read_to_string(&path).unwrap();
        for text in [
            "# keep the introduction",
            "# future root note",
            "# size note",
            "future_root = { enabled = true, values = [1, 2] }",
            "future_tree = { mode = \"later\" }",
            "future_space = [\"first\", \"second\"]",
            "future_color = \"#abcdef\"",
            "future_policy = { mode = \"later\" }",
            "future_action = { not_a_chord = true }",
            "future_remote = { values = [3, 4] }",
        ] {
            assert!(raw.contains(text), "lost {text:?}: {raw}");
        }
        let before = raw.clone();
        assert!(save_preference(&path, "font_px", toml_edit::value("large")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_projection_does_not_hide_bad_known_nested_values() {
        let dir = temp_dir("known-nested-invalid");
        let path = dir.join("config.toml");
        for raw in [
            "future = true\nfont_px = \"large\"",
            "[a11y]\nfuture = true\nannounce = \"yes\"",
            "[spaces]\nfuture = true\nautosave = \"yes\"",
            "[theme_overrides]\nfuture = true\ndefault_fg = \"bad\"",
            "[keys]\nfuture = {}\ncopy = \"not-a-chord\"",
            "[[remote]]\nfuture = true\nid = \"bad id\"\nssh = \"host\"",
            "remote = [1]\nfuture = true",
            "[mux]\nfuture = true\nattach_on_new = \"yes\"",
        ] {
            assert!(
                parse(raw, &path).is_err(),
                "accepted invalid known setting: {raw}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn separate_process_edits_merge_against_the_latest_document() {
        const CHILD: &str = "PRISMATTYC_CONFIG_WRITER_TEST";
        if let Ok(directory) = std::env::var(CHILD) {
            let dir = PathBuf::from(directory);
            let role = std::env::var("PRISMATTYC_CONFIG_WRITER_ROLE").unwrap();
            let path = dir.join("config.toml");
            // Both editors can have read the same original snapshot.
            assert!(std::fs::read_to_string(&path)
                .unwrap()
                .contains("font_px = 15.0"));
            std::fs::write(dir.join(format!("ready-{role}")), "ready").unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !dir.join("start").exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "parent did not release writers"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            if role == "font" {
                save_preference(&path, "font_px", toml_edit::value(17.5)).unwrap();
                assert_eq!(load(&path).unwrap().font_px, Some(17.5));
            } else {
                save_preference(&path, "window_padding_px", toml_edit::value(11)).unwrap();
                assert_eq!(load(&path).unwrap().window_padding_px, Some(11));
            }
            return;
        }
        let dir = temp_dir("process-editors");
        let path = dir.join("config.toml");
        std::fs::write(&path, "# keep\nfont_px = 15.0\nwindow_padding_px = 3\n").unwrap();
        let children: Vec<_> = ["font", "padding"]
            .into_iter()
            .map(|role| {
                prismattyc_process::spawn(std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "config::tests::separate_process_edits_merge_against_the_latest_document",
                    ])
                    .env(CHILD, &dir)
                    .env("PRISMATTYC_CONFIG_WRITER_ROLE", role)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped()))
                    .unwrap()
            })
            .collect();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !(dir.join("ready-font").exists() && dir.join("ready-padding").exists()) {
            assert!(
                std::time::Instant::now() < deadline,
                "writers did not become ready"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::write(dir.join("start"), "go").unwrap();
        for child in children {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "child: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.font_px, Some(17.5));
        assert_eq!(loaded.window_padding_px, Some(11));
        assert!(std::fs::read_to_string(&path).unwrap().contains("# keep"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Rich mode is gone, so a `rich_focus` binding left in an older config
    /// is ignored with a warning instead of failing the whole file.
    #[test]
    fn a_leftover_rich_focus_binding_is_ignored_with_a_warning() {
        let dir = temp_dir("rich-focus-binding");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[keys]\nrich_focus = \"ctrl+shift+g\"\ncopy = \"ctrl+shift+c\"\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(
            loaded.unknown_key_warnings(),
            ["unknown config key \"keys.rich_focus\"; ignored"]
        );
        let keymap = loaded.loaded_keymap();
        assert_eq!(
            keymap.chords(crate::keybind::Action::Copy),
            [crate::keybind::Chord::parse("ctrl+shift+c").unwrap()]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_mux_key_keeps_host_settings() {
        let dir = temp_dir("mux-unknown");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "theme = \"monokai\"\n[mux]\ninstance = \"work\"\nnot_a_key = true\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.theme.as_deref(), Some("monokai"));
        assert_eq!(
            loaded
                .mux
                .as_ref()
                .and_then(|section| section.instance.as_deref()),
            Some("work")
        );
        assert_eq!(
            loaded.unknown_key_warnings(),
            ["ignoring unknown [mux] key `not_a_key`"]
        );
        assert_eq!(
            host_warning_line(&loaded.unknown_key_warnings()[0]),
            "prismattyc-host: warning: ignoring unknown [mux] key `not_a_key`"
        );
        std::fs::write(&path, "theme = \"monokai\"\n[mux]\ninstance = \n").unwrap();
        assert!(load(&path).is_err(), "invalid TOML still drops the file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PT-207: `[theme_overrides]` recolours the named theme and rejects
    /// bad values the way a bad theme file does.
    #[test]
    fn theme_overrides_recolour_and_validate() {
        let dir = temp_dir("theme-overrides");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "theme = \"monokai\"\n[theme_overrides]\nattention_badge = \"#123456\"\ntab_active_bg = \"#0a0b0c\"\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        let theme = loaded.loaded_theme();
        assert_eq!(theme.id, "monokai");
        assert_eq!(theme.attention_badge, [0x12, 0x34, 0x56]);
        assert_eq!(theme.tab_active_bg, [0x0a, 0x0b, 0x0c]);
        assert!(theme.tab_active_bg_explicit);
        assert_eq!(
            theme.unseen_badge,
            crate::theme::load(Some("monokai"), &path)
                .unwrap()
                .unseen_badge,
            "untouched keys keep the named theme"
        );

        std::fs::write(&path, "[theme_overrides]\n").unwrap();
        assert_eq!(
            load(&path).unwrap().loaded_theme(),
            crate::theme::shipped_default(),
            "an empty table changes nothing"
        );

        for (raw, needle) in [
            (
                "[theme_overrides]\ndefault_fg = \"red\"\n",
                "theme_overrides.default_fg",
            ),
            (
                "[theme_overrides]\nansi = [\"#000000\"]\n",
                "must list 16 colours",
            ),
            (
                // prismattyc-default ships no selection pair, so half of one
                // is still rejected.
                "theme = \"prismattyc-default\"\n[theme_overrides]\nselection_fg = \"#000000\"\n",
                "selection_fg and selection_bg",
            ),
        ] {
            std::fs::write(&path, raw).unwrap();
            let error = load(&path).unwrap_err().to_string();
            let chain = load(&path)
                .unwrap_err()
                .chain()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(": ");
            assert!(
                chain.contains(needle),
                "{raw:?} must reject with {needle:?}: {error} / {chain}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a11y_os_tree_defaults_on_and_can_be_disabled() {
        assert!(ConfigFile::default().a11y_os_tree());
        let dir = temp_dir("a11y");
        let path = dir.join("config.toml");
        std::fs::write(&path, "[a11y]\nos_tree = false\nannounce = false\n").unwrap();
        let loaded = load(&path).unwrap();
        assert!(!loaded.a11y_os_tree());
        assert!(!loaded.a11y_announce());
        std::fs::write(&path, "[a11y]\n").unwrap();
        assert!(load(&path).unwrap().a11y_os_tree());
        assert!(load(&path).unwrap().a11y_announce());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchanged_config_snapshot_detects_custom_theme_file_edits() {
        let dir = temp_dir("theme-reload");
        let path = dir.join("config.toml");
        let themes = dir.join("themes");
        std::fs::create_dir_all(&themes).unwrap();
        std::fs::write(&path, "theme = \"custom\"\n").unwrap();
        let first = include_str!("../themes/prismattyc-default.toml");
        std::fs::write(themes.join("custom.toml"), first).unwrap();
        let before = load(&path).unwrap();

        let second = first.replace("default_bg = \"#121214\"", "default_bg = \"#232136\"");
        std::fs::write(themes.join("custom.toml"), second).unwrap();
        let after = load(&path).unwrap();

        assert_eq!(before.theme, after.theme, "config text stayed unchanged");
        assert_ne!(before, after, "resolved theme data participates in reload");
        assert_eq!(after.loaded_theme().default_bg, [0x23, 0x21, 0x36]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_theme_preserves_existing_toml_and_comments() {
        let dir = temp_dir("save-theme");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# keep this comment\nfocus_border = \"violet\"\ntheme = \"dracula\"\n",
        )
        .unwrap();

        save_theme(&path, "rose-pine-moon").unwrap();

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# keep this comment"), "{raw}");
        assert!(raw.contains("focus_border = \"violet\""), "{raw}");
        assert!(raw.contains("theme = \"rose-pine-moon\""), "{raw}");
        assert_eq!(load(&path).unwrap().loaded_theme().id, "rose-pine-moon");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_preference_removes_one_key_and_keeps_the_rest() {
        let dir = temp_dir("clear-preference");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# keep\nwindow_opacity = 0.82\nchrome_opacity = 0.5\n",
        )
        .unwrap();
        clear_preference(&path, "chrome_opacity").unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# keep"), "{raw}");
        assert!(raw.contains("window_opacity = 0.82"), "{raw}");
        assert!(!raw.contains("chrome_opacity"), "{raw}");
        let loaded = load(&path).unwrap();
        assert!(loaded.chrome_opacity.is_none());
        assert!((loaded.chrome_opacity() - 0.82).abs() < 0.001);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn space_preferences_preserve_config_and_reject_invalid_values() {
        let dir = temp_dir("space-preferences");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# keep\nfont_px = 17.0\n[keys]\ncopy = \"ctrl+shift+c\"\n",
        )
        .unwrap();
        save_preference(&path, "space_rail", toml_edit::value("right")).unwrap();
        save_preference(&path, "space_autosave", toml_edit::value(true)).unwrap();
        save_preference(&path, "space_startup", toml_edit::value("restore")).unwrap();
        save_preference(&path, "session_naming", toml_edit::value("auto")).unwrap();
        let config = load(&path).unwrap();
        assert_eq!(
            config
                .session_naming
                .map(crate::config::SessionNaming::as_str),
            Some("auto")
        );
        assert_eq!(config.space_rail(), crate::space_rail::RailSide::Right);
        assert_eq!(config.space_autosave, Some(true));
        assert!(config.space_autosave_enabled());
        let before = std::fs::read_to_string(&path).unwrap();
        assert!(before.contains("# keep"));
        assert!(before.contains("font_px = 17.0"));
        assert!(save_preference(&path, "space_startup", toml_edit::value("invalid")).is_err());
        assert!(save_preference(&path, "session_naming", toml_edit::value("invalid")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn space_autosave_defaults_on_and_the_spaces_table_wins() {
        assert!(ConfigFile::default().space_autosave_enabled());
        let dir = temp_dir("space-autosave-precedence");
        let path = dir.join("config.toml");
        let load_text = |text: &str| {
            std::fs::write(&path, text).unwrap();
            load(&path).unwrap()
        };
        assert!(
            !load_text("space_autosave = false\n").space_autosave_enabled(),
            "a legacy flat opt-out stays off when [spaces] is absent"
        );
        assert!(load_text("space_autosave = true\n").space_autosave_enabled());
        assert!(
            !load_text("space_autosave = true\n\n[spaces]\nautosave = false\n")
                .space_autosave_enabled(),
            "[spaces] autosave wins over the flat key"
        );
        assert!(
            load_text("space_autosave = false\n\n[spaces]\nautosave = true\n")
                .space_autosave_enabled()
        );
        assert!(!load_text("[spaces]\nautosave = false\n").space_autosave_enabled());
        std::fs::write(&path, "# keep\nfont_px = 17.0\nspace_autosave = false\n").unwrap();
        save_spaces_autosave(&path, true).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# keep"), "{raw}");
        assert!(raw.contains("font_px = 17.0"), "{raw}");
        assert!(raw.contains("autosave = true"), "{raw}");
        assert!(load(&path).unwrap().space_autosave_enabled());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pane_spacing_defaults() {
        let config = ConfigFile::default();
        assert_eq!(config.window_padding_px(), DEFAULT_WINDOW_PADDING_PX);
        assert_eq!(config.pane_gap_px(), DEFAULT_PANE_GAP_PX);
        assert_eq!(config.window_padding_px(), 3);
        assert_eq!(config.pane_gap_px(), 3);
        assert_eq!(config.pane_padding_px(), 5);
    }

    #[test]
    fn watcher_delivers_new_config_on_write() {
        let dir = temp_dir("watch");
        let path = dir.join("config.toml");
        let (_watcher, rx) = watch_with_wake(path.clone(), None).unwrap();
        std::fs::write(
            &path,
            "focus_border = \"coral\"\nfont_ligatures = true\nfont_features = [\"liga\", \"-calt\"]\n",
        )
        .unwrap();
        let mut latest = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Ok(config)) => {
                    let done = config.focus_border.as_deref() == Some("coral")
                        && config.font_ligatures == Some(true)
                        && config.font_features
                            == Some(vec!["liga".to_string(), "-calt".to_string()]);
                    latest = Some(config);
                    if done {
                        break;
                    }
                }
                Ok(Err(error)) => panic!("valid save reported as error: {error}"),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => panic!("watcher channel died: {error}"),
            }
        }
        assert_eq!(
            latest.and_then(|config| config.focus_border),
            Some("coral".to_string())
        );

        // Mid-save transients must not deliver defaults: rename the file away,
        // then truncate to zero bytes. Stale duplicates of the prior "coral"
        // content may still be in flight — only a defaults config is a bug.
        std::fs::rename(&path, dir.join("config.toml.bak")).unwrap();
        std::fs::write(&path, "").unwrap();
        while let Ok(delivery) = rx.recv_timeout(Duration::from_millis(400)) {
            let config = delivery.expect("transient must not be reported as an error");
            assert_eq!(
                config.focus_border.as_deref(),
                Some("coral"),
                "transient must not deliver a defaults config"
            );
        }
        // Real content flows again after the transient.
        std::fs::write(&path, "focus_border = \"amber\"\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut recovered = false;
        while std::time::Instant::now() < deadline {
            if let Ok(Ok(config)) = rx.recv_timeout(Duration::from_millis(200)) {
                if config.focus_border.as_deref() == Some("amber") {
                    recovered = true;
                    break;
                }
            }
        }
        assert!(recovered, "watcher must keep delivering after transients");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watcher_reports_invalid_content_as_error_delivery() {
        let dir = temp_dir("watch-err");
        let path = dir.join("config.toml");
        let (_watcher, rx) = watch_with_wake(path.clone(), None).unwrap();
        std::fs::write(&path, "focus_border = \"nope\"\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut reported = None;
        while std::time::Instant::now() < deadline {
            if let Ok(Err(message)) = rx.recv_timeout(Duration::from_millis(200)) {
                reported = Some(message);
                break;
            }
        }
        let message = reported.expect("invalid content must deliver an error");
        assert!(message.contains("focus_border"), "{message}");
        // A valid save afterwards flows as Ok, clearing the condition.
        std::fs::write(&path, "focus_border = \"amber\"\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut recovered = false;
        while std::time::Instant::now() < deadline {
            if let Ok(Ok(config)) = rx.recv_timeout(Duration::from_millis(200)) {
                if config.focus_border.as_deref() == Some("amber") {
                    recovered = true;
                    break;
                }
            }
        }
        assert!(recovered, "watcher must deliver Ok after an error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watcher_delivers_rewrite_within_two_seconds() {
        let dir = temp_dir("watch-2s");
        let path = dir.join("config.toml");
        std::fs::write(&path, "focus_border = \"coral\"\n").unwrap();
        let (_watcher, rx) = watch_with_wake(path.clone(), None).unwrap();
        // Longer payload so (mtime, len, ino) changes even on 1s mtime granularity.
        std::fs::write(&path, "focus_border = \"violet\"\n").unwrap();
        let start = std::time::Instant::now();
        let deadline = start + Duration::from_secs(2);
        let mut delivered = false;
        while std::time::Instant::now() < deadline {
            if let Ok(Ok(config)) = rx.recv_timeout(Duration::from_millis(100)) {
                if config.focus_border.as_deref() == Some("violet") {
                    delivered = true;
                    break;
                }
            }
        }
        assert!(
            delivered,
            "rewrite must deliver within 2s (elapsed {:?})",
            start.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
