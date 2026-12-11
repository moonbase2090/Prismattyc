//! Context bindings: keys that act only in one part of the app.
//!
//! The global context is the `[keys]` table and the [`crate::Action`] enum.
//! Every other context lives under `[key_contexts.<context>]`, so its action
//! names never clash with global ones. A context binding may be a plain or
//! Shift-only key (Escape, `/`), may say whether it matches the typed
//! character, the key position, or either, and may carry a condition from a
//! closed set the app evaluates for each key event.

use std::collections::BTreeMap;
use std::fmt;

use crate::{Chord, Logical, Mods, Physical};

/// A part of the app with its own bindings, resolved after the global keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Context {
    /// Keys the terminal handles before bytes go to the program: selection,
    /// paste fallback, find fallbacks.
    Terminal,
    /// macOS application menu items outside the global actions.
    MacosMenu,
    /// The command palette.
    Palette,
    /// Context menus and the Space panel.
    Menu,
    /// The Space, terminal, attach and remote pickers.
    Picker,
    /// The theme picker.
    ThemePicker,
    /// The go-to-directory picker.
    DirPicker,
    /// The tab overview.
    Overview,
    /// Find in the terminal.
    Find,
    /// The restart and Transparency dialogs.
    Dialog,
    /// The session name prompt.
    Prompt,
    /// The restore-previous-session prompt.
    Restore,
    /// The splash screen.
    Splash,
    /// The server card on a stopped pane.
    Card,
    /// Text fields in overlays: queries, names and values.
    Text,
    /// The Transparency dialog.
    Transparency,
    /// The walkthrough caption.
    Caption,
    /// The Space rail and sidebar with keyboard focus.
    Rail,
    /// Renaming a tab in place.
    Rename,
    /// The Settings panel.
    Settings,
    /// A text field in the Space panel.
    SpaceField,
    /// Mouse gestures.
    Pointer,
    /// A pane whose session has ended.
    Placeholder,
}

impl Context {
    pub const ALL: [Context; 23] = [
        Context::Terminal,
        Context::MacosMenu,
        Context::Palette,
        Context::Menu,
        Context::Picker,
        Context::ThemePicker,
        Context::DirPicker,
        Context::Overview,
        Context::Find,
        Context::Dialog,
        Context::Prompt,
        Context::Restore,
        Context::Splash,
        Context::Card,
        Context::Placeholder,
        Context::Text,
        Context::Transparency,
        Context::Caption,
        Context::Rail,
        Context::Rename,
        Context::Settings,
        Context::SpaceField,
        Context::Pointer,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Context::Terminal => "terminal",
            Context::MacosMenu => "macos_menu",
            Context::Palette => "palette",
            Context::Menu => "menu",
            Context::Picker => "picker",
            Context::ThemePicker => "theme_picker",
            Context::DirPicker => "dir_picker",
            Context::Overview => "overview",
            Context::Find => "find",
            Context::Dialog => "dialog",
            Context::Prompt => "prompt",
            Context::Restore => "restore",
            Context::Splash => "splash",
            Context::Card => "card",
            Context::Text => "text",
            Context::Transparency => "transparency",
            Context::Caption => "caption",
            Context::Rail => "rail",
            Context::Rename => "rename",
            Context::Settings => "settings",
            Context::SpaceField => "space_field",
            Context::Pointer => "pointer",
            Context::Placeholder => "placeholder",
        }
    }

    pub fn from_name(name: &str) -> Option<Context> {
        Context::ALL
            .into_iter()
            .find(|context| context.name() == name)
    }

    /// What the context covers, for docs and listings.
    pub fn describe(self) -> &'static str {
        match self {
            Context::Terminal => "keys the terminal handles before the program sees them",
            Context::MacosMenu => "macOS application menu items",
            Context::Palette => "the command palette",
            Context::Menu => "context menus and the Space panel",
            Context::Picker => "the Space, terminal, attach and remote pickers",
            Context::ThemePicker => "the theme picker",
            Context::DirPicker => "the go-to-directory picker",
            Context::Overview => "the tab overview",
            Context::Find => "find in the terminal",
            Context::Dialog => "the restart dialog",
            Context::Prompt => "the session name prompt",
            Context::Restore => "the restore-previous-session prompt",
            Context::Splash => "the splash screen",
            Context::Card => "the server card on a stopped pane",
            Context::Text => "text fields in overlays: queries, names and values",
            Context::Transparency => "the Transparency dialog",
            Context::Caption => "the walkthrough caption",
            Context::Rail => "the Space rail and sidebar with keyboard focus",
            Context::Rename => "renaming a tab in place",
            Context::Settings => "the Settings panel",
            Context::SpaceField => "a text field in the Space panel",
            Context::Pointer => "mouse gestures",
            Context::Placeholder => "a pane whose session has ended",
        }
    }

    /// The actions this context offers, in display order.
    pub fn actions(self) -> &'static [ContextAction] {
        match self {
            Context::Terminal => TERMINAL,
            Context::MacosMenu => MACOS_MENU,
            Context::Palette => PALETTE,
            Context::Menu => MENU,
            Context::Picker => PICKER,
            Context::ThemePicker => THEME_PICKER,
            Context::DirPicker => DIR_PICKER,
            Context::Overview => OVERVIEW,
            Context::Find => FIND,
            Context::Dialog => DIALOG,
            Context::Prompt => PROMPT,
            Context::Restore => RESTORE,
            Context::Splash => SPLASH,
            Context::Card => CARD,
            Context::Text => TEXT,
            Context::Transparency => TRANSPARENCY,
            Context::Caption => CAPTION,
            Context::Rail => RAIL,
            Context::Rename => RENAME,
            Context::Settings => SETTINGS,
            Context::SpaceField => SPACE_FIELD,
            Context::Pointer => POINTER,
            Context::Placeholder => PLACEHOLDER,
        }
    }

    pub fn action(self, name: &str) -> Option<&'static ContextAction> {
        self.actions().iter().find(|action| action.name == name)
    }

    /// Overlays own the keyboard while open and always keep a way to close.
    pub fn is_overlay(self) -> bool {
        !matches!(
            self,
            Context::Terminal | Context::MacosMenu | Context::Pointer
        )
    }

    /// True when config may not leave this action with no key: an overlay's
    /// cancel, so the overlay can always be closed from the keyboard.
    pub fn keeps_one(self, action: &str) -> bool {
        self.is_overlay() && action == "cancel"
    }
}

impl fmt::Display for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// How a binding's key is compared with a key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchBy {
    /// The physical position first, then the typed character (the global
    /// table's long-standing rule).
    #[default]
    Either,
    /// Only the character the layout typed.
    Character,
    /// Only the physical key position.
    Position,
}

impl MatchBy {
    pub fn from_name(name: &str) -> Option<MatchBy> {
        match name {
            "either" => Some(MatchBy::Either),
            "character" => Some(MatchBy::Character),
            "position" => Some(MatchBy::Position),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            MatchBy::Either => "either",
            MatchBy::Character => "character",
            MatchBy::Position => "position",
        }
    }
}

/// A fact about the app at the moment of a key event. The set is closed: a
/// binding can only name these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Fact {
    /// A full-screen program (vim, less) owns the alternate screen.
    GuestAltScreen,
    /// A selection of more than one cell exists.
    Selection,
    /// Keyboard select mode is on, or any selection exists.
    SelectMode,
    /// Keyboard select mode is on (motion keys extend without Shift).
    KeyboardSelect,
    /// The view is scrolled back from the live bottom.
    ScrolledBack,
    /// `smart_ctrl_c` is on.
    SmartCtrlC,
    /// The overlay's query field is empty.
    QueryEmpty,
    /// Super (Command, Windows) is held.
    SuperHeld,
    /// The palette is waiting for a digit after a collapsed family.
    FamilyCollapsed,
    /// The key is held down and repeating.
    Repeat,
    /// The Space rail runs top to bottom (left or right of the panes).
    RailVertical,
}

impl Fact {
    pub const ALL: [Fact; 11] = [
        Fact::GuestAltScreen,
        Fact::Selection,
        Fact::SelectMode,
        Fact::KeyboardSelect,
        Fact::ScrolledBack,
        Fact::SmartCtrlC,
        Fact::QueryEmpty,
        Fact::SuperHeld,
        Fact::FamilyCollapsed,
        Fact::Repeat,
        Fact::RailVertical,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Fact::GuestAltScreen => "guest_alt_screen",
            Fact::Selection => "selection",
            Fact::SelectMode => "select_mode",
            Fact::KeyboardSelect => "keyboard_select",
            Fact::ScrolledBack => "scrolled_back",
            Fact::SmartCtrlC => "smart_ctrl_c",
            Fact::QueryEmpty => "query_empty",
            Fact::SuperHeld => "super_held",
            Fact::FamilyCollapsed => "family_collapsed",
            Fact::Repeat => "repeat",
            Fact::RailVertical => "rail_vertical",
        }
    }

    pub fn from_name(name: &str) -> Option<Fact> {
        Fact::ALL.into_iter().find(|fact| fact.name() == name)
    }

    fn bit(self) -> u16 {
        1 << (self as u16)
    }
}

/// The facts true for one key event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts(u16);

impl Facts {
    pub fn with(mut self, fact: Fact, on: bool) -> Facts {
        if on {
            self.0 |= fact.bit();
        } else {
            self.0 &= !fact.bit();
        }
        self
    }

    pub fn has(self, fact: Fact) -> bool {
        self.0 & fact.bit() != 0
    }
}

/// One alternative of a condition: facts that must hold and facts that
/// must not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Term {
    required: u16,
    refused: u16,
}

impl Term {
    fn holds(self, facts: Facts) -> bool {
        facts.0 & self.required == self.required && facts.0 & self.refused == 0
    }

    fn excludes(self, other: Term) -> bool {
        self.required & other.refused != 0 || self.refused & other.required != 0
    }
}

/// The most `||` alternatives one condition may have.
const MAX_ALTERNATIVES: usize = 4;

/// A binding's condition: `fact && !fact`, optionally several such
/// alternatives joined with `||`. Empty means always.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct When {
    terms: [Term; MAX_ALTERNATIVES],
    len: u8,
}

impl Default for When {
    fn default() -> When {
        When::ALWAYS
    }
}

impl When {
    pub const ALWAYS: When = When {
        terms: [Term {
            required: 0,
            refused: 0,
        }; MAX_ALTERNATIVES],
        len: 1,
    };

    fn terms(&self) -> &[Term] {
        &self.terms[..self.len as usize]
    }

    /// Parse `fact && !fact && … || fact && …`.
    pub fn parse(text: &str) -> Result<When, String> {
        let alternatives: Vec<&str> = text.split("||").collect();
        if alternatives.len() > MAX_ALTERNATIVES {
            return Err(format!(
                "{text:?}: at most {MAX_ALTERNATIVES} alternatives joined with ||"
            ));
        }
        let mut when = When {
            len: alternatives.len() as u8,
            ..When::ALWAYS
        };
        for (slot, alternative) in alternatives.into_iter().enumerate() {
            let term = &mut when.terms[slot];
            for part in alternative.split("&&").map(str::trim) {
                if part.is_empty() {
                    return Err(format!("{text:?}: empty condition term"));
                }
                let (negated, name) = match part.strip_prefix('!') {
                    Some(name) => (true, name.trim()),
                    None => (false, part),
                };
                let fact = Fact::from_name(name).ok_or_else(|| {
                    let known: Vec<&str> = Fact::ALL.iter().map(|fact| fact.name()).collect();
                    format!(
                        "{text:?}: unknown condition {name:?}; known: {}",
                        known.join(", ")
                    )
                })?;
                if negated {
                    term.refused |= fact.bit();
                } else {
                    term.required |= fact.bit();
                }
            }
        }
        Ok(when)
    }

