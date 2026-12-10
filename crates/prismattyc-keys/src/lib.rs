//! Shared key bindings: actions, chords, defaults and validation.
//!
//! One table maps named [`Action`]s to [`Chord`]s. Dispatch, the chord strip,
//! `--help`, and `docs/config.md` all read this table, so a rebinding shows up
//! everywhere. `[keys]` in config.toml overrides the defaults per action
//! (an entry replaces every default chord of that action).
//!
//! Matching is physical-scancode first (layout-independent, Space controls), then
//! the logical character. Ctrl/Shift/Alt must match exactly; Super is
//! required only when the chord names it (some compositors leave Super
//! sticky). A chord must carry Ctrl, Alt, or Super — plain and Shift-only
//! keys belong to the PTY.
//!
//! Validation rejects the whole file: unknown action, unparsable
//! chord, missing Ctrl/Alt/Super, two actions on one chord, or a chord equal
//! to a fixed input. Parsing is total; a bad chord never panics.

pub mod context;
pub mod encode;

use std::collections::BTreeMap;
use std::fmt;

pub use context::{
    plugin_bindings, plugin_context, resolve_plugin, typed_character_mods, Binding, ChordEntry,
    Context, ContextMaps, ContextValue, Fact, Facts, KeyContexts, KeySend, MatchBy, PluginBinding,
    Send, When, PLUGIN_CONTEXT_PREFIX,
};

/// A named key the keymap knows. Platform layers convert their own key
/// types into this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeyName {
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Space,
    Insert,
    Paste,
    ContextMenu,
    /// The primary mouse button (`click`), for pointer bindings.
    MouseLeft,
    /// The secondary mouse button (`right_click`).
    MouseRight,
    /// The middle mouse button (`middle_click`).
    MouseMiddle,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
}

/// A physical key position, named by its W3C UI Events code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Code {
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    Backquote,
    Minus,
    NumpadSubtract,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    IntlBackslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Space,
    Insert,
    Paste,
    ContextMenu,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
}

/// The key a layout produced: text, a named key, or something the keymap
/// does not bind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Logical {
    Character(String),
    Named(KeyName),
    Other,
}

/// The physical key, when the platform reports one the keymap knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Physical {
    Code(Code),
    Unidentified,
}

/// Modifier state of a key event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_key: bool,
}

impl Mods {
    /// No modifiers.
    pub const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
        super_key: false,
    };

    pub fn control_key(self) -> bool {
        self.ctrl
    }
    pub fn shift_key(self) -> bool {
        self.shift
    }
    pub fn alt_key(self) -> bool {
        self.alt
    }
    pub fn super_key(self) -> bool {
        self.super_key
    }
}

/// A host action a user can bind. Names are the `[keys]` table keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    SplitRight,
    SplitDown,
    ClosePane,
    Detach,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    FocusBorderNext,
    FocusBorderPrev,
    /// Cycle the Graphite bar background preset (#108). Gated on
    /// `chrome_style = "graphite"`; the default chord is Ctrl+Shift+B.
    BarColorNext,
    BarColorPrev,
    /// Exchange the focused pane with the previous one in layout order.
    SwapPanePrev,
    /// Exchange the focused pane with the next one in layout order.
    SwapPaneNext,
    /// Rotate every pane one slot forward (tmux `rotate-window -D`).
    RotatePanes,
    /// Rotate every pane one slot back (tmux `rotate-window -U`).
    RotatePanesBack,
    /// Focus the pane that was focused before this one in the tab.
    FocusLastPane,
    NewTab,
    GoToDirectory,
    NewBlankTab,
    NewSessionTab,
    BlankSplitRight,
    BlankSplitDown,
    SessionSplitRight,
    SessionSplitDown,
    TerminalSwitcher,
    StartServer,
    StopServer,
    AttachSession,
    AgentMessages,
    /// Open or focus the Activity Monitor Space.
    ActivityMonitor,
    /// Focus the next pane that needs attention (issue #184).
    JumpNeedsYou,
    UpdateRestart,
    /// Check the plug-in catalog for newer versions.
    PluginsCheck,
    /// Install newer plug-in versions and apply them.
    PluginsUpdate,
    /// Recent status messages, including toasts hidden by `toasts` (#171).
    /// Unbound by default.
    RecentMessages,

    CloseTab,
    RenameTab,
    /// Set the focused pane's title; shown on its strip handle hover
    /// and, for an attach pane, sent to the mux with `pmux rename-pane`.
    RenamePane,
    PrevTab,
    NextTab,
    /// Select the tab that was active before this one.
    LastTab,
    /// Show every tab as a live preview and pick one from the keyboard.
    TabOverview,
    /// 1-based tab index, 1..=9.
    SelectTab(u8),
    MovePanePrevTab,
    MovePaneNextTab,
    /// Extract the focused pane into its own tab (tmux `break-pane`).
    BreakPane,
    /// Join the focused pane into the previous tab (tmux `join-pane`).
    JoinPane,
    MoveTabLeft,
    MoveTabRight,
    /// Even layout with `n` columns (4 = 2×2 quadrants), 2..=9.
    Layout(u8),
    /// Retile existing panes to a single leaf when the tab has one pane
    ///. No-op when `n > 1`. Does not spawn or close a pane.
    PresetSingle,
    /// Retile existing panes into an even horizontal row.
    PresetSplitH,
    /// Retile existing panes into an even vertical column.
    PresetSplitV,
    /// Retile existing panes into an even two-row grid.
    PresetGrid,
    /// Focused pane left; remaining panes stacked on the right.
    PresetMainVertical,
    /// Focused pane top; remaining panes in a row below.
    PresetMainHorizontal,
    /// Arrange the tab as one pane: growing is a retile, shrinking zooms
    /// the focused pane and never closes one (issue #107).
    ArrangeSingle,
    /// Arrange the tab as a side-by-side split, spawning empty shells to
    /// fill it; extra panes zoom instead of closing (issue #107).
    ArrangeSplit,
    /// Arrange the tab as a 2×2 grid, spawning empty shells to fill it;
    /// extra panes zoom instead of closing (issue #107).
    ArrangeGrid,
    /// Toggle the focused pane between its split slot and the whole tab
    /// (client-local view).
    ZoomPane,
    /// Lift the focused pane into a floating overlay, or dock the floating
    /// pane back into its tile.
    FloatPane,
    /// Nudge the focused floating pane by one cell: 0 wider, 1 narrower,
    /// 2 taller, 3 shorter. The rectangle stays inside the window.
    ResizeFloat(u8),
    NewWindow,
    Quit,
    /// Open the host config in the user's editor. Unbound by default.
    OpenConfig,
    /// Open the Full Settings editor directly. Unbound by default.
    FullSettings,
    CommandPalette,
    /// Next command-palette filter chip. Unbound by default;
    /// Right inside the palette always works.
    PaletteFilterNext,
    /// Previous command-palette filter chip. Unbound by default;
    /// Left inside the palette always works.
    PaletteFilterPrev,
    ThemePicker,
    /// Palette picker over saved spaces. Unbound by default.
    OpenSpace,
    /// Palette picker that deletes a saved space. Unbound by default.
    DeleteSpace,
    /// Move the focused mux-backed pane into another saved space.
    /// Unbound by default.
    MovePaneToSpace,
    /// Move keyboard focus onto the spaces rail. Unbound by default.
    SpaceRailFocus,
    /// Open the rail context menu for the focused chip or sidebar row (#181).
    SpaceRailContextMenu,
    SpaceSettings,
    UndoSpaceChange,
    /// Open the space after the current one in the rail. Unbound.
    SpaceRailNext,
    /// Open the space before the current one in the rail. Unbound.
    SpaceRailPrev,
    /// Save the live arrangement as a new space from the rail's inline name
    /// editor. Unbound by default.
    SaveSpace,
    Find,
    ClearScrollback,
    IncreaseFontSize,
    DecreaseFontSize,
    ResetFontSize,
    /// Open or re-show the walkthrough caption. Unbound by default.
    Walkthrough,
    /// Delete walkthrough.json and restart at level 0. Unbound.
    WalkthroughReset,
    Copy,
    Paste,
    SelectAll,
    ScrollLineUp,
    ScrollLineDown,
    /// Open the transparency dialog. Unbound. The palette lists it only when
    /// `chrome_style` is graphite (#112).
    Transparency,
    /// Open the Layout settings (Bars or Sidebar). Unbound. The palette lists
    /// it only when `chrome_style` is graphite (#150).
    ChromeLayout,
    /// Collapse or expand the Spaces sidebar (issue #174).
    SidebarCollapse,
}

