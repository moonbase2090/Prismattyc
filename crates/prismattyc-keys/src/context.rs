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
}

impl Context {
    pub const ALL: [Context; 2] = [Context::Terminal, Context::MacosMenu];

    pub fn name(self) -> &'static str {
        match self {
            Context::Terminal => "terminal",
            Context::MacosMenu => "macos_menu",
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
        }
    }

    /// The actions this context offers, in display order.
    pub fn actions(self) -> &'static [ContextAction] {
        match self {
            Context::Terminal => TERMINAL,
            Context::MacosMenu => MACOS_MENU,
        }
    }

    pub fn action(self, name: &str) -> Option<&'static ContextAction> {
        self.actions().iter().find(|action| action.name == name)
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
}

impl Fact {
    pub const ALL: [Fact; 9] = [
        Fact::GuestAltScreen,
        Fact::Selection,
        Fact::SelectMode,
        Fact::KeyboardSelect,
        Fact::ScrolledBack,
        Fact::SmartCtrlC,
        Fact::QueryEmpty,
        Fact::SuperHeld,
        Fact::FamilyCollapsed,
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

/// A binding's condition: every term must hold. Empty means always.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct When {
    required: u16,
    refused: u16,
}

impl When {
    pub const ALWAYS: When = When {
        required: 0,
        refused: 0,
    };

    /// Parse `fact && !fact && …`.
    pub fn parse(text: &str) -> Result<When, String> {
        let mut when = When::ALWAYS;
        for term in text.split("&&").map(str::trim) {
            if term.is_empty() {
                return Err(format!("{text:?}: empty condition term"));
            }
            let (negated, name) = match term.strip_prefix('!') {
                Some(name) => (true, name.trim()),
                None => (false, term),
            };
            let fact = Fact::from_name(name).ok_or_else(|| {
                let known: Vec<&str> = Fact::ALL.iter().map(|fact| fact.name()).collect();
                format!(
                    "{text:?}: unknown condition {name:?}; known: {}",
                    known.join(", ")
                )
            })?;
            if negated {
                when.refused |= fact.bit();
            } else {
                when.required |= fact.bit();
            }
        }
        Ok(when)
    }

    /// True when no facts can satisfy both: one needs a fact the other
    /// refuses.
    pub fn excludes(self, other: When) -> bool {
        self.required & other.refused != 0 || self.refused & other.required != 0
    }

    pub fn holds(self, facts: Facts) -> bool {
        facts.0 & self.required == self.required && facts.0 & self.refused == 0
    }

    pub fn is_always(self) -> bool {
        self == When::ALWAYS
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for fact in Fact::ALL {
            let bit = fact.bit();
            let prefix = if self.required & bit != 0 {
                ""
            } else if self.refused & bit != 0 {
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
    /// Modifiers the chord does not name may also be held.
    pub extra_mods: bool,
    /// Only on macOS.
    pub mac_only: bool,
}

const fn bind(chord: &'static str, match_by: MatchBy, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by,
        when,
        extra_mods: false,
        mac_only: false,
    }
}

/// Like [`bind`], but extra modifiers do not stop it matching.
const fn loose(chord: &'static str, match_by: MatchBy, when: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by,
        when,
        extra_mods: true,
        mac_only: false,
    }
}

const fn mac(chord: &'static str) -> DefaultBinding {
    DefaultBinding {
        chord,
        match_by: MatchBy::Either,
        when: "",
        extra_mods: false,
        mac_only: true,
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
    /// Modifiers the chord does not name may also be held.
    pub extra_mods: bool,
}

impl Binding {
    /// True when one key event could match both bindings: the same key,
    /// modifier needs that do not contradict, and conditions that are not
    /// mutually exclusive. Resolution would otherwise pick one silently.
    pub fn overlaps(&self, other: &Binding) -> bool {
        if self.chord.key != other.chord.key {
            return false;
        }
        // A named modifier must be held. An unnamed one must be absent,
        // unless extra modifiers are allowed. Super is never refused.
        let compatible = |a_named: bool, a_loose: bool, b_named: bool, b_loose: bool| {
            // One needs the modifier held while the other needs it absent.
            let conflict = (a_named && !b_named && !b_loose) || (b_named && !a_named && !a_loose);
            !conflict
        };
        let (a, b) = (&self.chord, &other.chord);
        let mods_ok = compatible(a.ctrl, self.extra_mods, b.ctrl, other.extra_mods)
            && compatible(a.shift, self.extra_mods, b.shift, other.extra_mods)
            && compatible(a.alt, self.extra_mods, b.alt, other.extra_mods);
        mods_ok && !self.when.excludes(other.when)
    }

    pub fn matches(&self, logical: &Logical, physical: Physical, mods: Mods, facts: Facts) -> bool {
        self.when.holds(facts)
            && self
                .chord
                .matches_by(logical, physical, mods, self.match_by, self.extra_mods)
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
        self.bindings(context)
            .iter()
            .find(|binding| binding.matches(logical, physical, mods, facts))
            .map(|binding| binding.action)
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
        extra_modifiers: Option<bool>,
    },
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
            *extra_modifiers,
        ),
    };
    let chord = Chord::parse_any(text).map_err(|e| format!("{where_}: {e}"))?;
    let match_by = match match_by {
        None => MatchBy::Either,
        Some(name) => MatchBy::from_name(name).ok_or_else(|| {
            format!(
                "{where_}: match must be \"either\", \"character\" or \"position\", not {name:?}"
            )
        })?,
    };
    let when = match when {
        None => When::ALWAYS,
        Some(text) => When::parse(text).map_err(|e| format!("{where_}: {e}"))?,
    };
    let static_name = context
        .action(action)
        .map(|a| a.name)
        .ok_or_else(|| format!("{where_}: unknown action {action:?} in context {context}"))?;
    Ok((
        Binding {
            action: static_name,
            chord,
            match_by,
            when,
            extra_mods: extra.unwrap_or(false),
        },
        confirm.unwrap_or(false),
    ))
}

/// Build every context's bindings: defaults, then `[key_contexts]`, where an
/// entry replaces that action's defaults and `[]` unbinds it.
pub fn build(user: Option<&KeyContexts>, mac_platform: bool) -> Result<ContextMaps, String> {
    if let Some(user) = user {
        for (name, actions) in user {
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
                    for entry in value.entries() {
                        let (binding, _) = parse_entry(context, action.name, entry)?;
                        bindings.push(binding);
                    }
                }
                None => {
                    for default in action.defaults {
                        if default.mac_only && !mac_platform {
                            continue;
                        }
                        bindings.push(Binding {
                            action: action.name,
                            chord: Chord::parse_any(default.chord)
                                .expect("context default chord parses"),
                            match_by: default.match_by,
                            when: When::parse_or_always(default.when),
                            extra_mods: default.extra_mods,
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
    fn parse_or_always(text: &str) -> When {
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
    use crate::{Code, KeyMap, KeyName, KeysValue};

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

        let bad_context = contexts("palette", "next", ContextValue::Many(vec![]));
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

    #[test]
    fn overlapping_bindings_for_different_actions_are_refused() {
        let full = |chord: &str, when: Option<&str>, extra: bool| ChordEntry::Full {
            chord: chord.into(),
            match_by: None,
            when: when.map(str::to_string),
            confirm_reserved: None,
            extra_modifiers: extra.then_some(true),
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