    /// True when no facts can satisfy both: every alternative of one needs
    /// a fact that every alternative of the other refuses, pair by pair.
    pub fn excludes(self, other: When) -> bool {
        self.terms()
            .iter()
            .all(|a| other.terms().iter().all(|b| a.excludes(*b)))
    }

    pub fn holds(self, facts: Facts) -> bool {
        self.terms().iter().any(|term| term.holds(facts))
    }

    pub fn is_always(self) -> bool {
        self.terms().iter().any(|term| *term == Term::default())
    }

    /// True when every fresh key press satisfies the condition, whatever
    /// the facts: some alternative requires nothing and refuses at most
    /// `repeat`.
    pub fn holds_on_every_press(self) -> bool {
        let repeat = Fact::Repeat.bit();
        self.terms()
            .iter()
            .any(|term| term.required == 0 && term.refused & !repeat == 0)
    }

    /// Facts that satisfy the condition: its first alternative's required
    /// facts.
    pub fn example(self) -> Facts {
        Facts(self.terms[0].required)
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, term) in self.terms().iter().enumerate() {
            if index > 0 {
                f.write_str(" || ")?;
            }
            let mut first = true;
            for fact in Fact::ALL {
                let bit = fact.bit();
                let prefix = if term.required & bit != 0 {
                    ""
                } else if term.refused & bit != 0 {
                    "!"
                } else {
                    continue;
                };
                if !first {
                    f.write_str(" && ")?;
                }
                first = false;
                write!(f, "{prefix}{}", fact.name())?;
            }
        }
        Ok(())
    }
}

/// How a context action is reserved, if at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// An ordinary binding.
    Normal,
    /// Programs in the terminal rely on this key. Using it for a global
    /// action needs `confirm_reserved = true`.
    Terminal,
}

/// One default binding of a context action.
#[derive(Debug, Clone, Copy)]
pub struct DefaultBinding {
    pub chord: &'static str,
    pub match_by: MatchBy,
    pub when: &'static str,
    /// Modifiers that may also be held when the chord does not name them.
    pub extra: Mods,
    /// Only on macOS.
    pub mac_only: bool,
    /// Only when `macos_shortcuts` is on.
    pub shortcuts: bool,
    /// Only off macOS.
    pub not_mac: bool,
}

/// Modifiers a binding tolerates beyond its chord.
pub mod extra {
    use crate::Mods;

    /// Super only: how every chord matched before contexts existed.
    pub const LEGACY: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
        super_key: true,
    };
    /// Shift only.
    pub const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
        super_key: false,
    };
    /// Any but Alt.
    pub const NOT_ALT: Mods = Mods {
        ctrl: true,
        shift: true,
        alt: false,
        super_key: true,
    };
    /// Any but Shift.
    pub const NOT_SHIFT: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: true,
        super_key: true,
    };
    /// Shift and Super.
    pub const SHIFT_SUPER: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
        super_key: true,
    };
    /// Alt only.
    pub const ALT: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: true,
        super_key: false,
    };
    /// Any modifier.
    pub const ANY: Mods = Mods {
        ctrl: true,
        shift: true,
        alt: true,
        super_key: true,
    };
}

const fn bind(chord: &'static str, match_by: MatchBy, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by,
        when,
        extra: extra::LEGACY,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

/// Like [`bind`], but extra modifiers do not stop it matching.
const fn loose(chord: &'static str, match_by: MatchBy, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by,
        when,
        extra: extra::ANY,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

const fn mac(chord: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when: "",
        extra: extra::LEGACY,
        mac_only: true,
        shortcuts: false,
        not_mac: false,
    }
}

/// Outside keyboard select mode, or inside a full-screen program, where the
/// arrows are not selection keys.
const NOT_SELECTING: &str = "!keyboard_select || guest_alt_screen";

/// A macOS terminal key that edits the shell's line, matched by its
/// logical key with exactly the modifiers it names.
const fn mac_edit(chord: &'static str, shortcuts: bool) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Character,
        when: NOT_SELECTING,
        extra: Mods::NONE,
        mac_only: true,
        shortcuts,
        not_mac: false,
    }
}