impl Action {
    /// Every action, in documentation order.
    pub fn all() -> Vec<Action> {
        let mut all = vec![
            Action::SplitRight,
            Action::SplitDown,
            Action::ClosePane,
            Action::Detach,
            Action::FocusLeft,
            Action::FocusRight,
            Action::FocusUp,
            Action::FocusDown,
            Action::FocusBorderNext,
            Action::FocusBorderPrev,
            Action::BarColorNext,
            Action::BarColorPrev,
            Action::SwapPanePrev,
            Action::SwapPaneNext,
            Action::RotatePanes,
            Action::RotatePanesBack,
            Action::FocusLastPane,
            Action::NewTab,
            Action::GoToDirectory,
            Action::NewBlankTab,
            Action::NewSessionTab,
            Action::BlankSplitRight,
            Action::BlankSplitDown,
            Action::SessionSplitRight,
            Action::SessionSplitDown,
            Action::TerminalSwitcher,
            Action::StartServer,
            Action::StopServer,
            Action::AttachSession,
            Action::AgentMessages,
            Action::ActivityMonitor,
            Action::JumpNeedsYou,
            Action::RecentMessages,
            Action::CloseTab,
            Action::RenameTab,
            Action::RenamePane,
            Action::PrevTab,
            Action::NextTab,
            Action::LastTab,
            Action::TabOverview,
        ];
        all.extend((1..=9).map(Action::SelectTab));
        all.extend([
            Action::MovePanePrevTab,
            Action::MovePaneNextTab,
            Action::BreakPane,
            Action::JoinPane,
            Action::MoveTabLeft,
            Action::MoveTabRight,
        ]);
        all.extend([Action::ChromeLayout]);
        all.extend((2..=9).map(Action::Layout));
        all.extend([
            Action::PresetSingle,
            Action::PresetSplitH,
            Action::PresetSplitV,
            Action::PresetGrid,
            Action::PresetMainVertical,
            Action::PresetMainHorizontal,
            Action::ArrangeSingle,
            Action::ArrangeSplit,
            Action::ArrangeGrid,
            Action::ZoomPane,
            Action::FloatPane,
        ]);
        all.extend((0..4).map(Action::ResizeFloat));
        all.extend([
            Action::NewWindow,
            Action::Quit,
            Action::FullSettings,
            Action::ThemePicker,
            Action::Transparency,
            Action::OpenConfig,
            Action::PluginsCheck,
            Action::PluginsUpdate,
            Action::UpdateRestart,
            Action::CommandPalette,
            Action::PaletteFilterNext,
            Action::PaletteFilterPrev,
            Action::OpenSpace,
            Action::DeleteSpace,
            Action::MovePaneToSpace,
            Action::SpaceRailFocus,
            Action::SpaceRailContextMenu,
            Action::SpaceSettings,
            Action::UndoSpaceChange,
            Action::SpaceRailNext,
            Action::SpaceRailPrev,
            Action::SaveSpace,
            Action::Find,
            Action::ClearScrollback,
            Action::IncreaseFontSize,
            Action::DecreaseFontSize,
            Action::ResetFontSize,
            Action::Walkthrough,
            Action::WalkthroughReset,
            Action::Copy,
            Action::Paste,
            Action::SelectAll,
            Action::ScrollLineUp,
            Action::ScrollLineDown,
            Action::SidebarCollapse,
        ]);
        all
    }

    /// The `[keys]` name.
    pub fn name(self) -> String {
        match self {
            Action::SplitRight => "split_right".into(),
            Action::SplitDown => "split_down".into(),
            Action::ClosePane => "close_pane".into(),
            Action::Detach => "detach".into(),
            Action::FocusLeft => "focus_left".into(),
            Action::FocusRight => "focus_right".into(),
            Action::FocusUp => "focus_up".into(),
            Action::FocusDown => "focus_down".into(),
            Action::FocusBorderNext => "focus_border_next".into(),
            Action::FocusBorderPrev => "focus_border_prev".into(),
            Action::BarColorNext => "bar_color_next".into(),
            Action::BarColorPrev => "bar_color_prev".into(),
            Action::SwapPanePrev => "swap_pane_prev".into(),
            Action::SwapPaneNext => "swap_pane_next".into(),
            Action::RotatePanes => "rotate_panes".into(),
            Action::RotatePanesBack => "rotate_panes_back".into(),
            Action::FocusLastPane => "focus_last_pane".into(),
            Action::LastTab => "last_tab".into(),
            Action::NewTab => "new_tab".into(),
            Action::GoToDirectory => "go_to_directory".into(),
            Action::NewBlankTab => "new_blank_tab".into(),
            Action::NewSessionTab => "new_session_tab".into(),
            Action::BlankSplitRight => "blank_split_right".into(),
            Action::BlankSplitDown => "blank_split_down".into(),
            Action::SessionSplitRight => "session_split_right".into(),
            Action::SessionSplitDown => "session_split_down".into(),
            Action::TerminalSwitcher => "terminal_switcher".into(),
            Action::StartServer => "start_server".into(),
            Action::StopServer => "stop_server".into(),
            Action::AttachSession => "attach_session".into(),
            Action::AgentMessages => "agent_messages".into(),
            Action::ActivityMonitor => "activity_monitor".into(),
            Action::JumpNeedsYou => "jump_needs_you".into(),
            Action::UpdateRestart => "update_restart".into(),
            Action::PluginsCheck => "plugins_check".into(),
            Action::PluginsUpdate => "plugins_update".into(),
            Action::RecentMessages => "recent_messages".into(),

            Action::CloseTab => "close_tab".into(),
            Action::RenameTab => "rename_tab".into(),
            Action::RenamePane => "rename_pane".into(),
            Action::PrevTab => "prev_tab".into(),
            Action::NextTab => "next_tab".into(),
            Action::TabOverview => "tab_overview".into(),
            Action::SelectTab(n) => format!("select_tab_{n}"),
            Action::MovePanePrevTab => "move_pane_prev_tab".into(),
            Action::MovePaneNextTab => "move_pane_next_tab".into(),
            Action::BreakPane => "break_pane".into(),
            Action::JoinPane => "join_pane".into(),
            Action::MoveTabLeft => "move_tab_left".into(),
            Action::MoveTabRight => "move_tab_right".into(),
            Action::Layout(n) => format!("layout_{n}"),
            Action::PresetSingle => "preset_single".into(),
            Action::PresetSplitH => "preset_split_h".into(),
            Action::PresetSplitV => "preset_split_v".into(),
            Action::PresetGrid => "preset_grid".into(),
            Action::PresetMainVertical => "preset_main_vertical".into(),
            Action::PresetMainHorizontal => "preset_main_horizontal".into(),
            Action::ArrangeSingle => "arrange_single".into(),
            Action::ArrangeSplit => "arrange_split".into(),
            Action::ArrangeGrid => "arrange_grid".into(),
            Action::ZoomPane => "zoom_pane".into(),
            Action::FloatPane => "float_pane".into(),
            Action::ResizeFloat(0) => "resize_float_wider".into(),
            Action::ResizeFloat(1) => "resize_float_narrower".into(),
            Action::ResizeFloat(2) => "resize_float_taller".into(),
            Action::ResizeFloat(_) => "resize_float_shorter".into(),
            Action::NewWindow => "new_window".into(),
            Action::Quit => "quit".into(),
            Action::OpenConfig => "open_config".into(),
            Action::FullSettings => "full_settings".into(),
            Action::CommandPalette => "command_palette".into(),
            Action::PaletteFilterNext => "palette_filter_next".into(),
            Action::PaletteFilterPrev => "palette_filter_prev".into(),
            Action::ThemePicker => "theme_picker".into(),
            Action::OpenSpace => "open_space".into(),
            Action::DeleteSpace => "delete_space".into(),
            Action::MovePaneToSpace => "move_pane_to_space".into(),
            Action::SpaceRailFocus => "space_rail_focus".into(),
            Action::SpaceRailContextMenu => "space_rail_context_menu".into(),
            Action::SpaceSettings => "space_settings".into(),
            Action::UndoSpaceChange => "undo_space_change".into(),
            Action::SpaceRailNext => "space_rail_next".into(),
            Action::SpaceRailPrev => "space_rail_prev".into(),
            Action::SaveSpace => "save_space".into(),
            Action::Find => "find".into(),
            Action::ClearScrollback => "clear_scrollback".into(),
            Action::IncreaseFontSize => "increase_font_size".into(),
            Action::DecreaseFontSize => "decrease_font_size".into(),
            Action::ResetFontSize => "reset_font_size".into(),
            Action::Walkthrough => "walkthrough".into(),
            Action::WalkthroughReset => "walkthrough_reset".into(),
            Action::Copy => "copy".into(),
            Action::Paste => "paste".into(),
            Action::SelectAll => "select_all".into(),
            Action::ScrollLineUp => "scroll_line_up".into(),
            Action::ScrollLineDown => "scroll_line_down".into(),
            Action::Transparency => "transparency".into(),
            Action::ChromeLayout => "chrome_layout".into(),
            Action::SidebarCollapse => "sidebar_collapse".into(),
        }
    }

    /// Human-readable Sentence-case label for the command palette and settings.
    pub fn title(self) -> String {
        match self {
            Action::SplitRight => "Split right".into(),
            Action::SplitDown => "Split down".into(),
            Action::ClosePane => "Close pane".into(),
            Action::Detach => "Detach".into(),
            Action::FocusLeft => "Focus left".into(),
            Action::FocusRight => "Focus right".into(),
            Action::FocusUp => "Focus up".into(),
            Action::FocusDown => "Focus down".into(),
            Action::FocusBorderNext => "Focus border next".into(),
            Action::FocusBorderPrev => "Focus border previous".into(),
            Action::BarColorNext => "Bar color next".into(),
            Action::BarColorPrev => "Bar color previous".into(),
            Action::SwapPanePrev => "Swap pane previous".into(),
            Action::SwapPaneNext => "Swap pane next".into(),
            Action::RotatePanes => "Rotate panes".into(),
            Action::RotatePanesBack => "Rotate panes back".into(),
            Action::FocusLastPane => "Focus last pane".into(),
            Action::LastTab => "Last tab".into(),
            Action::NewTab => "New tab".into(),
            Action::GoToDirectory => "Go to directory".into(),
            Action::NewBlankTab => "New blank tab".into(),
            Action::NewSessionTab => "New session tab".into(),
            Action::BlankSplitRight => "Blank split right".into(),
            Action::BlankSplitDown => "Blank split down".into(),
            Action::SessionSplitRight => "Session split right".into(),
            Action::SessionSplitDown => "Session split down".into(),
            Action::TerminalSwitcher => "Terminal switcher".into(),
            Action::StartServer => "Start server".into(),
            Action::StopServer => "Stop server".into(),
            Action::AttachSession => "Attach session".into(),
            Action::AgentMessages => "Agent messages".into(),
            Action::ActivityMonitor => "Activity Monitor".into(),
            Action::JumpNeedsYou => "Jump to needs you".into(),
            Action::UpdateRestart => "Update and restart".into(),
            Action::PluginsCheck => "Check plug-ins".into(),
            Action::PluginsUpdate => "Update plug-ins".into(),
            Action::RecentMessages => "Recent messages".into(),
            Action::CloseTab => "Close tab".into(),
            Action::RenameTab => "Rename tab".into(),
            Action::RenamePane => "Rename pane".into(),
            Action::PrevTab => "Previous tab".into(),
            Action::NextTab => "Next tab".into(),
            Action::TabOverview => "Tab overview".into(),
            Action::SelectTab(n) => format!("Select tab {n}"),
            Action::MovePanePrevTab => "Move pane to previous tab".into(),
            Action::MovePaneNextTab => "Move pane to next tab".into(),
            Action::BreakPane => "Break pane".into(),
            Action::JoinPane => "Join pane".into(),
            Action::MoveTabLeft => "Move tab left".into(),
            Action::MoveTabRight => "Move tab right".into(),
            Action::Layout(n) => format!("Layout {n}"),
            Action::PresetSingle => "Preset single".into(),
            Action::PresetSplitH => "Preset split horizontal".into(),
            Action::PresetSplitV => "Preset split vertical".into(),
            Action::PresetGrid => "Preset grid".into(),
            Action::PresetMainVertical => "Preset main vertical".into(),
            Action::PresetMainHorizontal => "Preset main horizontal".into(),
            Action::ArrangeSingle => "Arrange single".into(),
            Action::ArrangeSplit => "Arrange split".into(),
            Action::ArrangeGrid => "Arrange grid".into(),
            Action::ZoomPane => "Zoom pane".into(),
            Action::FloatPane => "Float pane".into(),
            Action::ResizeFloat(0) => "Resize float wider".into(),
            Action::ResizeFloat(1) => "Resize float narrower".into(),
            Action::ResizeFloat(2) => "Resize float taller".into(),
            Action::ResizeFloat(_) => "Resize float shorter".into(),
            Action::NewWindow => "New window".into(),
            Action::Quit => "Quit".into(),
            Action::OpenConfig => "Open config".into(),
            Action::FullSettings => "Full settings".into(),
            Action::CommandPalette => "Command palette".into(),
            Action::PaletteFilterNext => "Palette filter next".into(),
            Action::PaletteFilterPrev => "Palette filter previous".into(),
            Action::ThemePicker => "Theme picker".into(),
            Action::OpenSpace => "Open space".into(),
            Action::DeleteSpace => "Delete space".into(),
            Action::MovePaneToSpace => "Move pane to space".into(),
            Action::SpaceRailFocus => "Space rail focus".into(),
            Action::SpaceRailContextMenu => "Space rail context menu".into(),
            Action::SpaceSettings => "Space settings".into(),
            Action::UndoSpaceChange => "Undo space change".into(),
            Action::SpaceRailNext => "Space rail next".into(),
            Action::SpaceRailPrev => "Space rail previous".into(),
            Action::SaveSpace => "Save space".into(),
            Action::Find => "Find".into(),
            Action::ClearScrollback => "Clear scrollback".into(),
            Action::IncreaseFontSize => "Increase font size".into(),
            Action::DecreaseFontSize => "Decrease font size".into(),
            Action::ResetFontSize => "Reset font size".into(),
            Action::Walkthrough => "Walkthrough".into(),
            Action::WalkthroughReset => "Walkthrough reset".into(),
            Action::Copy => "Copy".into(),
            Action::Paste => "Paste".into(),
            Action::SelectAll => "Select all".into(),
            Action::ScrollLineUp => "Scroll line up".into(),
            Action::ScrollLineDown => "Scroll line down".into(),
            Action::Transparency => "Transparency".into(),
            Action::ChromeLayout => "Chrome layout".into(),
            Action::SidebarCollapse => "Sidebar collapse".into(),
        }
    }

    /// Parse a `[keys]` name.
    pub fn from_name(name: &str) -> Option<Action> {
        Action::all().into_iter().find(|a| a.name() == name)
    }

    /// Short description for `--help` and docs.
    pub fn describe(self) -> String {
        match self {
            Action::SplitRight => "split the focused pane to the right".into(),
            Action::SplitDown => "split the focused pane downward".into(),
            Action::ClosePane => "close the focused pane".into(),
            Action::Detach => "detach this session view (last tab exits)".into(),
            Action::FocusLeft => "focus the pane to the left".into(),
            Action::FocusRight => "focus the pane to the right".into(),
            Action::FocusUp => "focus the pane above".into(),
            Action::FocusDown => "focus the pane below".into(),
            Action::FocusBorderNext => "cycle the focus border color forward".into(),
            Action::FocusBorderPrev => "cycle the focus border color back".into(),
            Action::BarColorNext => "cycle the Graphite bar color forward".into(),
            Action::BarColorPrev => "cycle the Graphite bar color back".into(),
            Action::SwapPanePrev => "swap the focused pane with the previous pane".into(),
            Action::SwapPaneNext => "swap the focused pane with the next pane".into(),
            Action::RotatePanes => "rotate every pane one slot forward".into(),
            Action::RotatePanesBack => "rotate every pane one slot back".into(),
            Action::FocusLastPane => "focus the previously focused pane in this tab".into(),
            Action::LastTab => "select the previously active tab".into(),
            Action::NewTab => "new tab".into(),
            Action::GoToDirectory => "go to directory: open a terminal in a folder you pick".into(),
            Action::NewBlankTab => "new blank terminal tab".into(),
            Action::NewSessionTab => "new automatically named session tab".into(),
            Action::BlankSplitRight => "split right with a blank terminal".into(),
            Action::BlankSplitDown => "split down with a blank terminal".into(),
            Action::SessionSplitRight => "split right with an automatically named session".into(),
            Action::SessionSplitDown => "split down with an automatically named session".into(),
            Action::TerminalSwitcher => "find a terminal across Spaces".into(),
            Action::StartServer => "start the pmux server and restore saved sessions".into(),
            Action::StopServer => "save every session, then stop the pmux server".into(),
            Action::AttachSession => {
                "Attach running session: bring a live session into this Space".into()
            }
            Action::AgentMessages => "view pending mail and pane input queue receipts".into(),
            Action::ActivityMonitor => "open the Activity Monitor Space".into(),
            Action::JumpNeedsYou => "focus the next pane that needs your attention".into(),
            Action::UpdateRestart => "update, restart components, and inspect versions".into(),
            Action::PluginsCheck => "check for plug-in updates".into(),
            Action::PluginsUpdate => "update plug-ins; ones you turned off stay off".into(),
            Action::RecentMessages => "show recent status messages, including hidden toasts".into(),

            Action::CloseTab => "close the active tab".into(),
            Action::RenameTab => "rename the active tab".into(),
            Action::RenamePane => {
                "name the focused session and mailbox (local shells: pane title)".into()
            }
            Action::PrevTab => "previous tab".into(),
            Action::NextTab => "next tab".into(),
            Action::TabOverview => "show every tab with a live preview".into(),
            Action::SelectTab(n) => format!("select tab {n}"),
            Action::MovePanePrevTab => "move the focused pane to the previous tab".into(),
            Action::MovePaneNextTab => "move the focused pane to the next tab".into(),
            Action::BreakPane => "extract the focused pane into its own tab".into(),
            Action::JoinPane => "join the focused pane into the previous tab".into(),
            Action::MoveTabLeft => "move the active tab one slot left".into(),
            Action::MoveTabRight => "move the active tab one slot right".into(),
            Action::Layout(4) => "even 2×2 quadrant layout".into(),
            Action::Layout(n) => format!("even {n}-column layout"),
            Action::PresetSingle => {
                "retile to one pane when the tab has one pane; no-op otherwise".into()
            }
            Action::PresetSplitH => "retile existing panes into even columns".into(),
            Action::PresetSplitV => "retile existing panes into even rows".into(),
            Action::PresetGrid => "retile existing panes into an even two-row grid".into(),
            Action::PresetMainVertical => {
                "retile: focused pane on the left, others stacked on the right".into()
            }
            Action::PresetMainHorizontal => {
                "retile: focused pane on top, others in a row below".into()
            }
            Action::ArrangeSingle => {
                "arrange the tab as one pane; extra panes zoom instead of closing".into()
            }
            Action::ArrangeSplit => {
                "arrange the tab as a side-by-side split; extra panes zoom instead of closing"
                    .into()
            }
            Action::ArrangeGrid => {
                "arrange the tab as a 2×2 grid; extra panes zoom instead of closing".into()
            }
            Action::ZoomPane => {
                "zoom the focused pane to the whole tab; again restores the split".into()
            }
            Action::FloatPane => "float the focused pane over its tile; again docks it back".into(),
            Action::ResizeFloat(0) => "widen the focused floating pane by one cell".into(),
            Action::ResizeFloat(1) => "narrow the focused floating pane by one cell".into(),
            Action::ResizeFloat(2) => "make the focused floating pane one cell taller".into(),
            Action::ResizeFloat(_) => "make the focused floating pane one cell shorter".into(),
            Action::NewWindow => "open a new OS window".into(),
            Action::Quit => "quit Prismattyc".into(),
            Action::OpenConfig => "edit the config file".into(),
            Action::FullSettings => "open Full Settings".into(),
            Action::CommandPalette => "open the command palette".into(),
            Action::PaletteFilterNext => "next command-palette filter chip".into(),
            Action::PaletteFilterPrev => "previous command-palette filter chip".into(),
            Action::ThemePicker => "open theme settings".into(),
            Action::OpenSpace => "open a saved space".into(),
            Action::DeleteSpace => "delete a saved space".into(),
            Action::MovePaneToSpace => "move the focused pane to another saved space".into(),
            Action::SpaceRailFocus => "focus and reorder saved spaces".into(),
            Action::SpaceRailContextMenu => {
                "open the sidebar or vertical-rail context menu for the focused row".into()
            }
            Action::SpaceSettings => "choose rail position, autosave, and startup behavior".into(),
            Action::UndoSpaceChange => "undo the last session removal or move".into(),
            Action::SpaceRailNext => "open the next saved space".into(),
            Action::SpaceRailPrev => "open the previous saved space".into(),
            Action::SaveSpace => "save the current space arrangement".into(),
            Action::Find => "find in scrollback".into(),
            Action::ClearScrollback => "clear the screen and scrollback".into(),
            Action::IncreaseFontSize => "increase the font size".into(),
            Action::DecreaseFontSize => "decrease the font size".into(),
            Action::ResetFontSize => "reset the font size".into(),
            Action::Walkthrough => "open the walkthrough caption".into(),
            Action::WalkthroughReset => "delete walkthrough progress and restart at level 0".into(),
            Action::Copy => "copy the selection".into(),
            Action::Paste => "paste the clipboard".into(),
            Action::SelectAll => "select the visible viewport".into(),
            Action::ScrollLineUp => "scroll history up one line".into(),
            Action::ScrollLineDown => "scroll history down one line".into(),
            Action::Transparency => "open transparency settings (graphite chrome only)".into(),
            Action::ChromeLayout => {
                "layout: bars | sidebar — switch between Bars and Sidebar (graphite chrome)".into()
            }
            Action::SidebarCollapse => "collapse or expand the spaces sidebar".into(),
        }
    }
}