/// An overlay key that tolerates exactly the modifiers in `extra`.
const fn with(chord: &'static str, extra: Mods) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when: "",
        extra,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

/// An overlay key: Shift may also be held (overlay keys always ignored it);
/// Ctrl, Alt and Super may not.
const fn key(chord: &'static str) -> DefaultBinding {
    with(chord, extra::SHIFT)
}

/// An overlay key that any modifier may accompany.
const fn any(chord: &'static str) -> DefaultBinding {
    with(chord, extra::ANY)
}

/// An overlay key that any modifier may accompany, under `when`.
const fn any_when(chord: &'static str, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when,
        extra: extra::ANY,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

/// An overlay key that matches only exactly as written.
const fn exact(chord: &'static str) -> DefaultBinding {
    exact_when(chord, "")
}

/// A pointer gesture: a mouse button with exactly the modifiers named, plus
/// those in `extra`. `mac` is Some(true) for macOS only, Some(false) for
/// other platforms only.
const fn gesture(chord: &'static str, extra: Mods, mac: Option<bool>) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when: "",
        extra,
        mac_only: matches!(mac, Some(true)),
        shortcuts: false,
        not_mac: matches!(mac, Some(false)),
    }
}

/// An overlay key that tolerates exactly the modifiers in `extra`, under
/// `when`.
const fn with_when(chord: &'static str, extra: Mods, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when,
        extra,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

/// An overlay key that matches only exactly as written, under `when`.
const fn exact_when(chord: &'static str, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when,
        extra: Mods::NONE,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

/// An overlay key with Shift tolerated, under `when`.
const fn key_when(chord: &'static str, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when,
        extra: extra::SHIFT,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

/// An overlay key matched by the character it types, under `when`.
const fn typed(chord: &'static str, extra: Mods, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Character,
        when,
        extra,
        mac_only: false,
        shortcuts: false,
        not_mac: false,
    }
}

/// An action that exists in one context.
#[derive(Debug, Clone, Copy)]
pub struct ContextAction {
    pub name: &'static str,
    pub describe: &'static str,
    pub defaults: &'static [DefaultBinding],
    pub tier: Tier,
}

use self::MatchBy::{Character, Either};

const MOTION_ALT: &str = "guest_alt_screen && super_held";

/// Terminal context. The defaults reproduce the keys the terminal handled
/// before they were bindings.
pub const TERMINAL: &[ContextAction] = &[
    ContextAction {
        name: "copy_selection",
        describe: "interrupt; copies a selection when smart_ctrl_c is on",
        defaults: &[bind(
            "ctrl+c",
            Character,
            "selection && smart_ctrl_c && !guest_alt_screen",
        )],
        tier: Tier::Terminal,
    },
    ContextAction {
        name: "clear_selection",
        describe: "clear the selection and leave keyboard select mode",
        defaults: &[loose("escape", Either, "select_mode && !guest_alt_screen")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "mark",
        describe: "start a keyboard selection at the cursor",
        defaults: &[
            bind("ctrl+space", Character, "!guest_alt_screen"),
            bind("ctrl+2", Character, "!guest_alt_screen"),
            bind("ctrl+space", Character, MOTION_ALT),
            bind("ctrl+2", Character, MOTION_ALT),
        ],
        tier: Tier::Terminal,
    },
    ContextAction {
        name: "extend_left",
        describe: "extend the selection left",
        defaults: &[
            loose("shift+left", Either, "!guest_alt_screen"),
            loose("left", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+left", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "extend_right",
        describe: "extend the selection right",
        defaults: &[
            loose("shift+right", Either, "!guest_alt_screen"),
            loose("right", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+right", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "extend_up",
        describe: "extend the selection up",
        defaults: &[
            loose("shift+up", Either, "!guest_alt_screen"),
            loose("up", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+up", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "extend_down",
        describe: "extend the selection down",
        defaults: &[
            loose("shift+down", Either, "!guest_alt_screen"),
            loose("down", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+down", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "extend_line_start",
        describe: "extend the selection to the line start",
        defaults: &[
            loose("shift+home", Either, "!guest_alt_screen"),
            loose("home", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+home", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "extend_line_end",
        describe: "extend the selection to the line end",
        defaults: &[
            loose("shift+end", Either, "!guest_alt_screen"),
            loose("end", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+end", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "extend_page_up",
        describe: "extend the selection a page up",
        defaults: &[
            loose("shift+pageup", Either, "!guest_alt_screen"),
            loose("pageup", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+pageup", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "extend_page_down",
        describe: "extend the selection a page down",
        defaults: &[
            loose("shift+pagedown", Either, "!guest_alt_screen"),
            loose("pagedown", Either, "keyboard_select && !guest_alt_screen"),
            loose("shift+pagedown", Either, MOTION_ALT),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "paste_fallback",
        describe: "paste with Shift+Insert or the Paste key",
        defaults: &[
            bind("shift+insert", Either, ""),
            bind("shift+paste", Either, ""),
            bind("ctrl+shift+paste", Either, ""),
        ],
        tier: Tier::Terminal,
    },
    ContextAction {
        name: "find_fallback",
        describe: "open find from nested terminals that take Ctrl+Shift+F",
        defaults: &[
            bind("ctrl+shift+/", Character, ""),
            bind("ctrl+shift+;", Character, ""),
            bind("ctrl+shift+'", Character, ""),
            bind("ctrl+shift+.", Character, ""),
        ],
        tier: Tier::Terminal,
    },
    ContextAction {
        name: "find_slash",
        describe: "open find with / while scrolled back",
        defaults: &[bind("/", Character, "scrolled_back")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "line_start",
        describe: "send Ctrl+A, the shell's start of line (macOS, with macos_shortcuts)",
        defaults: &[mac_edit("super+left", true)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "line_end",
        describe: "send Ctrl+E, the shell's end of line (macOS, with macos_shortcuts)",
        defaults: &[mac_edit("super+right", true)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "kill_line",
        describe: "send Ctrl+U, the shell's delete to start of line (macOS, with macos_shortcuts)",
        defaults: &[mac_edit("super+backspace", true)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "word_left",
        describe: "send Esc b, the shell's word back (macOS)",
        defaults: &[mac_edit("alt+left", false)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "word_right",
        describe: "send Esc f, the shell's word forward (macOS)",
        defaults: &[mac_edit("alt+right", false)],
        tier: Tier::Normal,
    },
];

/// The command palette. The defaults reproduce the keys it handled
/// before they were bindings.
pub const PALETTE: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "select the row above",
        defaults: &[key("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "select the row below",
        defaults: &[key("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_up",
        describe: "move up a page",
        defaults: &[key("pageup")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_down",
        describe: "move down a page",
        defaults: &[key("pagedown")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "select the first row",
        defaults: &[key("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "select the last row",
        defaults: &[key("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "run",
        describe: "run the selected row",
        defaults: &[key("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "filter_next",
        describe: "next filter chip",
        defaults: &[key_when("right", "!family_collapsed"), key("ctrl+right")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "filter_prev",
        describe: "previous filter chip",
        defaults: &[key_when("left", "!family_collapsed"), key("ctrl+left")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the palette",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// Context menus and the Space panel. The defaults reproduce the keys it handled
/// before they were bindings.
pub const MENU: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "select the item above",
        defaults: &[key("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "select the item below",
        defaults: &[key("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "select the first item",
        defaults: &[key("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "select the last item",
        defaults: &[key("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "activate",
        describe: "choose the selected item",
        defaults: &[key("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the menu",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The Space, terminal, attach and remote pickers. The defaults reproduce the keys it handled
/// before they were bindings.
pub const PICKER: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "select the row above",
        defaults: &[key("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "select the row below",
        defaults: &[key("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "activate",
        describe: "open the selected row",
        defaults: &[with("enter", Mods::NONE)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "open_new_space",
        describe: "attach picker: open the session in a new Space",
        defaults: &[with("shift+enter", Mods::NONE)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the picker, or step back from a confirm",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The theme picker. The defaults reproduce the keys it handled
/// before they were bindings.
pub const THEME_PICKER: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "previous theme",
        defaults: &[any("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "next theme",
        defaults: &[any("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_up",
        describe: "move up a page",
        defaults: &[any("pageup")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_down",
        describe: "move down a page",
        defaults: &[any("pagedown")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "first theme",
        defaults: &[any("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "last theme",
        defaults: &[any("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "open_family",
        describe: "open the selected theme family",
        defaults: &[any("right")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "back",
        describe: "back to the theme families",
        defaults: &[any("left")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "activate",
        describe: "keep the selected theme",
        defaults: &[any_when("enter", "!repeat")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close and restore the previous theme",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The go-to-directory picker. The defaults reproduce the keys it handled
/// before they were bindings.
pub const DIR_PICKER: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "select the row above",
        defaults: &[any("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "select the row below",
        defaults: &[any("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_up",
        describe: "move up a page",
        defaults: &[any("pageup")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_down",
        describe: "move down a page",
        defaults: &[any("pagedown")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "select the first row",
        defaults: &[any("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "select the last row",
        defaults: &[any("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "open",
        describe: "open the directory in a new tab",
        defaults: &[with("enter", extra::NOT_ALT)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "open_split",
        describe: "open the directory in a split",
        defaults: &[any("alt+enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "into",
        describe: "list the selected directory",
        defaults: &[any("tab"), any("right")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "parent",
        describe: "list the parent directory when the query is empty",
        defaults: &[any("left")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "toggle_hidden",
        describe: "show or hide hidden directories",
        defaults: &[
            typed("ctrl+.", extra::ANY, ""),
            typed("super+.", extra::ANY, ""),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the picker",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The tab overview. The defaults reproduce the keys it handled
/// before they were bindings.
pub const OVERVIEW: &[ContextAction] = &[
    ContextAction {
        name: "left",
        describe: "select the card to the left",
        defaults: &[any("left")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "right",
        describe: "select the card to the right",
        defaults: &[any("right")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "up",
        describe: "select the card above",
        defaults: &[any("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "select the card below",
        defaults: &[any("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "select the first card",
        defaults: &[any("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "select the last card",
        defaults: &[any("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "next",
        describe: "select the next card",
        defaults: &[any("tab")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "open",
        describe: "go to the selected tab",
        defaults: &[any("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the overview",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// Find in the terminal. The defaults reproduce the keys it handled
/// before they were bindings.
pub const FIND: &[ContextAction] = &[
    ContextAction {
        name: "next",
        describe: "next match",
        defaults: &[with("enter", extra::LEGACY), with("f3", extra::LEGACY)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "prev",
        describe: "previous match",
        defaults: &[
            with("shift+enter", extra::LEGACY),
            with("shift+f3", extra::LEGACY),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "copy",
        describe: "copy the selected match (smart_ctrl_c)",
        defaults: &[
            typed("ctrl+shift+c", extra::LEGACY, "smart_ctrl_c"),
            typed("ctrl+c", extra::LEGACY, "smart_ctrl_c && selection"),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close find",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The restart dialog. The defaults reproduce the keys it handled
/// before they were bindings.
pub const DIALOG: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "the choice above",
        defaults: &[any("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "the choice below",
        defaults: &[any("down"), any("tab")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "the first choice",
        defaults: &[any("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "the last choice",
        defaults: &[any("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "activate",
        describe: "choose",
        defaults: &[any_when("enter", "!repeat"), any("space")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the dialog",
        defaults: &[any_when("escape", "!repeat")],
        tier: Tier::Normal,
    },
];

/// The session name prompt. The defaults reproduce the keys it handled
/// before they were bindings.
pub const PROMPT: &[ContextAction] = &[
    ContextAction {
        name: "submit",
        describe: "press the selected button",
        defaults: &[any("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "next_button",
        describe: "the next button",
        defaults: &[with("tab", extra::NOT_SHIFT), any("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "prev_button",
        describe: "the previous button",
        defaults: &[any("shift+tab"), any("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the prompt",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The restore-previous-session prompt. The defaults reproduce the keys it handled
/// before they were bindings.
pub const RESTORE: &[ContextAction] = &[
    ContextAction {
        name: "choose",
        describe: "answer with the selected button",
        defaults: &[any("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "toggle",
        describe: "switch the selected button",
        defaults: &[
            any("up"),
            any("down"),
            any("left"),
            any("right"),
            any("tab"),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "accept",
        describe: "restore",
        defaults: &[typed("r", extra::ANY, ""), typed("y", extra::ANY, "")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "decline",
        describe: "start fresh",
        defaults: &[typed("n", extra::ANY, "")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "start fresh and close the prompt",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The splash screen. The defaults reproduce the keys it handled
/// before they were bindings.
pub const SPLASH: &[ContextAction] = &[
    ContextAction {
        name: "dismiss",
        describe: "close the splash",
        defaults: &[any("enter"), any("escape")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "quit",
        describe: "quit",
        defaults: &[
            typed("q", extra::ANY, ""),
            typed("ctrl+c", extra::ANY, ""),
            typed("ctrl+d", extra::ANY, ""),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "topic_1",
        describe: "show what's new",
        defaults: &[typed("1", extra::ANY, "")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "topic_2",
        describe: "show the docs",
        defaults: &[typed("2", extra::ANY, "")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "topic_3",
        describe: "show the changelog",
        defaults: &[typed("3", extra::ANY, "")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "topic_4",
        describe: "start the walkthrough",
        defaults: &[typed("4", extra::ANY, "")],
        tier: Tier::Normal,
    },
];

/// The server card on a stopped pane. The defaults reproduce the keys it handled
/// before they were bindings.
pub const CARD: &[ContextAction] = &[ContextAction {
    name: "activate",
    describe: "start the server",
    defaults: &[any("enter")],
    tier: Tier::Normal,
}];

/// A pane whose session has ended. The defaults reproduce the keys it handled
/// before they were bindings.
pub const PLACEHOLDER: &[ContextAction] = &[ContextAction {
    name: "reopen",
    describe: "reopen the session",
    defaults: &[with("enter", extra::LEGACY)],
    tier: Tier::Normal,
}];

/// Text fields in overlays: queries, names and values. The defaults reproduce the keys it handled
/// before they were bindings.
pub const TEXT: &[ContextAction] = &[
    ContextAction {
        name: "delete_back",
        describe: "delete the character before the cursor",
        defaults: &[any("backspace")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "paste",
        describe: "paste into the field",
        defaults: &[
            typed("ctrl+v", extra::ANY, ""),
            typed("super+v", extra::ANY, ""),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "select_all",
        describe: "select the whole field",
        defaults: &[
            typed("ctrl+a", extra::ANY, ""),
            typed("super+a", extra::ANY, ""),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "caret_left",
        describe: "move the caret left",
        defaults: &[any("left")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "caret_right",
        describe: "move the caret right",
        defaults: &[any("right")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "line_start",
        describe: "move the caret to the start",
        defaults: &[any("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "line_end",
        describe: "move the caret to the end",
        defaults: &[any("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "delete_forward",
        describe: "delete the character after the caret",
        defaults: &[any("delete")],
        tier: Tier::Normal,
    },
];

/// The Transparency dialog. The defaults reproduce the keys it handled
/// before they were bindings.
pub const TRANSPARENCY: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "the control above",
        defaults: &[any("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "the control below",
        defaults: &[any("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "left",
        describe: "decrease the value",
        defaults: &[any("left")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "right",
        describe: "increase the value",
        defaults: &[any("right")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_up",
        describe: "a larger step up",
        defaults: &[any("pageup")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "page_down",
        describe: "a larger step down",
        defaults: &[any("pagedown")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "the first control",
        defaults: &[any("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "the last control",
        defaults: &[any("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "activate",
        describe: "apply",
        defaults: &[any("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the dialog",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The walkthrough caption. The defaults reproduce the keys it handled
/// before they were bindings.
pub const CAPTION: &[ContextAction] = &[ContextAction {
    name: "dismiss",
    describe: "hide the caption",
    defaults: &[any("escape")],
    tier: Tier::Normal,
}];

/// The Space rail and sidebar with keyboard focus. The defaults reproduce the keys it handled
/// before they were bindings.
pub const RAIL: &[ContextAction] = &[
    ContextAction {
        name: "prev",
        describe: "the previous Space",
        defaults: &[
            exact_when("left", "!rail_vertical"),
            exact_when("up", "rail_vertical"),
            exact("shift+tab"),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "next",
        describe: "the next Space",
        defaults: &[
            exact_when("right", "!rail_vertical"),
            exact_when("down", "rail_vertical"),
            exact("tab"),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "move_prev",
        describe: "move the Space earlier (space_reorder)",
        defaults: &[
            exact_when("shift+left", "!rail_vertical"),
            exact_when("shift+up", "rail_vertical"),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "move_next",
        describe: "move the Space later (space_reorder)",
        defaults: &[
            exact_when("shift+right", "!rail_vertical"),
            exact_when("shift+down", "rail_vertical"),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "first",
        describe: "the first Space",
        defaults: &[key("home")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "last",
        describe: "the last Space",
        defaults: &[key("end")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "open",
        describe: "open the Space, or commit a rename",
        defaults: &[key("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "rename",
        describe: "rename the Space",
        defaults: &[key("f2")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "delete",
        describe: "ask to delete the Space",
        defaults: &[key("delete")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "menu",
        describe: "open the Space's menu",
        defaults: &[exact("shift+f10"), key("contextmenu")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "cancel a rename, or return to the pane",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// Renaming a tab in place. The defaults reproduce the keys it handled
/// before they were bindings.
pub const RENAME: &[ContextAction] = &[
    ContextAction {
        name: "commit",
        describe: "keep the new name",
        defaults: &[key("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "keep the old name",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
];

/// The Settings panel. The defaults reproduce the keys it handled
/// before they were bindings. Key capture records raw keys and is not a
/// binding; Escape on its own always cancels it.
pub const SETTINGS: &[ContextAction] = &[
    ContextAction {
        name: "up",
        describe: "the row above, or back to the sections",
        defaults: &[any("up")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "down",
        describe: "the row below, or into the rows",
        defaults: &[any("down")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "left",
        describe: "the previous section, or step the value down",
        defaults: &[any("left")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "right",
        describe: "the next section, or step the value up",
        defaults: &[any("right")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "activate",
        describe: "change or open the row",
        defaults: &[with_when("enter", extra::NOT_SHIFT, "!repeat")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "edit",
        describe: "edit the row's value",
        defaults: &[any_when("shift+enter", "!repeat")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "back out one level, or close Settings",
        defaults: &[any_when("escape", "!repeat")],
        tier: Tier::Normal,
    },
];

/// A text field in the Space panel. The defaults reproduce the keys it
/// handled before they were bindings: select all and paste take Ctrl only.
pub const SPACE_FIELD: &[ContextAction] = &[
    ContextAction {
        name: "submit",
        describe: "save the field",
        defaults: &[any("enter")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cancel",
        describe: "close the field",
        defaults: &[any("escape")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "delete_back",
        describe: "delete the last character",
        defaults: &[any("backspace")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "select_all",
        describe: "select the whole field",
        defaults: &[typed("ctrl+a", extra::ANY, "")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "paste",
        describe: "paste into the field",
        defaults: &[typed("ctrl+v", extra::ANY, "")],
        tier: Tier::Normal,
    },
];

/// Pointer gestures: mouse buttons with modifiers. The defaults reproduce
/// the gestures the app handled before they were bindings.
pub const POINTER: &[ContextAction] = &[
    ContextAction {
        name: "take_mouse",
        describe: "the terminal takes the mouse (select, scroll) even when the program reads it; only the modifiers count",
        defaults: &[gesture("shift+click", extra::ANY, None)],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "open_link",
        describe: "open the link under the pointer",
        defaults: &[
            gesture("super+click", extra::ALT, Some(true)),
            gesture("ctrl+click", extra::ALT, Some(false)),
        ],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "pane_menu",
        describe: "open the pane's menu",
        defaults: &[gesture("right_click", extra::NOT_SHIFT, None)],
        tier: Tier::Normal,
    },
];

/// macOS application menu items that are not global actions.
pub const MACOS_MENU: &[ContextAction] = &[
    ContextAction {
        name: "undo",
        describe: "Edit > Undo",
        defaults: &[mac("super+z")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "redo",
        describe: "Edit > Redo",
        defaults: &[mac("super+shift+z")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "cut",
        describe: "Edit > Cut",
        defaults: &[mac("super+x")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "hide",
        describe: "Hide Prismattyc",
        defaults: &[mac("super+h")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "hide_others",
        describe: "Hide Others",
        defaults: &[mac("super+alt+h")],
        tier: Tier::Normal,
    },
    ContextAction {
        name: "minimize",
        describe: "Window > Minimize",
        defaults: &[mac("super+m")],
        tier: Tier::Normal,
    },
];

/// One live binding in a context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub action: &'static str,
    pub chord: Chord,
    pub match_by: MatchBy,
    pub when: When,
    /// Modifiers that may also be held when the chord does not name them.
    pub extra: Mods,
}

impl Binding {
    /// True when one key event could match both bindings: the same key,
    /// modifier needs that do not contradict, and conditions that are not
    /// mutually exclusive. Resolution would otherwise pick one silently.
    pub fn overlaps(&self, other: &Binding) -> bool {
        if self.chord.key != other.chord.key {
            return false;
        }
        // A named modifier must be held; an unnamed one must be absent
        // unless the binding tolerates it.
        let conflict = |a_named: bool, a_extra: bool, b_named: bool, b_extra: bool| {
            (a_named && !b_named && !b_extra) || (b_named && !a_named && !a_extra)
        };
        let (a, b) = (&self.chord, &other.chord);
        let (ax, bx) = (self.extra, other.extra);
        let mods_ok = !conflict(a.ctrl, ax.ctrl, b.ctrl, bx.ctrl)
            && !conflict(a.shift, ax.shift, b.shift, bx.shift)
            && !conflict(a.alt, ax.alt, b.alt, bx.alt)
            && !conflict(a.super_key, ax.super_key, b.super_key, bx.super_key);
        mods_ok && !self.when.excludes(other.when)
    }

    /// True when `mods` hold every modifier the chord names and no other
    /// the binding does not tolerate.
    pub fn modifiers_match(&self, mods: Mods) -> bool {
        let chord = self.chord;
        // (named by the chord, held now, tolerated when unnamed)
        [
            (chord.ctrl, mods.ctrl, self.extra.ctrl),
            (chord.shift, mods.shift, self.extra.shift),
            (chord.alt, mods.alt, self.extra.alt),
            (chord.super_key, mods.super_key, self.extra.super_key),
        ]
        .into_iter()
        .all(|(named, held, extra)| if named { held } else { !held || extra })
    }

    pub fn matches(&self, logical: &Logical, physical: Physical, mods: Mods, facts: Facts) -> bool {
        self.matches_in(logical, physical, mods, facts, false)
    }

    /// Like [`Binding::matches`]. With `literal_shift`, a character key the
    /// chord does not name Shift for, typed with a tolerated Shift held,
    /// must be that character (any case), not its shifted glyph: `1`
    /// matches `1` typed with Shift on layouts that need it, but not `!`.
    pub fn matches_in(
        &self,
        logical: &Logical,
        physical: Physical,
        mods: Mods,
        facts: Facts,
        literal_shift: bool,
    ) -> bool {
        let chord = self.chord;
        if literal_shift && mods.shift && !chord.shift && self.match_by == MatchBy::Character {
            if let (crate::KeySpec::Char(want), Logical::Character(text)) = (chord.key, logical) {
                let mut chars = text.chars();
                let literal = matches!((chars.next(), chars.next()),
                    (Some(got), None) if got.to_ascii_lowercase() == want);
                if !literal {
                    return false;
                }
            }
        }
        // An unnamed modifier stops the match unless the binding tolerates it.
        if (mods.ctrl && !chord.ctrl && !self.extra.ctrl)
            || (mods.shift && !chord.shift && !self.extra.shift)
            || (mods.alt && !chord.alt && !self.extra.alt)
            || (mods.super_key && !chord.super_key && !self.extra.super_key)
        {
            return false;
        }
        self.when.holds(facts) && chord.matches_by(logical, physical, mods, self.match_by, true)
    }
}

/// The bindings of every context, after config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextMaps {
    maps: BTreeMap<Context, Vec<Binding>>,
}

impl ContextMaps {
    /// Bindings in `context`, in table order.
    pub fn bindings(&self, context: Context) -> &[Binding] {
        self.maps.get(&context).map_or(&[], Vec::as_slice)
    }

    /// The first action in `context` whose binding matches the event.
    pub fn resolve(
        &self,
        context: Context,
        logical: &Logical,
        physical: Physical,
        mods: Mods,
        facts: Facts,
    ) -> Option<&'static str> {
        let literal_shift = context.is_overlay();
        self.bindings(context)
            .iter()
            .find(|binding| binding.matches_in(logical, physical, mods, facts, literal_shift))
            .map(|binding| binding.action)
    }

    /// True when the held modifiers satisfy some binding of `action`,
    /// whatever its key: for modifier gestures, where the key does not
    /// matter.
    pub fn modifiers_hold(&self, context: Context, action: &str, mods: Mods, facts: Facts) -> bool {
        self.chords(context, action)
            .into_iter()
            .any(|binding| binding.when.holds(facts) && binding.modifiers_match(mods))
    }

    /// Bindings of one action.
    pub fn chords(&self, context: Context, action: &str) -> Vec<&Binding> {
        self.bindings(context)
            .iter()
            .filter(|binding| binding.action == action)
            .collect()
    }
}

/// One chord in `[key_contexts]`: a string, or a table naming how it
/// matches, when it applies, and whether a reserved key is used on purpose.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ChordEntry {
    Text(String),
    Full {
        chord: String,
        #[serde(default, rename = "match")]
        match_by: Option<String>,
        #[serde(default)]
        when: Option<String>,
        #[serde(default)]
        confirm_reserved: Option<bool>,
        #[serde(default)]
        extra_modifiers: Option<ExtraModifiers>,
    },
}

/// `extra_modifiers`: `true` lets any modifier the chord does not name be
/// held too, `false` none, and a list (`["shift"]`) exactly those. Without
/// it, Super may be held too, as for every chord.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ExtraModifiers {
    All(bool),
    Named(Vec<String>),
}

/// One action's value in `[key_contexts.<context>]`: one chord or a list;
/// `[]` unbinds.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ContextValue {
    One(ChordEntry),
    Many(Vec<ChordEntry>),
}

impl ContextValue {
    fn entries(&self) -> Vec<&ChordEntry> {
        match self {
            ContextValue::One(entry) => vec![entry],
            ContextValue::Many(entries) => entries.iter().collect(),
        }
    }
}

/// `[key_contexts]`: context name, then action name, then chords.
pub type KeyContexts = BTreeMap<String, BTreeMap<String, ContextValue>>;

/// One `[[key_sends]]` entry: a chord that sends bytes to the program. Only a
/// person edits these; no bot scope may write them.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct KeySend {
    pub chord: String,
    pub bytes: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// The most bytes one `[[key_sends]]` entry may send.
pub const MAX_SEND_BYTES: usize = 16;

/// A validated `[[key_sends]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Send {
    pub chord: Chord,
    pub bytes: Vec<u8>,
}

fn parse_entry(
    context: Context,
    action: &str,
    entry: &ChordEntry,
) -> Result<(Binding, bool), String> {
    let where_ = format!("key_contexts.{context}.{action}");
    let static_name = context
        .action(action)
        .map(|a| a.name)
        .ok_or_else(|| format!("{where_}: unknown action {action:?} in context {context}"))?;
    let (binding, confirm) = parse_chord_entry(&where_, entry, context == Context::Pointer)?;
    Ok((
        Binding {
            action: static_name,
            ..binding
        },
        confirm,
    ))
}

/// Parse one chord entry into a binding with no action name yet, and
/// whether it confirms a reserved key. `pointer` says the context takes
/// mouse buttons rather than keys.
fn parse_chord_entry(
    where_: &str,
    entry: &ChordEntry,
    pointer: bool,
) -> Result<(Binding, bool), String> {
    let (text, match_by, when, confirm, extra) = match entry {
        ChordEntry::Text(text) => (text.as_str(), None, None, None, None),
        ChordEntry::Full {
            chord,
            match_by,
            when,
            confirm_reserved,
            extra_modifiers,
        } => (
            chord.as_str(),
            match_by.as_deref(),
            when.as_deref(),
            *confirm_reserved,
            extra_modifiers.as_ref(),
        ),
    };
    let chord = Chord::parse_any(text).map_err(|e| format!("{where_}: {e}"))?;
    if chord.is_mouse() != pointer {
        return Err(if chord.is_mouse() {
            format!("{where_}: {text:?} is a mouse button; bind it under [key_contexts.pointer]")
        } else {
            format!("{where_}: pointer gestures need a mouse button (click, right_click, middle_click), not {text:?}")
        });
    }
    let match_by = match match_by {
        None => MatchBy::Either,
        Some(name) => MatchBy::from_name(name).ok_or_else(|| {
            format!(
                "{where_}: match must be \"either\", \"character\" or \"position\", not {name:?}"
            )
        })?,
    };
    let extra = match extra {
        None => extra::LEGACY,
        Some(ExtraModifiers::All(true)) => extra::ANY,
        Some(ExtraModifiers::All(false)) => Mods::default(),
        Some(ExtraModifiers::Named(names)) => {
            let mut mods = Mods::default();
            for name in names {
                match name.as_str() {
                    "ctrl" => mods.ctrl = true,
                    "shift" => mods.shift = true,
                    "alt" => mods.alt = true,
                    "super" => mods.super_key = true,
                    other => return Err(unknown_modifier(where_, other)),
                }
            }
            mods
        }
    };
    let when = match when {
        None => When::ALWAYS,
        Some(text) => When::parse(text).map_err(|e| format!("{where_}: {e}"))?,
    };
    Ok((
        Binding {
            action: "",
            chord,
            match_by,
            when,
            extra,
        },
        confirm.unwrap_or(false),
    ))
}

/// Plug-in key contexts are named `plugin.<plug-in id>.<contribution>`.
/// The plug-in's manifest, not this crate, lists their actions, so
/// [`build`] leaves them to [`plugin_bindings`].
pub const PLUGIN_CONTEXT_PREFIX: &str = "plugin.";

/// The key context of one plug-in contribution.
pub fn plugin_context(plugin: &str, contribution: &str) -> String {
    format!("{PLUGIN_CONTEXT_PREFIX}{plugin}.{contribution}")
}

/// One binding of a plug-in action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginBinding {
    pub action: String,
    pub binding: Binding,
}

/// Build a plug-in context's bindings from its actions (name and default
/// chords, from the manifest) and the user's `[key_contexts."<context>"]`,
/// where an entry replaces that action's defaults and `[]` unbinds it. An
/// unknown action, a bad chord or two actions one key press could match
/// are refused.
pub fn plugin_bindings(
    user: Option<&KeyContexts>,
    context: &str,
    actions: &[(String, Vec<String>)],
) -> Result<Vec<PluginBinding>, String> {
    let configured = user.and_then(|user| user.get(context));
    if let Some(configured) = configured {
        for action in configured.keys() {
            if !actions.iter().any(|(name, _)| name == action) {
                return Err(format!("key_contexts.{context}: unknown action {action:?}"));
            }
        }
    }
    let mut bindings = Vec::new();
    for (action, defaults) in actions {
        let where_ = format!("key_contexts.{context}.{action}");
        let entries: Vec<ChordEntry> = match configured.and_then(|c| c.get(action)) {
            Some(value) => value.entries().into_iter().cloned().collect(),
            None => defaults.iter().cloned().map(ChordEntry::Text).collect(),
        };
        for entry in &entries {
            let (binding, _) = parse_chord_entry(&where_, entry, false)?;
            bindings.push(PluginBinding {
                action: action.clone(),
                binding,
            });
        }
    }
    for (i, a) in bindings.iter().enumerate() {
        if let Some(b) = bindings[i + 1..]
            .iter()
            .find(|b| b.action != a.action && a.binding.overlaps(&b.binding))
        {
            return Err(format!(
                "key_contexts.{context}: {} ({}) and {} ({}) can match the same key",
                a.action, a.binding.chord, b.action, b.binding.chord
            ));
        }
    }
    Ok(bindings)
}

/// The plug-in action a key event triggers, if any.
pub fn resolve_plugin<'a>(
    bindings: &'a [PluginBinding],
    logical: &Logical,
    physical: Physical,
    mods: Mods,
    facts: Facts,
) -> Option<&'a str> {
    bindings
        .iter()
        .find(|b| b.binding.matches(logical, physical, mods, facts))
        .map(|b| b.action.as_str())
}

/// The modifiers a typed character matches a plug-in chord with. Terminals
/// differ in whether they report Shift with the character it produced, so
/// the character decides: an uppercase letter is Shift plus that letter
/// (`shift+g`), and any other character is its own glyph without Shift (`?`,
/// `:`). Other modifiers are kept.
pub fn typed_character_mods(c: char, mods: Mods) -> Mods {
    let letter = c.is_uppercase() || c.is_lowercase();
    Mods {
        shift: letter && c.is_uppercase(),
        ..mods
    }
}

fn unknown_modifier(where_: &str, name: &str) -> String {
    format!("{where_}: extra_modifiers names ctrl, shift, alt or super, not {name:?}")
}

/// Build every context's bindings: defaults, then `[key_contexts]`, where an
/// entry replaces that action's defaults and `[]` unbinds it.
pub fn build(
    user: Option<&KeyContexts>,
    mac_platform: bool,
    macos_shortcuts: bool,
) -> Result<ContextMaps, String> {
    if let Some(user) = user {
        for (name, actions) in user {
            if name.starts_with(PLUGIN_CONTEXT_PREFIX) {
                continue;
            }
            let context = Context::from_name(name).ok_or_else(|| {
                let known: Vec<&str> = Context::ALL.iter().map(|c| c.name()).collect();
                format!(
                    "key_contexts: unknown context {name:?}; known: {}",
                    known.join(", ")
                )
            })?;
            for action in actions.keys() {
                if context.action(action).is_none() {
                    return Err(format!("key_contexts.{context}: unknown action {action:?}"));
                }
            }
        }
    }
    let mut maps = ContextMaps::default();
    for context in Context::ALL {
        let configured = user.and_then(|user| user.get(context.name()));
        let mut bindings = Vec::new();
        for action in context.actions() {
            match configured.and_then(|actions| actions.get(action.name)) {
                Some(value) => {
                    let mut always = false;
                    for entry in value.entries() {
                        let (binding, _) = parse_entry(context, action.name, entry)?;
                        always |= binding.when.holds_on_every_press();
                        bindings.push(binding);
                    }
                    if !always && context.keeps_one(action.name) {
                        return Err(format!(
                            "key_contexts.{context}.{}: needs a key with no condition (only \"!repeat\" is allowed), so the {} can always be closed",
                            action.name,
                            context.describe()
                        ));
                    }
                }
                None => {
                    for default in action.defaults {
                        if (default.mac_only && !mac_platform)
                            || (default.not_mac && mac_platform)
                            || (default.shortcuts && !macos_shortcuts)
                        {
                            continue;
                        }
                        bindings.push(Binding {
                            action: action.name,
                            chord: Chord::parse_any(default.chord)
                                .expect("context default chord parses"),
                            match_by: default.match_by,
                            when: When::parse_or_always(default.when),
                            extra: default.extra,
                        });
                    }
                }
            }
        }
        for (i, binding) in bindings.iter().enumerate() {
            if let Some(other) = bindings[i + 1..]
                .iter()
                .find(|other| other.action != binding.action && binding.overlaps(other))
            {
                let when = |w: When| {
                    if w.is_always() {
                        "always".to_string()
                    } else {
                        w.to_string()
                    }
                };
                return Err(format!(
                    "key_contexts.{context}: {} ({} when {}) and {} ({} when {}) can match the same key; \
                     make their conditions exclusive, so one needs a fact the other refuses",
                    binding.action,
                    binding.chord,
                    when(binding.when),
                    other.action,
                    other.chord,
                    when(other.when)
                ));
            }
        }
        maps.maps.insert(context, bindings);
    }
    Ok(maps)
}

/// Chords of terminal-tier context actions that a global binding may only
/// take with `confirm_reserved = true`.
pub fn reserved_terminal_chords(maps: &ContextMaps) -> Vec<(Chord, &'static str)> {
    let mut out = Vec::new();
    for action in TERMINAL
        .iter()
        .filter(|action| action.tier == Tier::Terminal)
    {
        for binding in maps.chords(Context::Terminal, action.name) {
            out.push((binding.chord, action.describe));
        }
    }
    out
}

/// Validate `[[key_sends]]`.
pub fn sends(entries: Option<&[KeySend]>) -> Result<Vec<Send>, String> {
    let mut out: Vec<Send> = Vec::new();
    for (index, entry) in entries.unwrap_or_default().iter().enumerate() {
        let where_ = format!("key_sends[{index}]");
        let chord = Chord::parse(&entry.chord).map_err(|e| format!("{where_}: {e}"))?;
        let bytes = entry.bytes.as_bytes().to_vec();
        if bytes.is_empty() || bytes.len() > MAX_SEND_BYTES {
            return Err(format!(
                "{where_}: bytes must be 1 to {MAX_SEND_BYTES} bytes, not {}",
                bytes.len()
            ));
        }
        if out.iter().any(|send| send.chord == chord) {
            return Err(format!("{where_}: {chord} is already a key send"));
        }
        out.push(Send { chord, bytes });
    }
    Ok(out)
}

impl When {
    pub(crate) fn parse_or_always(text: &str) -> When {
        if text.is_empty() {
            When::ALWAYS
        } else {
            When::parse(text).expect("default condition parses")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Code, KeyMap, KeyName, KeySpec, KeysValue};

    fn ch(text: &str) -> Logical {
        Logical::Character(text.into())
    }

    fn ctrl() -> Mods {
        Mods {
            ctrl: true,
            ..Mods::default()
        }
    }

    fn contexts(context: &str, action: &str, value: ContextValue) -> KeyContexts {
        let mut map = KeyContexts::new();
        map.insert(
            context.into(),
            [(action.to_string(), value)].into_iter().collect(),
        );
        map
    }

    #[test]
    fn conditions_parse_print_and_hold() {
        let when = When::parse("selection && !guest_alt_screen").unwrap();
        // Printed in the closed set's order, so it round-trips.
        assert_eq!(when.to_string(), "!guest_alt_screen && selection");
        assert_eq!(When::parse(&when.to_string()).unwrap(), when);
        let facts = Facts::default().with(Fact::Selection, true);
        assert!(when.holds(facts));
        assert!(!when.holds(facts.with(Fact::GuestAltScreen, true)));
        assert!(!when.holds(Facts::default()));
        assert!(When::ALWAYS.holds(Facts::default()));
        let err = When::parse("selection && cursor_blink").unwrap_err();
        assert!(
            err.contains("unknown condition") && err.contains("keyboard_select"),
            "{err}"
        );
        assert!(When::parse("selection &&").is_err());
    }

    #[test]
    fn terminal_defaults_resolve_only_when_their_conditions_hold() {
        let map = KeyMap::default();
        let copy_facts = Facts::default()
            .with(Fact::Selection, true)
            .with(Fact::SmartCtrlC, true);
        let resolve = |logical: &Logical, mods: Mods, facts: Facts| {
            map.context_action(
                Context::Terminal,
                logical,
                Physical::Unidentified,
                mods,
                facts,
            )
        };
        assert_eq!(
            resolve(&ch("c"), ctrl(), copy_facts),
            Some("copy_selection")
        );
        assert_eq!(
            resolve(&ch("c"), ctrl(), Facts::default()),
            None,
            "no selection: interrupt"
        );
        assert_eq!(
            resolve(
                &ch("c"),
                ctrl(),
                copy_facts.with(Fact::GuestAltScreen, true)
            ),
            None,
            "full-screen programs keep Ctrl+C"
        );
        assert_eq!(resolve(&ch("/"), Mods::default(), Facts::default()), None);
        assert_eq!(
            resolve(
                &ch("/"),
                Mods::default(),
                Facts::default().with(Fact::ScrolledBack, true)
            ),
            Some("find_slash")
        );
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        let left = Logical::Named(KeyName::ArrowLeft);
        assert_eq!(resolve(&left, shift, Facts::default()), Some("extend_left"));
        assert_eq!(
            resolve(
                &left,
                Mods {
                    ctrl: true,
                    ..shift
                },
                Facts::default()
            ),
            Some("extend_left"),
            "extra modifiers still extend, as before"
        );
        assert_eq!(resolve(&left, Mods::default(), Facts::default()), None);
        assert_eq!(
            resolve(
                &left,
                Mods::default(),
                Facts::default().with(Fact::KeyboardSelect, true)
            ),
            Some("extend_left")
        );
        let alt_facts = Facts::default().with(Fact::GuestAltScreen, true);
        assert_eq!(
            resolve(&left, shift, alt_facts),
            None,
            "Shift+arrow goes to vim"
        );
        assert_eq!(
            resolve(
                &left,
                Mods {
                    super_key: true,
                    ..shift
                },
                alt_facts.with(Fact::SuperHeld, true)
            ),
            Some("extend_left")
        );
    }

    #[test]
    fn matching_by_character_position_or_either() {
        // AZERTY: the key in the US "q" position types "a".
        let logical = ch("a");
        let physical = Physical::Code(Code::KeyQ);
        let chord = Chord::parse("ctrl+a").unwrap();
        assert!(chord.matches_by(&logical, physical, ctrl(), MatchBy::Character, false));
        assert!(!chord.matches_by(&logical, physical, ctrl(), MatchBy::Position, false));
        assert!(chord.matches_by(&logical, physical, ctrl(), MatchBy::Either, false));
        let q = Chord::parse("ctrl+q").unwrap();
        assert!(q.matches_by(&logical, physical, ctrl(), MatchBy::Position, false));
        assert!(!q.matches_by(&logical, physical, ctrl(), MatchBy::Character, false));
        let with_alt = Mods {
            alt: true,
            ..ctrl()
        };
        assert!(!chord.matches_by(&logical, physical, with_alt, MatchBy::Character, false));
        assert!(chord.matches_by(&logical, physical, with_alt, MatchBy::Character, true));
    }

    #[test]
    fn user_entries_replace_defaults_unbind_and_name_errors() {
        let custom = contexts(
            "terminal",
            "find_slash",
            ContextValue::One(ChordEntry::Full {
                chord: "n".into(),
                match_by: Some("character".into()),
                when: Some("scrolled_back".into()),
                confirm_reserved: None,
                extra_modifiers: None,
            }),
        );
        let map = KeyMap::from_config_full(None, Some(&custom), None, false, false).unwrap();
        let back = Facts::default().with(Fact::ScrolledBack, true);
        let resolve = |logical: &Logical| {
            map.context_action(
                Context::Terminal,
                logical,
                Physical::Unidentified,
                Mods::default(),
                back,
            )
        };
        assert_eq!(resolve(&ch("n")), Some("find_slash"));
        assert_eq!(resolve(&ch("/")), None, "the entry replaced the default");

        let unbound = contexts("terminal", "find_slash", ContextValue::Many(vec![]));
        let map = KeyMap::from_config_full(None, Some(&unbound), None, false, false).unwrap();
        assert!(map
            .contexts()
            .chords(Context::Terminal, "find_slash")
            .is_empty());

        let bad_context = contexts("studio", "next", ContextValue::Many(vec![]));
        let err =
            KeyMap::from_config_full(None, Some(&bad_context), None, false, false).unwrap_err();
        assert!(
            err.contains("unknown context") && err.contains("terminal"),
            "{err}"
        );
        let bad_action = contexts("terminal", "teleport", ContextValue::Many(vec![]));
        let err =
            KeyMap::from_config_full(None, Some(&bad_action), None, false, false).unwrap_err();
        assert!(
            err.contains("unknown action") && err.contains("teleport"),
            "{err}"
        );
        let bad_match = contexts(
            "terminal",
            "mark",
            ContextValue::One(ChordEntry::Full {
                chord: "ctrl+m".into(),
                match_by: Some("shape".into()),
                when: None,
                confirm_reserved: None,
                extra_modifiers: None,
            }),
        );
        let err = KeyMap::from_config_full(None, Some(&bad_match), None, false, false).unwrap_err();
        assert!(err.contains("match must be"), "{err}");
    }

    fn chord_event(chord: Chord) -> (Logical, Mods) {
        let logical = match chord.key {
            KeySpec::Char(c) => Logical::Character(c.to_string()),
            KeySpec::Named(name) => Logical::Named(name),
        };
        let mods = Mods {
            ctrl: chord.ctrl,
            shift: chord.shift,
            alt: chord.alt,
            super_key: chord.super_key,
        };
        (logical, mods)
    }

    /// The key event a chord describes, with facts that satisfy `when`.
    fn event_for(binding: &Binding) -> (Logical, Physical, Mods, Facts) {
        let (logical, mods) = chord_event(binding.chord);
        (
            logical,
            Physical::Unidentified,
            mods,
            binding.when.example(),
        )
    }

    #[test]
    fn every_default_key_reaches_its_action_in_every_context() {
        for mac in [false, true] {
            let maps = build(None, mac, mac).unwrap();
            for context in Context::ALL {
                let bindings = maps.bindings(context);
                for action in context.actions() {
                    let any_mac_only = action.defaults.iter().any(|d| d.mac_only);
                    if action.defaults.is_empty() || (any_mac_only && !mac) {
                        continue;
                    }
                    let mine: Vec<&Binding> = bindings
                        .iter()
                        .filter(|b| b.action == action.name)
                        .collect();
                    assert!(
                        !mine.is_empty(),
                        "{context}.{} has its defaults",
                        action.name
                    );
                    for binding in mine {
                        let (logical, physical, mods, facts) = event_for(binding);
                        assert_eq!(
                            maps.resolve(context, &logical, physical, mods, facts),
                            Some(action.name),
                            "{context}: {} reaches {}",
                            binding.chord,
                            action.name
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_context_action_can_replace_its_default_chords() {
        for mac in [false, true] {
            let defaults = KeyMap::from_config_with_platform(None, mac, mac).unwrap();
            for context in Context::ALL {
                let replacement = if context == Context::Pointer {
                    "alt+middle_click"
                } else {
                    "ctrl+alt+f24"
                };
                let (key, mods) = chord_event(Chord::parse_any(replacement).unwrap());
                let resolve = |map: &KeyMap, key: &Logical, mods, facts| {
                    map.context_action(context, key, Physical::Unidentified, mods, facts)
                };
                let facts = Facts::default();
                assert_eq!(resolve(&defaults, &key, mods, facts), None, "{context}");
                for action in context.actions() {
                    let name = action.name;
                    let config = contexts(
                        context.name(),
                        name,
                        ContextValue::One(ChordEntry::Text(replacement.into())),
                    );
                    let remapped = KeyMap::from_config_full(None, Some(&config), None, mac, mac)
                        .unwrap_or_else(|error| panic!("{context}.{name} (macOS: {mac}): {error}"));
                    assert_eq!(
                        resolve(&remapped, &key, mods, facts),
                        Some(name),
                        "{context}.{name} (macOS: {mac}): {replacement} did not fire"
                    );
                    for binding in defaults.contexts().chords(context, name) {
                        let (key, _, old_mods, facts) = event_for(binding);
                        assert_ne!(
                            resolve(&remapped, &key, old_mods, facts),
                            Some(name),
                            "{context}.{name} (macOS: {mac}): {} still fires",
                            binding.chord
                        );
                        if context == Context::Pointer && name == "take_mouse" {
                            assert!(remapped.context_modifiers_hold(context, name, mods, facts));
                            assert!(
                                !remapped.context_modifiers_hold(context, name, old_mods, facts)
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_global_action_can_replace_its_default_chords() {
        let replacement = "ctrl+alt+f24";
        let (key, mods) = chord_event(Chord::parse(replacement).unwrap());
        let resolve = |map: &KeyMap, key: &Logical, mods| {
            map.action_for_key(key, Physical::Unidentified, mods)
        };
        for mac in [false, true] {
            let defaults = KeyMap::from_config_with_platform(None, mac, mac).unwrap();
            assert_eq!(resolve(&defaults, &key, mods), None);
            for action in Action::all() {
                let config = BTreeMap::from([(action.name(), KeysValue::One(replacement.into()))]);
                let remapped = KeyMap::from_config_with_platform(Some(&config), mac, mac)
                    .unwrap_or_else(|error| panic!("{} (macOS: {mac}): {error}", action.name()));
                assert_eq!(resolve(&remapped, &key, mods), Some(action));
                for chord in defaults.chords(action) {
                    let (key, mods) = chord_event(chord);
                    assert_ne!(
                        resolve(&remapped, &key, mods),
                        Some(action),
                        "{} (macOS: {mac}): {chord} still fires",
                        action.name()
                    );
                }
            }
        }
    }

    #[test]
    fn overlay_keys_ignore_exactly_the_modifiers_they_always_ignored() {
        let maps = build(None, false, false).unwrap();
        let resolve = |context: Context, key: crate::KeyName, mods: Mods| {
            maps.resolve(
                context,
                &Logical::Named(key),
                Physical::Unidentified,
                mods,
                Facts::default(),
            )
        };
        let shift = Mods {
            shift: true,
            ..Mods::NONE
        };
        let ctrl = Mods {
            ctrl: true,
            ..Mods::NONE
        };
        let cmd = Mods {
            super_key: true,
            ..Mods::NONE
        };
        let up = crate::KeyName::ArrowUp;
        // The palette moved with Shift held, but not with Ctrl or Super.
        assert_eq!(resolve(Context::Palette, up, shift), Some("up"));
        assert_eq!(resolve(Context::Palette, up, ctrl), None);
        assert_eq!(resolve(Context::Palette, up, cmd), None);
        // The theme picker ignored every modifier.
        assert_eq!(resolve(Context::ThemePicker, up, ctrl), Some("up"));
        // Escape closed every overlay whatever was held.
        let all = extra::ANY;
        for context in Context::ALL
            .into_iter()
            .filter(|c| c.action("cancel").is_some())
        {
            assert_eq!(
                resolve(context, crate::KeyName::Escape, all),
                Some("cancel"),
                "{context}"
            );
        }
        // Find: Shift turns Enter into the previous match; Ctrl does nothing.
        let enter = crate::KeyName::Enter;
        assert_eq!(resolve(Context::Find, enter, Mods::NONE), Some("next"));
        assert_eq!(resolve(Context::Find, enter, shift), Some("prev"));
        assert_eq!(resolve(Context::Find, enter, ctrl), None);
        // The session prompt: Tab moves on, Shift+Tab moves back.
        let tab = crate::KeyName::Tab;
        assert_eq!(resolve(Context::Prompt, tab, ctrl), Some("next_button"));
        assert_eq!(resolve(Context::Prompt, tab, shift), Some("prev_button"));
        // The placeholder pane reopened on Enter with Super, not with Shift.
        assert_eq!(resolve(Context::Placeholder, enter, cmd), Some("reopen"));
        assert_eq!(resolve(Context::Placeholder, enter, shift), None);
    }

    #[test]
    fn defaults_keep_held_keys_digit_shift_and_dialog_behaviour() {
        let maps = build(None, false, false).unwrap();
        let named = |context, key, mods, facts| {
            maps.resolve(
                context,
                &Logical::Named(key),
                Physical::Unidentified,
                mods,
                facts,
            )
        };
        let typed = |context, text: &str, mods, facts| {
            maps.resolve(
                context,
                &Logical::Character(text.into()),
                Physical::Unidentified,
                mods,
                facts,
            )
        };
        let none = Facts::default();
        let held = Facts::default().with(Fact::Repeat, true);
        let shift = Mods {
            shift: true,
            ..Mods::NONE
        };
        let ctrl = Mods {
            ctrl: true,
            ..Mods::NONE
        };
        use crate::KeyName::{ArrowRight, Enter, Escape, Space, Tab};
        // A held Enter or Escape does nothing in the restart dialog and the
        // session prompt; a held Space still chooses.
        assert_eq!(
            named(Context::Dialog, Enter, Mods::NONE, none),
            Some("activate")
        );
        assert_eq!(named(Context::Dialog, Enter, Mods::NONE, held), None);
        assert_eq!(named(Context::Dialog, Escape, Mods::NONE, held), None);
        assert_eq!(
            named(Context::Dialog, Space, Mods::NONE, held),
            Some("activate")
        );
        // The session prompt ignores a held submit in its handler.
        assert_eq!(
            named(Context::Prompt, Enter, Mods::NONE, held),
            Some("submit")
        );
        assert_eq!(named(Context::ThemePicker, Enter, Mods::NONE, held), None);
        // The Transparency dialog: Tab and Space are not keys of its own.
        assert_eq!(named(Context::Transparency, Tab, Mods::NONE, none), None);
        assert_eq!(named(Context::Transparency, Space, Mods::NONE, none), None);
        assert_eq!(
            named(Context::Transparency, Enter, Mods::NONE, none),
            Some("activate")
        );
        // Splash digits: 1 typed with Shift (layouts that need it) opens the
        // topic; Shift+1 typing ! does not.
        assert_eq!(typed(Context::Splash, "1", shift, none), Some("topic_1"));
        assert_eq!(typed(Context::Splash, "!", shift, none), None);
        assert_eq!(typed(Context::Splash, "Q", shift, none), Some("quit"));
        // The palette waiting for a digit: Right is not a chip key, but
        // Ctrl+Right still is.
        let waiting = Facts::default().with(Fact::FamilyCollapsed, true);
        assert_eq!(
            named(Context::Palette, ArrowRight, Mods::NONE, waiting),
            None
        );
        assert_eq!(
            named(Context::Palette, ArrowRight, ctrl, waiting),
            Some("filter_next")
        );
        // Text fields: Backspace with any modifier, paste and select all.
        assert_eq!(
            named(Context::Text, crate::KeyName::Backspace, ctrl, none),
            Some("delete_back")
        );
        assert_eq!(typed(Context::Text, "v", ctrl, none), Some("paste"));
        assert_eq!(typed(Context::Text, "a", ctrl, none), Some("select_all"));
        // The walkthrough caption hides on Escape, with any modifier.
        assert_eq!(named(Context::Caption, Escape, ctrl, none), Some("dismiss"));
    }

    #[test]
    fn conditions_take_alternatives_and_global_keys_honour_them() {
        let either = When::parse("!guest_alt_screen || super_held").unwrap();
        let guest = Facts::default().with(Fact::GuestAltScreen, true);
        assert!(either.holds(Facts::default()));
        assert!(!either.holds(guest));
        assert!(either.holds(guest.with(Fact::SuperHeld, true)));
        assert_eq!(either.to_string(), "!guest_alt_screen || super_held");
        // Exclusive only when every pair of alternatives is.
        assert!(!either.excludes(When::parse("guest_alt_screen").unwrap()));
        assert!(When::parse("selection || scrolled_back")
            .unwrap()
            .excludes(When::parse("!selection && !scrolled_back").unwrap()));
        assert!(
            When::parse("selection || selection || selection || selection || selection").is_err()
        );

        // Copy's default chord gives way inside a full-screen program unless
        // Super is held; an entry with its own condition replaces that.
        let copy_key = |map: &KeyMap, mods: Mods, facts| {
            map.action_for_key_with(
                &Logical::Character("C".into()),
                Physical::Unidentified,
                mods,
                facts,
            )
        };
        let ctrl_shift = Mods {
            ctrl: true,
            shift: true,
            ..Mods::NONE
        };
        let held_super = Mods {
            super_key: true,
            ..ctrl_shift
        };
        let defaults = KeyMap::from_config_full(None, None, None, false, false).unwrap();
        assert_eq!(
            copy_key(&defaults, ctrl_shift, Facts::default()),
            Some(crate::Action::Copy)
        );
        assert_eq!(copy_key(&defaults, ctrl_shift, guest), None);
        assert_eq!(
            copy_key(&defaults, held_super, guest.with(Fact::SuperHeld, true)),
            Some(crate::Action::Copy)
        );
        assert!(!defaults.action_allowed(crate::Action::Copy, guest));
        let mut keys = BTreeMap::new();
        keys.insert(
            "copy".to_string(),
            KeysValue::Table(ChordEntry::Full {
                chord: "ctrl+shift+c".into(),
                match_by: None,
                when: Some("selection".into()),
                confirm_reserved: None,
                extra_modifiers: None,
            }),
        );
        let own = KeyMap::from_config_full(Some(&keys), None, None, false, false).unwrap();
        let selected = guest.with(Fact::Selection, true);
        assert_eq!(
            copy_key(&own, ctrl_shift, selected),
            Some(crate::Action::Copy)
        );
        assert_eq!(copy_key(&own, ctrl_shift, Facts::default()), None);
    }

    #[test]
    fn rail_settings_rename_and_field_defaults_keep_their_keys() {
        let maps = build(None, false, false).unwrap();
        let named = |context, key, mods, facts| {
            maps.resolve(
                context,
                &Logical::Named(key),
                Physical::Unidentified,
                mods,
                facts,
            )
        };
        let typed = |context, text: &str, mods| {
            maps.resolve(
                context,
                &Logical::Character(text.into()),
                Physical::Unidentified,
                mods,
                Facts::default(),
            )
        };
        use crate::KeyName::{
            ArrowLeft, ArrowUp, ContextMenu, Delete, Enter, Escape, Home, Tab, F10, F2,
        };
        let none = Facts::default();
        let vertical = none.with(Fact::RailVertical, true);
        let held = none.with(Fact::Repeat, true);
        let m = |ctrl, shift, alt, super_key| Mods {
            ctrl,
            shift,
            alt,
            super_key,
        };
        let plain = Mods::NONE;
        let shift = m(false, true, false, false);
        let ctrl = m(true, false, false, false);
        let cmd = m(false, false, false, true);
        // The rail: arrows follow its orientation, Shift moves the Space,
        // Ctrl, Alt or Super leave it (no binding), Escape always cancels.
        assert_eq!(named(Context::Rail, ArrowLeft, plain, none), Some("prev"));
        assert_eq!(named(Context::Rail, ArrowLeft, plain, vertical), None);
        assert_eq!(named(Context::Rail, ArrowUp, plain, vertical), Some("prev"));
        assert_eq!(
            named(Context::Rail, ArrowLeft, shift, none),
            Some("move_prev")
        );
        assert_eq!(named(Context::Rail, ArrowLeft, ctrl, none), None);
        assert_eq!(named(Context::Rail, Tab, shift, none), Some("prev"));
        assert_eq!(named(Context::Rail, Enter, shift, none), Some("open"));
        assert_eq!(named(Context::Rail, Enter, cmd, none), None);
        assert_eq!(named(Context::Rail, F10, shift, none), Some("menu"));
        assert_eq!(named(Context::Rail, F10, plain, none), None);
        assert_eq!(named(Context::Rail, ContextMenu, plain, none), Some("menu"));
        assert_eq!(named(Context::Rail, F2, shift, none), Some("rename"));
        assert_eq!(named(Context::Rail, Escape, ctrl, none), Some("cancel"));
        // Tab rename.
        assert_eq!(named(Context::Rename, Enter, shift, none), Some("commit"));
        assert_eq!(named(Context::Rename, Enter, ctrl, none), None);
        // Settings: Enter changes, Shift+Enter edits; held Enter or Escape
        // do nothing; arrows ignore modifiers.
        assert_eq!(
            named(Context::Settings, Enter, ctrl, none),
            Some("activate")
        );
        assert_eq!(named(Context::Settings, Enter, shift, none), Some("edit"));
        assert_eq!(named(Context::Settings, Enter, plain, held), None);
        assert_eq!(named(Context::Settings, Escape, plain, held), None);
        assert_eq!(named(Context::Settings, ArrowUp, cmd, none), Some("up"));
        // Text fields: caret keys ignore modifiers.
        assert_eq!(named(Context::Text, Home, shift, none), Some("line_start"));
        assert_eq!(
            named(Context::Text, Delete, ctrl, none),
            Some("delete_forward")
        );
        // The Space panel field: select all and paste on Ctrl, not Command.
        assert_eq!(typed(Context::SpaceField, "a", ctrl), Some("select_all"));
        assert_eq!(typed(Context::SpaceField, "a", cmd), None);
        assert_eq!(typed(Context::SpaceField, "v", ctrl), Some("paste"));
        assert_eq!(
            named(Context::SpaceField, Enter, ctrl, none),
            Some("submit")
        );
    }

    #[test]
    fn pointer_gestures_keep_their_modifiers_and_mouse_chords_stay_there() {
        let gesture = |maps: &ContextMaps, button, mods| {
            maps.resolve(
                Context::Pointer,
                &Logical::Named(button),
                Physical::Unidentified,
                mods,
                Facts::default(),
            )
        };
        let m = |ctrl, shift, alt, super_key| Mods {
            ctrl,
            shift,
            alt,
            super_key,
        };
        use crate::KeyName::{MouseLeft, MouseRight};
        for mac in [false, true] {
            let maps = build(None, mac, false).unwrap();
            // Shift with anything takes the mouse from the program.
            assert_eq!(
                gesture(&maps, MouseLeft, m(true, true, false, false)),
                Some("take_mouse")
            );
            // Right-click opens the pane menu unless Shift is held.
            assert_eq!(
                gesture(&maps, MouseRight, m(true, false, true, true)),
                Some("pane_menu")
            );
            assert_eq!(
                gesture(&maps, MouseRight, m(false, true, false, false)),
                None
            );
            // Links: Cmd on macOS, Ctrl elsewhere; Alt may join; Shift never.
            let (open, other) = if mac {
                (m(false, false, true, true), m(true, false, false, false))
            } else {
                (m(true, false, true, false), m(false, false, false, true))
            };
            assert_eq!(
                gesture(&maps, MouseLeft, open),
                Some("open_link"),
                "mac {mac}"
            );
            assert_eq!(gesture(&maps, MouseLeft, other), None, "mac {mac}");
            assert_eq!(gesture(&maps, MouseLeft, Mods::NONE), None);
        }
        // Mouse chords belong to [key_contexts.pointer] only, and pointer
        // gestures need a mouse button.
        let one = |context: &str, action: &str, chord: &str| {
            let mut map = KeyContexts::new();
            map.insert(
                context.into(),
                [(
                    action.to_string(),
                    ContextValue::One(ChordEntry::Text(chord.into())),
                )]
                .into_iter()
                .collect(),
            );
            KeyMap::from_config_full(None, Some(&map), None, false, false)
        };
        assert!(one("pointer", "open_link", "alt+click").is_ok());
        assert!(one("pointer", "open_link", "ctrl+o")
            .unwrap_err()
            .contains("mouse button"));
        assert!(one("palette", "down", "click")
            .unwrap_err()
            .contains("pointer"));
        let mut keys = BTreeMap::new();
        keys.insert("zoom_pane".to_string(), KeysValue::One("ctrl+click".into()));
        let err = KeyMap::from_config_full(Some(&keys), None, None, false, false).unwrap_err();
        assert!(err.contains("mouse button"), "{err}");
    }

    #[test]
    fn plugin_contexts_bind_manifest_defaults_and_user_overrides() {
        let context = plugin_context("org.example.monitor", "main");
        assert_eq!(context, "plugin.org.example.monitor.main");
        let actions = vec![
            (
                "refresh".to_string(),
                vec!["r".to_string(), "f5".to_string()],
            ),
            ("remove".to_string(), vec!["x".to_string()]),
        ];
        let key = |text: &str| Logical::Character(text.into());
        let press = |bindings: &[PluginBinding], logical: Logical| {
            resolve_plugin(
                bindings,
                &logical,
                Physical::Unidentified,
                Mods::NONE,
                Facts::default(),
            )
            .map(str::to_string)
        };
        // Defaults come from the manifest.
        let defaults = plugin_bindings(None, &context, &actions).unwrap();
        assert_eq!(press(&defaults, key("r")).as_deref(), Some("refresh"));
        assert_eq!(
            press(&defaults, Logical::Named(crate::KeyName::F5)).as_deref(),
            Some("refresh")
        );
        assert_eq!(press(&defaults, key("x")).as_deref(), Some("remove"));
        assert_eq!(press(&defaults, key("q")), None);
        // The user's entry replaces an action's defaults; [] unbinds it.
        let mut user = KeyContexts::new();
        user.insert(
            context.clone(),
            [
                (
                    "refresh".to_string(),
                    ContextValue::One(ChordEntry::Text("ctrl+r".into())),
                ),
                ("remove".to_string(), ContextValue::Many(vec![])),
            ]
            .into_iter()
            .collect(),
        );
        let moved = plugin_bindings(Some(&user), &context, &actions).unwrap();
        assert_eq!(press(&moved, key("r")), None);
        assert_eq!(
            resolve_plugin(
                &moved,
                &key("r"),
                Physical::Unidentified,
                Mods {
                    ctrl: true,
                    ..Mods::NONE
                },
                Facts::default()
            ),
            Some("refresh")
        );
        assert_eq!(press(&moved, key("x")), None);
        // Unknown actions and overlaps are refused.
        user.get_mut(&context).unwrap().insert(
            "teleport".into(),
            ContextValue::One(ChordEntry::Text("t".into())),
        );
        assert!(plugin_bindings(Some(&user), &context, &actions)
            .unwrap_err()
            .contains("teleport"));
        let clash = vec![
            ("a".to_string(), vec!["k".to_string()]),
            ("b".to_string(), vec!["k".to_string()]),
        ];
        assert!(plugin_bindings(None, &context, &clash)
            .unwrap_err()
            .contains("same key"));
        // The app's keymap leaves plug-in contexts to the plug-in's manifest.
        let mut config = KeyContexts::new();
        config.insert(context.clone(), BTreeMap::new());
        assert!(KeyMap::from_config_full(None, Some(&config), None, false, false).is_ok());
    }

    #[test]
    fn an_overlay_cancel_cannot_be_unbound() {
        let mut map = KeyContexts::new();
        map.insert(
            "palette".into(),
            [("cancel".to_string(), ContextValue::Many(vec![]))]
                .into_iter()
                .collect(),
        );
        let err = KeyMap::from_config_full(None, Some(&map), None, false, false).unwrap_err();
        assert!(
            err.contains("palette.cancel") && err.contains("always be closed"),
            "{err}"
        );
        // A cancel that only works under a condition is refused too; one
        // that only skips held keys is fine.
        let conditional = |when: &str| {
            let mut map = KeyContexts::new();
            map.insert(
                "menu".into(),
                [(
                    "cancel".to_string(),
                    ContextValue::One(ChordEntry::Full {
                        chord: "escape".into(),
                        match_by: None,
                        when: Some(when.into()),
                        confirm_reserved: None,
                        extra_modifiers: None,
                    }),
                )]
                .into_iter()
                .collect(),
            );
            KeyMap::from_config_full(None, Some(&map), None, false, false)
        };
        let err = conditional("guest_alt_screen").unwrap_err();
        assert!(
            err.contains("menu.cancel") && err.contains("no condition"),
            "{err}"
        );
        assert!(conditional("guest_alt_screen || selection").is_err());
        assert!(conditional("!repeat").is_ok());
        assert!(conditional("guest_alt_screen || !repeat").is_ok());
        // Every default cancel meets the same rule.
        let defaults = build(None, true, true).unwrap();
        for context in Context::ALL.into_iter().filter(|c| c.keeps_one("cancel")) {
            if context.action("cancel").is_some() {
                assert!(
                    defaults
                        .chords(context, "cancel")
                        .iter()
                        .any(|binding| binding.when.holds_on_every_press()),
                    "{context}"
                );
            }
        }
        // Moving it to another key is fine.
        map.get_mut("palette").unwrap().insert(
            "cancel".into(),
            ContextValue::One(ChordEntry::Text("ctrl+alt+q".into())),
        );
        let keymap = KeyMap::from_config_full(None, Some(&map), None, false, false).unwrap();
        assert_eq!(
            keymap.contexts().chords(Context::Palette, "cancel").len(),
            1
        );
    }

    #[test]
    fn extra_modifiers_take_true_false_or_a_list() {
        let entry = |extra: ExtraModifiers| ChordEntry::Full {
            chord: "down".into(),
            match_by: None,
            when: None,
            confirm_reserved: None,
            extra_modifiers: Some(extra),
        };
        let parse =
            |extra| parse_entry(Context::Palette, "down", &entry(extra)).map(|(b, _)| b.extra);
        assert_eq!(parse(ExtraModifiers::All(true)).unwrap(), extra::ANY);
        assert_eq!(parse(ExtraModifiers::All(false)).unwrap(), Mods::NONE);
        assert_eq!(
            parse(ExtraModifiers::Named(vec!["shift".into()])).unwrap(),
            extra::SHIFT
        );
        let err = parse(ExtraModifiers::Named(vec!["hyper".into()])).unwrap_err();
        assert!(err.contains("hyper"), "{err}");
        // Without the option, Super may be held, as for every chord.
        let plain = parse_entry(Context::Palette, "down", &ChordEntry::Text("down".into()))
            .unwrap()
            .0;
        assert_eq!(plain.extra, extra::LEGACY);
    }

    #[test]
    fn overlapping_bindings_for_different_actions_are_refused() {
        let full = |chord: &str, when: Option<&str>, extra: bool| ChordEntry::Full {
            chord: chord.into(),
            match_by: None,
            when: when.map(str::to_string),
            confirm_reserved: None,
            extra_modifiers: extra.then_some(ExtraModifiers::All(true)),
        };
        let pair = |a: ChordEntry, b: ChordEntry| {
            let mut map = KeyContexts::new();
            map.insert(
                "terminal".into(),
                [
                    ("find_slash".to_string(), ContextValue::One(a)),
                    ("mark".to_string(), ContextValue::One(b)),
                ]
                .into_iter()
                .collect(),
            );
            KeyMap::from_config_full(None, Some(&map), None, false, false)
        };
        // Always vs only with a selection: both match when there is one.
        let err = pair(
            full("ctrl+m", None, false),
            full("ctrl+m", Some("selection"), false),
        )
        .unwrap_err();
        assert!(
            err.contains("can match the same key") && err.contains("find_slash"),
            "{err}"
        );
        // Partly overlapping conditions are refused too.
        assert!(pair(
            full("ctrl+m", Some("selection"), false),
            full("ctrl+m", Some("scrolled_back"), false)
        )
        .is_err());
        // Exclusive conditions are fine.
        assert!(pair(
            full("ctrl+m", Some("selection"), false),
            full("ctrl+m", Some("!selection"), false)
        )
        .is_ok());
        // A binding that allows extra modifiers overlaps a stricter chord.
        assert!(pair(full("ctrl+m", None, false), full("m", None, true)).is_err());
        // Contradicting modifiers never overlap.
        assert!(pair(full("ctrl+m", None, false), full("m", None, false)).is_ok());
        assert!(pair(full("ctrl+m", None, false), full("alt+m", None, false)).is_ok());
        // Different keys never overlap.
        assert!(pair(full("ctrl+m", None, false), full("ctrl+n", None, false)).is_ok());
        // Every default context map passes the check.
        assert!(KeyMap::from_config_full(None, None, None, true, true).is_ok());
    }

    #[test]
    fn a_reserved_terminal_key_needs_an_explicit_confirm() {
        let plain = std::collections::BTreeMap::from([(
            "zoom_pane".to_string(),
            KeysValue::One("ctrl+c".into()),
        )]);
        let err = KeyMap::from_config_full(Some(&plain), None, None, false, false).unwrap_err();
        assert!(
            err.contains("reserved") && err.contains("confirm_reserved = true"),
            "{err}"
        );

        let confirmed = std::collections::BTreeMap::from([(
            "zoom_pane".to_string(),
            KeysValue::Table(ChordEntry::Full {
                chord: "ctrl+c".into(),
                match_by: None,
                when: None,
                confirm_reserved: Some(true),
                extra_modifiers: None,
            }),
        )]);
        let map = KeyMap::from_config_full(Some(&confirmed), None, None, false, false).unwrap();
        assert!(map
            .warnings()
            .iter()
            .any(|w| w.contains("bound on purpose")));

        // Moving the terminal binding away frees the chord.
        let moved = contexts(
            "terminal",
            "copy_selection",
            ContextValue::One(ChordEntry::Text("ctrl+shift+y".into())),
        );
        assert!(KeyMap::from_config_full(Some(&plain), Some(&moved), None, false, false).is_ok());
    }

    #[test]
    fn key_sends_are_bounded_checked_and_matched() {
        let send = |chord: &str, bytes: &str| KeySend {
            chord: chord.into(),
            bytes: bytes.into(),
            note: None,
        };
        let map = KeyMap::from_config_full(
            None,
            None,
            Some(&[send("ctrl+alt+c", "\u{3}")]),
            false,
            false,
        )
        .unwrap();
        let mods = Mods {
            alt: true,
            ..ctrl()
        };
        assert_eq!(
            map.send_for_key(&ch("c"), Physical::Code(Code::KeyC), mods),
            Some(&b"\x03"[..])
        );
        assert_eq!(
            map.send_for_key(&ch("c"), Physical::Code(Code::KeyC), ctrl()),
            None
        );
        let long = "x".repeat(MAX_SEND_BYTES + 1);
        let err =
            KeyMap::from_config_full(None, None, Some(&[send("ctrl+alt+c", &long)]), false, false)
                .unwrap_err();
        assert!(err.contains("bytes must be"), "{err}");
        let err =
            KeyMap::from_config_full(None, None, Some(&[send("ctrl+shift+t", "x")]), false, false)
                .unwrap_err();
        assert!(err.contains("already bound to new_tab"), "{err}");
    }

    #[test]
    fn an_unbound_command_palette_is_a_warning() {
        let keys = std::collections::BTreeMap::from([(
            "command_palette".to_string(),
            KeysValue::Many(vec![]),
        )]);
        let map = KeyMap::from_config_full(Some(&keys), None, None, false, false).unwrap();
        assert!(map.warnings().iter().any(|w| w.contains("command_palette")));
        assert!(KeyMap::default().warnings().is_empty());
    }

    #[test]
    fn macos_menu_defaults_exist_only_on_macos() {
        let mac = KeyMap::from_config_full(None, None, None, false, true).unwrap();
        let other = KeyMap::from_config_full(None, None, None, false, false).unwrap();
        assert_eq!(mac.contexts().chords(Context::MacosMenu, "undo").len(), 1);
        assert!(other
            .contexts()
            .chords(Context::MacosMenu, "undo")
            .is_empty());
    }
}