/// Command-palette filter chip / section for an action. The chips,
/// the palette sections and `--help` read this one table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionGroup {
    Panes,
    Tabs,
    Layout,
    Spaces,
    ViewEdit,
    Settings,
}

impl ActionGroup {
    /// Chip order in the palette.
    pub const ALL: [ActionGroup; 6] = [
        ActionGroup::Panes,
        ActionGroup::Tabs,
        ActionGroup::Layout,
        ActionGroup::Spaces,
        ActionGroup::ViewEdit,
        ActionGroup::Settings,
    ];

    /// Chip label.
    pub fn label(self) -> &'static str {
        match self {
            ActionGroup::Panes => "Panes",
            ActionGroup::Tabs => "Tabs",
            ActionGroup::Layout => "Layout",
            ActionGroup::Spaces => "Spaces",
            ActionGroup::ViewEdit => "View & Edit",
            ActionGroup::Settings => "Settings",
        }
    }
}

impl Action {
    /// Palette group. Exhaustive: a new action must pick one.
    pub fn group(self) -> ActionGroup {
        match self {
            Action::SplitRight
            | Action::SplitDown
            | Action::ClosePane
            | Action::Detach
            | Action::FocusLeft
            | Action::FocusRight
            | Action::FocusUp
            | Action::FocusDown
            | Action::FocusBorderNext
            | Action::FocusBorderPrev
            | Action::BarColorNext
            | Action::BarColorPrev
            | Action::SwapPanePrev
            | Action::SwapPaneNext
            | Action::RotatePanes
            | Action::RotatePanesBack
            | Action::FocusLastPane
            | Action::ZoomPane
            | Action::FloatPane
            | Action::ResizeFloat(_)
            | Action::MovePanePrevTab
            | Action::MovePaneNextTab
            | Action::BreakPane
            | Action::JoinPane
            | Action::RenamePane => ActionGroup::Panes,
            Action::NewBlankTab
            | Action::NewSessionTab
            | Action::BlankSplitRight
            | Action::BlankSplitDown
            | Action::SessionSplitRight
            | Action::SessionSplitDown
            | Action::NewTab
            | Action::GoToDirectory
            | Action::CloseTab
            | Action::RenameTab
            | Action::PrevTab
            | Action::NextTab
            | Action::LastTab
            | Action::TabOverview
            | Action::SelectTab(_)
            | Action::MoveTabLeft
            | Action::MoveTabRight => ActionGroup::Tabs,
            Action::ChromeLayout
            | Action::Layout(_)
            | Action::PresetSingle
            | Action::PresetSplitH
            | Action::PresetSplitV
            | Action::PresetGrid
            | Action::PresetMainVertical
            | Action::PresetMainHorizontal
            | Action::ArrangeSingle
            | Action::ArrangeSplit
            | Action::ArrangeGrid => ActionGroup::Layout,
            Action::AgentMessages
            | Action::ActivityMonitor
            | Action::JumpNeedsYou
            | Action::TerminalSwitcher
            | Action::StartServer
            | Action::StopServer
            | Action::AttachSession
            | Action::OpenSpace
            | Action::DeleteSpace
            | Action::MovePaneToSpace
            | Action::SpaceRailFocus
            | Action::SpaceRailContextMenu
            | Action::SpaceSettings
            | Action::UndoSpaceChange
            | Action::SpaceRailNext
            | Action::SpaceRailPrev
            | Action::SaveSpace => ActionGroup::Spaces,
            Action::RecentMessages
            | Action::NewWindow
            | Action::Quit
            | Action::CommandPalette
            | Action::PaletteFilterNext
            | Action::PaletteFilterPrev
            | Action::Find
            | Action::ClearScrollback
            | Action::IncreaseFontSize
            | Action::DecreaseFontSize
            | Action::ResetFontSize
            | Action::Walkthrough
            | Action::WalkthroughReset
            | Action::Copy
            | Action::Paste
            | Action::SelectAll
            | Action::ScrollLineUp
            | Action::ScrollLineDown
            | Action::SidebarCollapse => ActionGroup::ViewEdit,
            Action::FullSettings
            | Action::ThemePicker
            | Action::Transparency
            | Action::OpenConfig
            | Action::PluginsCheck
            | Action::PluginsUpdate
            | Action::UpdateRestart => ActionGroup::Settings,
        }
    }

    /// Extra sentence for the palette detail box, after [`Action::describe`].
    pub fn note(self) -> Option<&'static str> {
        match self {
            Action::SplitRight | Action::SplitDown => Some("New pane inherits the cwd."),
            Action::GoToDirectory => Some(
                "Starts in the focused pane's folder. Enter opens a new tab there, Alt+Enter splits.",
            ),
            Action::ClosePane => Some("The last pane in a tab closes the tab."),
            Action::Detach => Some("The mux session keeps running; reattach later."),
            Action::ZoomPane => Some("Any split, move, or close leaves zoom."),
            Action::FloatPane => {
                Some("Docks the floating pane whichever pane has focus. A single pane stays tiled.")
            }
            Action::ResizeFloat(_) => Some(
                "The focused floating pane stays inside the window and at least the minimum grid. Drag an edge to resize with the pointer.",
            ),
            Action::SwapPanePrev | Action::SwapPaneNext => {
                Some("Panes trade places; splits and ratios stay; focus follows the pane.")
            }
            Action::RotatePanes | Action::RotatePanesBack => {
                Some("tmux rotate-window: every pane shifts one slot; the tree stays.")
            }
            Action::SelectTab(_) => Some("Enter, then press the tab digit."),
            Action::Layout(_) => Some("Enter, then press the column count. Spawns panes up to N."),
            Action::AgentMessages => Some("Read agent messages and inspect pending deliveries."),
            Action::ActivityMonitor => Some("See what each agent seat is doing; press q in the monitor to quit."),
            Action::JumpNeedsYou => Some("Clears attention on the pane you focus."),
            Action::UpdateRestart => Some("Check installed versions, update, or restart components."),
            Action::PluginsCheck => Some("Lists plug-ins with a newer version; nothing is installed."),
            Action::PluginsUpdate => Some("Installs newer versions and keeps the permissions already granted; a plug-in you turned off stays off."),
            Action::RecentMessages => Some("Settings choose which toasts show: all, errors, or off."),
            Action::PresetSingle
            | Action::PresetSplitH
            | Action::PresetSplitV
            | Action::PresetGrid
            | Action::PresetMainVertical
            | Action::PresetMainHorizontal => {
                Some("Retiles existing panes only; nothing spawns or closes.")
            }
            Action::ArrangeSingle | Action::ArrangeSplit | Action::ArrangeGrid => {
                Some("Growing spawns empty shells with focus unchanged; shrinking zooms the focused pane and never closes one.")
            }
            Action::OpenSpace => {
                Some("Picks from pmux space ls; opens tabs and panes in this window.")
            }
            Action::DeleteSpace => Some("Asks once before the file is removed."),
            Action::MovePaneToSpace => {
                Some("Move the focused pane to another saved Space. Blank terminals keep their local shell.")
            }
            Action::SpaceRailFocus => {
                Some("Arrows move; when space_reorder is enabled, Shift+arrows reorder. Enter opens, F2 renames, Delete asks, Esc returns to the pane.")
            }
            Action::SpaceRailContextMenu => {
                Some("Same menu as right-click on a space, session, or pane row in the sidebar or vertical rail. Menu or Shift+F10 while the rail is focused.")
            }
            Action::SpaceRailNext | Action::SpaceRailPrev => {
                Some("Wraps around the rail; the chip becomes current.")
            }
            Action::SaveSpace => Some("Save the current Space. Use + to create a fresh Space."),
            Action::Find => Some("n / N step through matches; Esc leaves the prompt."),
            Action::Walkthrough => Some("Starts level 0. The pane stays usable."),
            Action::WalkthroughReset => {
                Some("Deletes walkthrough.json. The caption restarts at the first step.")
            }
            Action::FullSettings => Some(
                "Configure appearance, layout, keys, multiplexer, plug-ins, and advanced options.",
            ),
            Action::Transparency => Some(
                "Writes the existing opacity keys. Listed in the palette only when chrome_style is graphite.",
            ),
            Action::ChromeLayout => Some(
                "Writes the layout key and applies it at once. Listed in the palette only when chrome_style is graphite.",
            ),
            Action::SidebarCollapse => Some(
                "Saves the collapsed state with the sidebar width. Applies when layout is sidebar.",
            ),
            _ => None,
        }
    }
}

/// The key half of a chord, normalized: letters lowercase, shifted glyphs
/// folded to the unshifted key on the same cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeySpec {
    Char(char),
    Named(KeyName),
}

/// A modifier set plus one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_key: bool,
    pub key: KeySpec,
}

/// Unshifted key for a shifted US glyph (`|` → `\`).
fn unshift(c: char) -> char {
    match c {
        '~' => '`',
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '=',
        '{' => '[',
        '}' => ']',
        '|' => '\\',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        other => other.to_ascii_lowercase(),
    }
}

/// Physical scancodes that produce this character on a US layout, plus the
/// aliases Space controls matching already accepted.
fn codes_for_char(c: char) -> &'static [Code] {
    match c {
        'a' => &[Code::KeyA],
        'b' => &[Code::KeyB],
        'c' => &[Code::KeyC],
        'd' => &[Code::KeyD],
        'e' => &[Code::KeyE],
        'f' => &[Code::KeyF],
        'g' => &[Code::KeyG],
        'h' => &[Code::KeyH],
        'i' => &[Code::KeyI],
        'j' => &[Code::KeyJ],
        'k' => &[Code::KeyK],
        'l' => &[Code::KeyL],
        'm' => &[Code::KeyM],
        'n' => &[Code::KeyN],
        'o' => &[Code::KeyO],
        'p' => &[Code::KeyP],
        'q' => &[Code::KeyQ],
        'r' => &[Code::KeyR],
        's' => &[Code::KeyS],
        't' => &[Code::KeyT],
        'u' => &[Code::KeyU],
        'v' => &[Code::KeyV],
        'w' => &[Code::KeyW],
        'x' => &[Code::KeyX],
        'y' => &[Code::KeyY],
        'z' => &[Code::KeyZ],
        '0' => &[Code::Digit0],
        '1' => &[Code::Digit1],
        '2' => &[Code::Digit2],
        '3' => &[Code::Digit3],
        '4' => &[Code::Digit4],
        '5' => &[Code::Digit5],
        '6' => &[Code::Digit6],
        '7' => &[Code::Digit7],
        '8' => &[Code::Digit8],
        '9' => &[Code::Digit9],
        '`' => &[Code::Backquote],
        '-' => &[Code::Minus, Code::NumpadSubtract],
        '=' => &[Code::Equal],
        '[' => &[Code::BracketLeft],
        ']' => &[Code::BracketRight],
        '\\' => &[Code::Backslash, Code::IntlBackslash],
        ';' => &[Code::Semicolon],
        '\'' => &[Code::Quote],
        ',' => &[Code::Comma],
        '.' => &[Code::Period],
        '/' => &[Code::Slash],
        _ => &[],
    }
}

/// Named keys the grammar accepts: config spellings, winit logical key,
/// physical scancode, and the strip label.
const NAMED: &[(&[&str], KeyName, Option<Code>, &str)] = &[
    (
        &["enter", "return"],
        KeyName::Enter,
        Some(Code::Enter),
        "Enter",
    ),
    (&["tab"], KeyName::Tab, Some(Code::Tab), "Tab"),
    (
        &["backspace"],
        KeyName::Backspace,
        Some(Code::Backspace),
        "Backspace",
    ),
    (
        &["delete", "del"],
        KeyName::Delete,
        Some(Code::Delete),
        "Del",
    ),
    (
        &["escape", "esc"],
        KeyName::Escape,
        Some(Code::Escape),
        "Esc",
    ),
    (&["space"], KeyName::Space, Some(Code::Space), "Space"),
    (
        &["insert", "ins"],
        KeyName::Insert,
        Some(Code::Insert),
        "Ins",
    ),
    (&["up"], KeyName::ArrowUp, Some(Code::ArrowUp), "Up"),
    (&["down"], KeyName::ArrowDown, Some(Code::ArrowDown), "Down"),
    (&["left"], KeyName::ArrowLeft, Some(Code::ArrowLeft), "Left"),
    (
        &["right"],
        KeyName::ArrowRight,
        Some(Code::ArrowRight),
        "Right",
    ),
    (&["paste"], KeyName::Paste, Some(Code::Paste), "Paste"),
    (
        &["contextmenu", "menu"],
        KeyName::ContextMenu,
        Some(Code::ContextMenu),
        "Menu",
    ),
    (&["click"], KeyName::MouseLeft, None, "Click"),
    (&["right_click"], KeyName::MouseRight, None, "Right-click"),
    (
        &["middle_click"],
        KeyName::MouseMiddle,
        None,
        "Middle-click",
    ),
    (&["home"], KeyName::Home, Some(Code::Home), "Home"),
    (&["end"], KeyName::End, Some(Code::End), "End"),
    (
        &["pageup", "pgup"],
        KeyName::PageUp,
        Some(Code::PageUp),
        "PgUp",
    ),
    (
        &["pagedown", "pgdn"],
        KeyName::PageDown,
        Some(Code::PageDown),
        "PgDn",
    ),
    (&["f1"], KeyName::F1, Some(Code::F1), "F1"),
    (&["f2"], KeyName::F2, Some(Code::F2), "F2"),
    (&["f3"], KeyName::F3, Some(Code::F3), "F3"),
    (&["f4"], KeyName::F4, Some(Code::F4), "F4"),
    (&["f5"], KeyName::F5, Some(Code::F5), "F5"),
    (&["f6"], KeyName::F6, Some(Code::F6), "F6"),
    (&["f7"], KeyName::F7, Some(Code::F7), "F7"),
    (&["f8"], KeyName::F8, Some(Code::F8), "F8"),
    (&["f9"], KeyName::F9, Some(Code::F9), "F9"),
    (&["f10"], KeyName::F10, Some(Code::F10), "F10"),
    (&["f11"], KeyName::F11, Some(Code::F11), "F11"),
    (&["f12"], KeyName::F12, Some(Code::F12), "F12"),
    (&["f13"], KeyName::F13, Some(Code::F13), "F13"),
    (&["f14"], KeyName::F14, Some(Code::F14), "F14"),
    (&["f15"], KeyName::F15, Some(Code::F15), "F15"),
    (&["f16"], KeyName::F16, Some(Code::F16), "F16"),
    (&["f17"], KeyName::F17, Some(Code::F17), "F17"),
    (&["f18"], KeyName::F18, Some(Code::F18), "F18"),
    (&["f19"], KeyName::F19, Some(Code::F19), "F19"),
    (&["f20"], KeyName::F20, Some(Code::F20), "F20"),
    (&["f21"], KeyName::F21, Some(Code::F21), "F21"),
    (&["f22"], KeyName::F22, Some(Code::F22), "F22"),
    (&["f23"], KeyName::F23, Some(Code::F23), "F23"),
    (&["f24"], KeyName::F24, Some(Code::F24), "F24"),
];

/// Spelled-out punctuation accepted in place of the glyph.
const SPELLED: &[(&str, char)] = &[
    ("backslash", '\\'),
    ("minus", '-'),
    ("dash", '-'),
    ("equal", '='),
    ("equals", '='),
    ("bracketleft", '['),
    ("bracketright", ']'),
    ("semicolon", ';'),
    ("quote", '\''),
    ("apostrophe", '\''),
    ("comma", ','),
    ("period", '.'),
    ("dot", '.'),
    ("slash", '/'),
    ("backquote", '`'),
    ("grave", '`'),
    ("plus", '+'),
];

/// The chord for a key pressed during capture in Settings, or a short reason
/// it cannot be bound. The reason stays short so the Esc hint beside it is
/// not cut off. A typed space binds the Space key.
pub fn capture_chord(
    key: KeySpec,
    ctrl: bool,
    shift: bool,
    alt: bool,
    super_key: bool,
) -> Result<Chord, String> {
    let key = match key {
        KeySpec::Char(' ') => KeySpec::Named(KeyName::Space),
        other => other,
    };
    let chord = Chord {
        ctrl,
        shift,
        alt,
        super_key,
        key,
    };
    if !(ctrl || alt || super_key) {
        return Err(format!("{chord} needs Ctrl, Alt or Super"));
    }
    Chord::parse(&chord.to_string()).map_err(|_| format!("{chord} can't be bound"))
}

/// The refusal for a key the keymap has no name for (a media key, say).
pub const UNNAMED_KEY: &str = "This key can't be bound";

fn named_entry(
    key: KeyName,
) -> Option<&'static (&'static [&'static str], KeyName, Option<Code>, &'static str)> {
    NAMED.iter().find(|entry| entry.1 == key)
}

impl KeyName {
    /// True for the mouse buttons, which only pointer bindings use.
    pub fn is_mouse(self) -> bool {
        matches!(
            self,
            KeyName::MouseLeft | KeyName::MouseRight | KeyName::MouseMiddle
        )
    }
}

impl Chord {
    /// True when the chord's key is a mouse button.
    pub fn is_mouse(&self) -> bool {
        matches!(self.key, KeySpec::Named(name) if name.is_mouse())
    }

    /// Parse `mod+…+key` (case-insensitive, whitespace ignored). Shifted
    /// glyphs fold to their key (`|` → `\`); Shift must be named explicitly.
    pub fn parse(text: &str) -> Result<Chord, String> {
        let chord = Self::parse_any(text)?;
        if chord.is_mouse() {
            return Err(format!(
                "{text:?} is a mouse button; bind it under [key_contexts.pointer]"
            ));
        }
        if !(chord.ctrl || chord.alt || chord.super_key) {
            return Err(format!(
                "{text:?}: a chord needs ctrl, alt, or super (plain and shift-only keys go to the terminal)"
            ));
        }
        Ok(chord)
    }

    /// Parse like [`Chord::parse`] but allow plain and Shift-only keys, which
    /// context bindings may use (Escape, `/`, Shift+Insert).
    pub fn parse_any(text: &str) -> Result<Chord, String> {
        let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        if cleaned.is_empty() {
            return Err("empty chord".into());
        }
        // Split on '+' but keep a trailing '+' as the key itself ("ctrl++").
        let mut parts: Vec<&str> = Vec::new();
        let mut rest = cleaned.as_str();
        loop {
            match rest.find('+') {
                Some(0) => {
                    // A leading '+' is the key (only valid as the last part).
                    parts.push("+");
                    rest = &rest[1..];
                    if rest.is_empty() {
                        break;
                    }
                    return Err(format!("{text:?}: unexpected text after '+' key"));
                }
                Some(i) => {
                    parts.push(&rest[..i]);
                    rest = &rest[i + 1..];
                    if rest.is_empty() {
                        // "ctrl+shift+" — trailing separator with no key.
                        return Err(format!("{text:?}: missing key after '+'"));
                    }
                }
                None => {
                    parts.push(rest);
                    break;
                }
            }
        }
        let (key_text, mods) = parts.split_last().expect("at least one part");
        let mut chord = Chord {
            ctrl: false,
            shift: false,
            alt: false,
            super_key: false,
            key: KeySpec::Char('a'),
        };
        for m in mods {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => chord.ctrl = true,
                "shift" => chord.shift = true,
                "alt" | "option" | "opt" => chord.alt = true,
                "super" | "cmd" | "command" | "meta" | "win" | "logo" => chord.super_key = true,
                other => return Err(format!("{text:?}: unknown modifier {other:?}")),
            }
        }
        chord.key =
            parse_key(key_text).ok_or_else(|| format!("{text:?}: unknown key {key_text:?}"))?;
        Ok(chord)
    }

    /// True when this key event is this chord. Ctrl/Shift/Alt exact; Super
    /// only when named. Physical scancode first, then the logical character
    /// (either glyph on the cap, case-insensitive).
    pub fn matches_key(&self, logical: &Logical, physical: Physical, modifiers: Mods) -> bool {
        if modifiers.control_key() != self.ctrl
            || modifiers.shift_key() != self.shift
            || modifiers.alt_key() != self.alt
        {
            return false;
        }
        if self.super_key && !modifiers.super_key() {
            return false;
        }
        match self.key {
            KeySpec::Char(c) => {
                if let Physical::Code(code) = physical {
                    if codes_for_char(c).contains(&code) {
                        return true;
                    }
                }
                match logical {
                    Logical::Character(text) => {
                        let mut chars = text.chars();
                        match (chars.next(), chars.next()) {
                            (Some(got), None) => unshift(got) == c,
                            _ => false,
                        }
                    }
                    Logical::Named(KeyName::Space) => c == ' ',
                    _ => false,
                }
            }
            KeySpec::Named(named) => {
                if let Logical::Named(got) = logical {
                    if *got == named {
                        return true;
                    }
                }
                if let (Physical::Code(code), Some(entry)) = (physical, named_entry(named)) {
                    if entry.2 == Some(code) {
                        return true;
                    }
                }
                if named == KeyName::Space {
                    return matches!(logical, Logical::Character(t) if t == " ");
                }
                false
            }
        }
    }

    /// True when this key event is this chord under `match_by`. With
    /// `extra_mods`, modifiers the chord does not name may also be held.
    pub fn matches_by(
        &self,
        logical: &Logical,
        physical: Physical,
        modifiers: Mods,
        match_by: MatchBy,
        extra_mods: bool,
    ) -> bool {
        let named_ok = |want: bool, got: bool| if want { got } else { extra_mods || !got };
        if !named_ok(self.ctrl, modifiers.control_key())
            || !named_ok(self.shift, modifiers.shift_key())
            || !named_ok(self.alt, modifiers.alt_key())
            || (self.super_key && !modifiers.super_key())
        {
            return false;
        }
        let by_position = || match (self.key, physical) {
            (KeySpec::Char(c), Physical::Code(code)) => codes_for_char(c).contains(&code),
            (KeySpec::Named(named), Physical::Code(code)) => {
                named_entry(named).is_some_and(|entry| entry.2 == Some(code))
            }
            _ => false,
        };
        let by_character = || match (self.key, logical) {
            (KeySpec::Char(c), Logical::Character(text)) => {
                let mut chars = text.chars();
                matches!((chars.next(), chars.next()), (Some(got), None) if unshift(got) == c)
            }
            (KeySpec::Char(' '), Logical::Named(KeyName::Space)) => true,
            (KeySpec::Named(named), Logical::Named(got)) => *got == named,
            (KeySpec::Named(KeyName::Space), Logical::Character(text)) => text == " ",
            _ => false,
        };
        match match_by {
            MatchBy::Either => by_position() || by_character(),
            MatchBy::Character => by_character(),
            MatchBy::Position => by_position(),
        }
    }

    /// Compact chord-strip label: `C-S-\`, `A-Left`, `Su-N`.
    pub fn label(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("C-");
        }
        if self.shift {
            out.push_str("S-");
        }
        if self.alt {
            out.push_str("A-");
        }
        if self.super_key {
            out.push_str("Su-");
        }
        match self.key {
            KeySpec::Char(c) => out.push(c.to_ascii_uppercase()),
            KeySpec::Named(n) => out.push_str(named_entry(n).map_or("?", |e| e.3)),
        }
        out
    }
}

impl fmt::Display for Chord {
    /// Canonical config spelling: `ctrl+shift+\`, `alt+left`, `super+n`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            f.write_str("ctrl+")?;
        }
        if self.shift {
            f.write_str("shift+")?;
        }
        if self.alt {
            f.write_str("alt+")?;
        }
        if self.super_key {
            f.write_str("super+")?;
        }
        match self.key {
            KeySpec::Char(c) => write!(f, "{c}"),
            KeySpec::Named(n) => f.write_str(named_entry(n).map_or("?", |e| e.0[0])),
        }
    }
}

fn parse_key(text: &str) -> Option<KeySpec> {
    let lower = text.to_ascii_lowercase();
    let mut chars = lower.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let base = unshift(c);
        if base == ' ' {
            return Some(KeySpec::Named(KeyName::Space));
        }
        if !codes_for_char(base).is_empty() {
            return Some(KeySpec::Char(base));
        }
        return None;
    }
    if let Some((_, c)) = SPELLED.iter().find(|(name, _)| *name == lower) {
        return Some(KeySpec::Char(unshift(*c)));
    }
    NAMED
        .iter()
        .find(|entry| entry.0.contains(&lower.as_str()))
        .map(|entry| KeySpec::Named(entry.1))
}

/// One `[keys]` value: a chord string or an array of chord strings.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(untagged)]
#[derive(schemars::JsonSchema, serde::Serialize)]
pub enum KeysValue {
    One(String),
    Many(Vec<String>),
    /// One chord as a table: `{ chord = "...", match = "position",
    /// confirm_reserved = true }`.
    Table(ChordEntry),
    /// Several chords, strings or tables.
    Tables(Vec<ChordEntry>),
}

/// One `[keys]` chord after reading: its text, how it matches, and whether a
/// reserved key is used on purpose.
struct GlobalEntry<'a> {
    text: &'a str,
    match_by: Option<&'a str>,
    when: Option<&'a str>,
    confirm_reserved: bool,
}

impl KeysValue {
    fn chords(&self) -> Vec<&str> {
        self.entries().into_iter().map(|entry| entry.text).collect()
    }

    fn entries(&self) -> Vec<GlobalEntry<'_>> {
        fn entry(e: &ChordEntry) -> GlobalEntry<'_> {
            match e {
                ChordEntry::Text(text) => GlobalEntry {
                    text,
                    match_by: None,
                    when: None,
                    confirm_reserved: false,
                },
                ChordEntry::Full {
                    chord,
                    match_by,
                    when,
                    confirm_reserved,
                    ..
                } => GlobalEntry {
                    text: chord,
                    match_by: match_by.as_deref(),
                    when: when.as_deref(),
                    confirm_reserved: confirm_reserved.unwrap_or(false),
                },
            }
        }
        match self {
            KeysValue::One(s) => vec![GlobalEntry {
                text: s,
                match_by: None,
                when: None,
                confirm_reserved: false,
            }],
            KeysValue::Many(v) => v
                .iter()
                .map(|s| GlobalEntry {
                    text: s,
                    match_by: None,
                    when: None,
                    confirm_reserved: false,
                })
                .collect(),
            KeysValue::Table(e) => vec![entry(e)],
            KeysValue::Tables(v) => v.iter().map(entry).collect(),
        }
    }
}

/// Additional standard macOS Command shortcuts, opt-in through
/// `macos_shortcuts = true`. Cmd+Q and Cmd+N are existing defaults.
/// Entries in `[keys]` replace these along with each action's other defaults.
fn macos_chord(action: Action) -> Option<&'static str> {
    Some(match action {
        Action::NewTab => "super+t",
        Action::CloseTab => "super+w",
        Action::Find => "super+f",
        Action::Copy => "super+c",
        Action::Paste => "super+v",
        Action::SelectAll => "super+a",
        Action::ClearScrollback => "super+k",
        Action::IncreaseFontSize => "super+shift+=",
        Action::DecreaseFontSize => "super+-",
        Action::ResetFontSize => "super+0",
        _ => return None,
    })
}

/// Runtime defaults. macOS moves pane focus off Option+Left/Right unless
/// `[keys]` sets those actions. [`default_chords`] itself stays portable
/// because the config template is generated from it.
/// The condition an action's chords carry unless an entry states its own:
/// copy, select all and line scroll give way to a full-screen program
/// (vim, less) unless Super is held.
pub fn default_when(action: Action) -> &'static str {
    match action {
        Action::Copy | Action::SelectAll | Action::ScrollLineUp | Action::ScrollLineDown => {
            "!guest_alt_screen || super_held"
        }
        _ => "",
    }
}

fn platform_default_chords(action: Action, mac_platform: bool) -> Vec<&'static str> {
    if mac_platform {
        match action {
            Action::FullSettings => return vec!["super+,"],
            Action::FocusLeft => return vec!["ctrl+alt+left"],
            Action::FocusRight => return vec!["ctrl+alt+right"],
            _ => {}
        }
    }
    default_chords(action)
}

/// Default chords per action (keybindings ). Reproduces the chords shipped
/// before user keybindings, including the macOS layout alternates.
pub fn default_chords(action: Action) -> Vec<&'static str> {
    match action {
        Action::SplitRight => vec!["ctrl+shift+\\", "ctrl+shift+e"],
        Action::SplitDown => vec!["ctrl+shift+-", "ctrl+shift+d"],
        Action::ClosePane => vec!["ctrl+shift+w"],
        Action::Detach => vec!["ctrl+shift+x"],
        Action::FocusLeft => vec!["alt+left"],
        Action::FocusRight => vec!["alt+right"],
        Action::FocusUp => vec!["alt+up"],
        Action::FocusDown => vec!["alt+down"],
        Action::FocusBorderNext => vec!["ctrl+shift+]"],
        Action::FocusBorderPrev => vec!["ctrl+shift+["],
        Action::BarColorNext => vec!["ctrl+shift+b"],
        Action::BarColorPrev => vec![],
        Action::NewTab => vec!["ctrl+shift+t"],
        // Ctrl+Shift+G is the tab overview. Cmd+Shift+G on macOS matches
        // the Finder's Go to Folder.
        Action::GoToDirectory => vec!["ctrl+shift+h", "super+shift+g"],
        Action::NewBlankTab => vec!["ctrl+alt+shift+t"],
        Action::NewSessionTab => vec!["ctrl+alt+shift+n"],
        Action::BlankSplitRight => vec!["ctrl+alt+shift+e"],
        Action::BlankSplitDown => vec!["ctrl+alt+shift+d"],
        Action::SessionSplitRight => vec!["ctrl+alt+shift+r"],
        Action::SessionSplitDown => vec!["ctrl+alt+shift+b"],
        Action::TerminalSwitcher => vec!["ctrl+shift+o"],
        Action::AgentMessages
        | Action::StartServer
        | Action::StopServer
        | Action::AttachSession
        | Action::ActivityMonitor
        | Action::UpdateRestart
        | Action::PluginsCheck
        | Action::PluginsUpdate
        | Action::RecentMessages => vec![],
        Action::JumpNeedsYou => vec!["ctrl+shift+u"],

        Action::CloseTab => vec!["ctrl+shift+q"],
        Action::RenameTab => vec!["ctrl+shift+r"],
        Action::RenamePane => vec![],
        Action::PrevTab => vec!["ctrl+shift+pageup"],
        Action::NextTab => vec!["ctrl+shift+pagedown"],
        Action::TabOverview => vec!["ctrl+shift+g"],
        Action::SelectTab(n) => vec![match n {
            1 => "ctrl+shift+1",
            2 => "ctrl+shift+2",
            3 => "ctrl+shift+3",
            4 => "ctrl+shift+4",
            5 => "ctrl+shift+5",
            6 => "ctrl+shift+6",
            7 => "ctrl+shift+7",
            8 => "ctrl+shift+8",
            _ => "ctrl+shift+9",
        }],
        Action::MovePanePrevTab => vec!["ctrl+shift+alt+pageup"],
        Action::MovePaneNextTab => vec!["ctrl+shift+alt+pagedown"],
        Action::BreakPane | Action::JoinPane => vec![],
        Action::MoveTabLeft | Action::MoveTabRight => vec![],
        Action::ZoomPane => vec!["ctrl+shift+z"],
        Action::FloatPane => vec!["ctrl+alt+shift+f"],
        Action::ResizeFloat(0) => vec!["ctrl+alt+shift+right"],
        Action::ResizeFloat(1) => vec!["ctrl+alt+shift+left"],
        Action::ResizeFloat(2) => vec!["ctrl+alt+shift+down"],
        Action::ResizeFloat(_) => vec!["ctrl+alt+shift+up"],
        Action::PresetSingle
        | Action::PresetSplitH
        | Action::PresetSplitV
        | Action::PresetGrid
        | Action::PresetMainVertical
        | Action::PresetMainHorizontal
        | Action::ArrangeSingle
        | Action::ArrangeSplit
        | Action::ArrangeGrid => vec![],
        // Ctrl+Shift+Fn, plus the pre-ADR aliases: Alt co-held (some boards
        // report it with Fn), Cmd+Shift+Fn and Ctrl+Alt+digit for macOS,
        // which steals Control-F2…F8.
        Action::Layout(n) => match n {
            2 => vec![
                "ctrl+shift+f2",
                "ctrl+shift+alt+f2",
                "super+shift+f2",
                "ctrl+alt+2",
            ],
            3 => vec![
                "ctrl+shift+f3",
                "ctrl+shift+alt+f3",
                "super+shift+f3",
                "ctrl+alt+3",
            ],
            4 => vec![
                "ctrl+shift+f4",
                "ctrl+shift+alt+f4",
                "super+shift+f4",
                "ctrl+alt+4",
            ],
            5 => vec![
                "ctrl+shift+f5",
                "ctrl+shift+alt+f5",
                "super+shift+f5",
                "ctrl+alt+5",
            ],
            6 => vec![
                "ctrl+shift+f6",
                "ctrl+shift+alt+f6",
                "super+shift+f6",
                "ctrl+alt+6",
            ],
            7 => vec![
                "ctrl+shift+f7",
                "ctrl+shift+alt+f7",
                "super+shift+f7",
                "ctrl+alt+7",
            ],
            8 => vec![
                "ctrl+shift+f8",
                "ctrl+shift+alt+f8",
                "super+shift+f8",
                "ctrl+alt+8",
            ],
            _ => vec![
                "ctrl+shift+f9",
                "ctrl+shift+alt+f9",
                "super+shift+f9",
                "ctrl+alt+9",
            ],
        },
        Action::NewWindow => vec!["super+n"],
        Action::ClearScrollback
        | Action::IncreaseFontSize
        | Action::DecreaseFontSize
        | Action::ResetFontSize => vec![],
        Action::Quit => vec!["super+q"],
        Action::OpenConfig | Action::FullSettings => vec![],
        Action::CommandPalette => vec!["ctrl+shift+p"],
        Action::PaletteFilterNext | Action::PaletteFilterPrev => vec![],
        Action::ThemePicker => vec!["ctrl+shift+,"],
        Action::OpenSpace => vec![],
        Action::DeleteSpace => vec![],
        Action::MovePaneToSpace => vec![],
        Action::SwapPanePrev => vec![],
        Action::SwapPaneNext => vec![],
        Action::RotatePanes => vec![],
        Action::RotatePanesBack => vec![],
        Action::FocusLastPane => vec![],
        Action::LastTab => vec![],
        Action::SpaceRailFocus
        | Action::SpaceRailContextMenu
        | Action::SpaceSettings
        | Action::UndoSpaceChange => vec![],
        Action::SpaceRailNext => vec![],
        Action::SpaceRailPrev => vec![],
        Action::SaveSpace => vec![],
        Action::Find => vec!["ctrl+shift+f"],
        Action::Walkthrough => vec![],
        Action::WalkthroughReset => vec![],
        Action::Copy => vec!["ctrl+shift+c"],
        Action::Paste => vec!["ctrl+shift+v"],
        Action::SelectAll => vec!["ctrl+shift+a"],
        Action::ScrollLineUp => vec!["ctrl+shift+up"],
        Action::ScrollLineDown => vec!["ctrl+shift+down"],
        Action::Transparency => vec![],
        Action::ChromeLayout => vec![],
        Action::SidebarCollapse => vec!["ctrl+alt+shift+s"],
    }
}

/// The effective binding table: defaults with user overrides applied and
/// validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyMap {
    /// Ordered (action, chord) pairs; no chord appears twice.
    bindings: Vec<(Action, Chord)>,
    /// How each global binding matches, aligned with `bindings`.
    modes: Vec<MatchBy>,
    /// When each global binding applies, aligned with `bindings`.
    whens: Vec<context::When>,
    /// Bindings of every other context.
    contexts: ContextMaps,
    /// `[[key_sends]]`: chords that send bytes to the program.
    sends: Vec<Send>,
    /// Things that load but deserve a word: reserved keys bound on purpose,
    /// an unbound command palette.
    warnings: Vec<String>,
}

impl Default for KeyMap {
    fn default() -> Self {
        KeyMap::from_config(None).expect("default key table is valid")
    }
}

impl KeyMap {
    /// Build from the `[keys]` table. `None` or an empty table is the
    /// default map. Errors name the offending entry.
    pub fn from_config(keys: Option<&BTreeMap<String, KeysValue>>) -> Result<KeyMap, String> {
        Self::from_config_with_macos(keys, false)
    }

    /// Build defaults with optional macOS Command shortcuts, then apply
    /// per-action config overrides. Config entries replace all defaults.
    /// The portable map keeps `alt+left` / `alt+right`. The live host passes
    /// [`Self::from_config_with_platform`] so macOS can move focus off Option.
    pub fn from_config_with_macos(
        keys: Option<&BTreeMap<String, KeysValue>>,
        macos_shortcuts: bool,
    ) -> Result<KeyMap, String> {
        Self::from_config_with_platform(keys, macos_shortcuts, false)
    }

    /// Same as [`Self::from_config_with_macos`], plus the macOS runtime
    /// overlay. When `mac_platform` is set and `[keys]` omits
    /// `focus_left` / `focus_right`, those defaults become
    /// `ctrl+alt+left` / `ctrl+alt+right` so Option+Left/Right can reach
    /// the shell as word jumps. The generated template leaves those two
    /// keys commented; a live `focus_left = "alt+left"` still pins Option.
    pub fn from_config_with_platform(
        keys: Option<&BTreeMap<String, KeysValue>>,
        macos_shortcuts: bool,
        mac_platform: bool,
    ) -> Result<KeyMap, String> {
        Self::from_config_full(keys, None, None, macos_shortcuts, mac_platform)
    }

    /// Build the whole map: `[keys]`, `[key_contexts]` and `[[key_sends]]`.
    pub fn from_config_full(
        keys: Option<&BTreeMap<String, KeysValue>>,
        key_contexts: Option<&KeyContexts>,
        key_sends: Option<&[KeySend]>,
        macos_shortcuts: bool,
        mac_platform: bool,
    ) -> Result<KeyMap, String> {
        let mut bindings: Vec<(Action, Chord)> = Vec::new();
        let mut modes: Vec<MatchBy> = Vec::new();
        let mut whens: Vec<context::When> = Vec::new();
        let mut user_chords: Vec<(Action, Chord, bool)> = Vec::new();
        for action in Action::all() {
            let name = action.name();
            let user = keys.and_then(|k| k.get(&name));
            let default_condition = context::When::parse_or_always(default_when(action));
            match user {
                Some(value) => {
                    for entry in value.entries() {
                        let chord =
                            Chord::parse(entry.text).map_err(|e| format!("keys.{name}: {e}"))?;
                        let mode = match entry.match_by {
                            None => MatchBy::Either,
                            Some(text) => MatchBy::from_name(text).ok_or_else(|| {
                                format!(
                                    "keys.{name}: match must be \"either\", \"character\" or \"position\", not {text:?}"
                                )
                            })?,
                        };
                        let when = match entry.when {
                            None => default_condition,
                            Some(text) => context::When::parse(text)
                                .map_err(|e| format!("keys.{name}: {e}"))?,
                        };
                        if !bindings.contains(&(action, chord)) {
                            bindings.push((action, chord));
                            modes.push(mode);
                            whens.push(when);
                            user_chords.push((action, chord, entry.confirm_reserved));
                        }
                    }
                }
                None => {
                    for text in platform_default_chords(action, mac_platform) {
                        let chord = Chord::parse(text).expect("default chord parses");
                        bindings.push((action, chord));
                        modes.push(MatchBy::Either);
                        whens.push(default_condition);
                    }
                    if macos_shortcuts {
                        if let Some(text) = macos_chord(action) {
                            let chord = Chord::parse(text).expect("macOS chord parses");
                            if !bindings.contains(&(action, chord)) {
                                bindings.push((action, chord));
                                modes.push(MatchBy::Either);
                                whens.push(default_condition);
                            }
                        }
                    }
                }
            }
        }
        if let Some(keys) = keys {
            for name in keys.keys() {
                if Action::from_name(name).is_none() {
                    return Err(format!(
                        "keys: unknown action {name:?}; see `prismattyc-host --help` for the action names"
                    ));
                }
            }
        }
        let contexts = context::build(key_contexts, mac_platform, macos_shortcuts)?;
        let mut warnings = Vec::new();
        let reserved = context::reserved_terminal_chords(&contexts);
        for (action, chord, confirmed) in &user_chords {
            if let Some((_, why)) = reserved.iter().find(|(taken, _)| taken == chord) {
                if *confirmed {
                    warnings.push(format!(
                        "keys.{}: {chord} is reserved ({why}); bound on purpose, so the terminal no longer gets it",
                        action.name()
                    ));
                } else {
                    return Err(format!(
                        "keys.{}: {chord} is reserved — {why}. To use it anyway, write {{ chord = \"{chord}\", confirm_reserved = true }}",
                        action.name()
                    ));
                }
            }
        }
        for (i, (a, chord)) in bindings.iter().enumerate() {
            if let Some((b, _)) = bindings[i + 1..].iter().find(|(_, other)| other == chord) {
                return Err(format!(
                    "keys: {} and {} are both bound to {chord}",
                    a.name(),
                    b.name()
                ));
            }
        }
        if !bindings
            .iter()
            .any(|(action, _)| *action == Action::CommandPalette)
        {
            warnings.push(
                "keys.command_palette has no chord; the palette is the way back to every action, so keep one"
                    .to_string(),
            );
        }
        let sends = context::sends(key_sends)?;
        for send in &sends {
            if let Some((action, _)) = bindings.iter().find(|(_, chord)| *chord == send.chord) {
                return Err(format!(
                    "key_sends: {} is already bound to {}",
                    send.chord,
                    action.name()
                ));
            }
        }
        Ok(KeyMap {
            bindings,
            modes,
            whens,
            contexts,
            sends,
            warnings,
        })
    }

    /// Bindings of the non-global contexts.
    pub fn contexts(&self) -> &ContextMaps {
        &self.contexts
    }

    /// The first action in `context` bound to this key event under `facts`.
    pub fn context_action(
        &self,
        context: Context,
        logical: &Logical,
        physical: Physical,
        modifiers: Mods,
        facts: Facts,
    ) -> Option<&'static str> {
        self.contexts
            .resolve(context, logical, physical, modifiers, facts)
    }

    /// True when the held modifiers satisfy some binding of a context
    /// action, whatever its key (modifier gestures such as take_mouse).
    pub fn context_modifiers_hold(
        &self,
        context: Context,
        action: &str,
        modifiers: Mods,
        facts: Facts,
    ) -> bool {
        self.contexts
            .modifiers_hold(context, action, modifiers, facts)
    }

    /// Bytes a `[[key_sends]]` chord sends for this key event.
    pub fn send_for_key(
        &self,
        logical: &Logical,
        physical: Physical,
        modifiers: Mods,
    ) -> Option<&[u8]> {
        self.sends
            .iter()
            .find(|send| send.chord.matches_key(logical, physical, modifiers))
            .map(|send| send.bytes.as_slice())
    }

    /// Warnings from loading: the config is valid, but these are worth saying.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Actions whose macOS Command shortcut is suppressed by an explicit
    /// non-empty `[keys]` entry that does not bind the Command chord.
    /// Each entry is the action plus the suppressed macOS chord spelling.
    /// Empty entries (`[]`) intentionally unbind the action and are skipped.
    /// Unparseable user chords are skipped here; `from_config_with_macos`
    /// still rejects them as load errors.
    pub fn macos_suppressed_actions(
        keys: Option<&BTreeMap<String, KeysValue>>,
    ) -> Vec<(Action, String)> {
        let Some(keys) = keys else {
            return Vec::new();
        };
        let mut suppressed = Vec::new();
        for action in Action::all() {
            let Some(macos) = macos_chord(action) else {
                continue;
            };
            let Some(value) = keys.get(&action.name()) else {
                continue;
            };
            let texts = value.chords();
            if texts.is_empty() {
                continue;
            }
            let Ok(expected) = Chord::parse(macos) else {
                continue;
            };
            let mut keeps_macos = false;
            for text in texts {
                if let Ok(chord) = Chord::parse(text) {
                    if chord == expected {
                        keeps_macos = true;
                        break;
                    }
                }
            }
            if !keeps_macos {
                suppressed.push((action, macos.to_string()));
            }
        }
        suppressed
    }

    /// One row per host action, including actions without an active chord.
    pub fn listing(&self) -> String {
        Action::all()
            .into_iter()
            .map(|action| {
                let chords = self.spellings(action);
                let chords = if chords.is_empty() {
                    "(unbound)".to_string()
                } else {
                    chords.join(", ")
                };
                format!("{:<22} {chords}", action.name())
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The action for a key event, if any chord matches.
    pub fn action_for_key(
        &self,
        logical: &Logical,
        physical: Physical,
        modifiers: Mods,
    ) -> Option<Action> {
        self.action_for_key_with(logical, physical, modifiers, Facts::default())
    }

    /// The global action for a key event whose binding's condition holds
    /// under `facts`.
    pub fn action_for_key_with(
        &self,
        logical: &Logical,
        physical: Physical,
        modifiers: Mods,
        facts: Facts,
    ) -> Option<Action> {
        self.bindings
            .iter()
            .zip(&self.modes)
            .zip(&self.whens)
            .find(|(((_, chord), mode), when)| {
                when.holds(facts) && chord.matches_by(logical, physical, modifiers, **mode, false)
            })
            .map(|(((action, _), _), _)| *action)
    }

    /// True when `action` may run under `facts` however it was started (a
    /// key, the palette, a menu): some chord of it has a condition that
    /// holds, or, with no chord, its default condition holds.
    pub fn action_allowed(&self, action: Action, facts: Facts) -> bool {
        let mut whens = self
            .bindings
            .iter()
            .zip(&self.whens)
            .filter(|((bound, _), _)| *bound == action)
            .map(|(_, when)| *when)
            .peekable();
        if whens.peek().is_none() {
            return context::When::parse_or_always(default_when(action)).holds(facts);
        }
        whens.any(|when| when.holds(facts))
    }

    /// Every (action, chord) pair, in table order.
    pub fn bindings(&self) -> &[(Action, Chord)] {
        &self.bindings
    }

    /// Chords bound to `action`, in table order.
    pub fn chords(&self, action: Action) -> Vec<Chord> {
        self.bindings
            .iter()
            .filter(|(a, _)| *a == action)
            .map(|(_, c)| *c)
            .collect()
    }

    /// Chord-strip label for an action: chords joined with `/`, sharing the
    /// modifier prefix when all chords have the same modifiers (`C-S-\/E`).
    /// Empty string when unbound.
    pub fn label(&self, action: Action) -> String {
        let chords = self.chords(action);
        let Some(first) = chords.first() else {
            return String::new();
        };
        let same_mods = chords.iter().all(|c| {
            (c.ctrl, c.shift, c.alt, c.super_key)
                == (first.ctrl, first.shift, first.alt, first.super_key)
        });
        if same_mods {
            let full = first.label();
            let prefix_len = full.len() - key_label(first).len();
            let prefix = &full[..prefix_len];
            let keys: Vec<String> = chords.iter().map(key_label).collect();
            format!("{prefix}{}", keys.join("/"))
        } else {
            chords
                .iter()
                .map(Chord::label)
                .collect::<Vec<_>>()
                .join("/")
        }
    }

    /// Canonical config spellings for `--help` and docs.
    pub fn spellings(&self, action: Action) -> Vec<String> {
        self.chords(action)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Palette chord column: the chords that share the first chord's
    /// modifiers, each in full, joined by ` · ` (`C-S-\ · C-S-E`). The
    /// Alt-co-held, Cmd and Ctrl+Alt aliases are omitted. Empty when unbound.
    pub fn palette_label(&self, action: Action) -> String {
        let chords = self.chords(action);
        let Some(first) = chords.first() else {
            return String::new();
        };
        chords
            .iter()
            .filter(|c| {
                (c.ctrl, c.shift, c.alt, c.super_key)
                    == (first.ctrl, first.shift, first.alt, first.super_key)
            })
            .map(Chord::label)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn key_label(chord: &Chord) -> String {
    match chord.key {
        KeySpec::Char(c) => c.to_ascii_uppercase().to_string(),
        KeySpec::Named(n) => named_entry(n).map_or("?", |e| e.3).to_string(),
    }
}

#[cfg(test)]
mod detail_contract_tests {
    use super::*;

    #[test]
    fn palette_notes_describe_messages_maintenance_and_local_pane_moves() {
        assert!(Action::AgentMessages.note().unwrap().contains("messages"));
        assert!(Action::UpdateRestart
            .note()
            .unwrap()
            .contains("restart components"));
        assert!(Action::MovePaneToSpace
            .note()
            .unwrap()
            .contains("Blank terminals"));
        for action in Action::all() {
            if let Some(note) = action.note() {
                assert!(!note.is_empty());
                assert!(!note.contains('\n'));
            }
        }
    }

    #[test]
    fn shifted_punctuation_matches_the_same_physical_shortcut_key() {
        for (shifted, base) in "~!@#$%^&*()_+{}|:\"<>?"
            .chars()
            .zip("`1234567890-=[]\\;',./".chars())
        {
            assert_eq!(unshift(shifted), base);
        }
        assert_eq!(unshift('A'), 'a');
        assert_eq!(unshift('é'), 'é');
    }

    #[test]
    fn every_action_has_sentence_case_human_title() {
        for action in Action::all() {
            let title = action.title();
            assert!(!title.is_empty(), "{} has empty title", action.name());
            assert!(
                !title.contains('_'),
                "{} title {title:?} must not contain underscores",
                action.name()
            );
            let first = title.chars().next().expect("non-empty title");
            assert!(
                first.is_uppercase(),
                "{} title {title:?} must start with an uppercase letter",
                action.name()
            );
        }
    }
}
