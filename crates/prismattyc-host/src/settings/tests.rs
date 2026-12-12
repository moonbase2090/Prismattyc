// SPDX-License-Identifier: MIT
use super::*;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Fixture {
    dir: PathBuf,
    panel: Panel,
}
impl Fixture {
    fn new(extra: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "prism-settings-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, format!("settings_panel = true\n{extra}\n")).unwrap();
        let panel = Panel::open(&path).unwrap();
        Self { dir, panel }
    }
    fn press(&mut self, key: NamedKey) {
        self.press_with_modifiers(key, ModifiersState::empty());
    }
    fn press_with_modifiers(&mut self, key: NamedKey, modifiers: ModifiersState) {
        assert!(!self.panel.key(&Key::Named(key), modifiers, false));
    }
    fn settle(&mut self) {
        let _ = self.settle_disabled();
    }
    fn settle_disabled(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut disabled = false;
        while self.panel.pending.is_some() {
            let (_, was_disabled) = self.panel.poll();
            disabled |= was_disabled;
            assert!(Instant::now() < deadline, "writer timeout");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !self.panel.notice.starts_with("Could not save"),
            "{}",
            self.panel.notice
        );
        disabled
    }
    fn editor_row(&mut self, predicate: impl Fn(&Command) -> bool) {
        let target = if let Focus::Editing(editor) = &self.panel.focus {
            self.panel
                .editor_rows(editor)
                .iter()
                .position(|row| predicate(&row.command))
                .expect("editor action exists")
        } else {
            panic!("expected editor")
        };
        let current = self.panel.selected();
        for _ in target..current {
            self.press(NamedKey::ArrowUp);
        }
        for _ in current..target {
            self.press(NamedKey::ArrowDown);
        }
        assert_eq!(self.panel.selected(), target);
    }
    fn open_key(&mut self, key: &str) {
        if matches!(self.panel.focus, Focus::Editing(_)) {
            self.press(NamedKey::Escape);
        }
        if !matches!(self.panel.focus, Focus::Sections) {
            while !matches!(self.panel.focus, Focus::Sections) {
                self.press(NamedKey::ArrowUp);
            }
        }
        for _ in 0..Section::ALL.len() {
            let indices = self.panel.indices();
            if let Some(row) = indices
                .iter()
                .position(|&index| self.panel.controls[index].key() == key)
            {
                let row = row + self.panel.control_offset();
                self.press(NamedKey::ArrowDown);
                while let Focus::Rows(current) = self.panel.focus {
                    if current == 0 {
                        break;
                    }
                    self.press(NamedKey::ArrowUp);
                }
                if matches!(self.panel.focus, Focus::Sections) {
                    self.press(NamedKey::ArrowDown);
                }
                // Entering restores selection, so navigate from the real row.
                let current = match self.panel.focus {
                    Focus::Rows(row) => row,
                    _ => panic!("row focus"),
                };
                for _ in row..current {
                    self.press(NamedKey::ArrowUp);
                }
                for _ in current..row {
                    self.press(NamedKey::ArrowDown);
                }
                let control = &self.panel.controls[indices[row - self.panel.control_offset()]];
                if control.kind.cycles_on_enter() {
                    self.press_with_modifiers(NamedKey::Enter, ModifiersState::SHIFT);
                } else {
                    self.press(NamedKey::Enter);
                }
                assert!(matches!(self.panel.focus, Focus::Editing(_)));
                return;
            }
            self.press(NamedKey::ArrowRight);
        }
        panic!("no reachable control for {key}");
    }
    fn text(&mut self, text: &str) {
        self.press(NamedKey::Enter);
        assert!(matches!(
            self.panel.focus,
            Focus::Editing(Editor {
                cursor: EditorFocus::Text { .. },
                ..
            })
        ));
        for ch in text.chars() {
            self.panel.key(
                &Key::Character(ch.to_string().into()),
                ModifiersState::empty(),
                false,
            );
        }
        self.press(NamedKey::Enter);
    }
    fn save(&mut self) {
        self.editor_row(|command| matches!(command, Command::Save));
        self.press(NamedKey::Enter);
        self.settle();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn schema_matches_controls_reached_through_real_rows_and_editors() {
    let mut fixture=Fixture::new("font_fallback = [\"bundled:ibm-plex-mono\"]\nfont_features=[\"calt\"]\n[mux]\nresume_trusted=[\"nvim\"]\n[[remote]]\nid=\"devbox\"\nssh=\"devbox\"");
    let expected: BTreeSet<_> = crate::config_schema::leaves()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let mut reached = BTreeSet::new();
    let mut ansi = BTreeSet::new();
    for _ in 0..Section::ALL.len() {
        fixture.press(NamedKey::ArrowDown);
        let indices = fixture.panel.indices();
        let offset = fixture.panel.control_offset();
        for row in offset..indices.len() + offset {
            let current = match fixture.panel.focus {
                Focus::Rows(row) => row,
                _ => panic!("row focus"),
            };
            for _ in row..current {
                fixture.press(NamedKey::ArrowUp);
            }
            for _ in current..row {
                fixture.press(NamedKey::ArrowDown);
            }
            let (_, root_rows) = fixture.panel.rows();
            assert_eq!(fixture.panel.selected(), row + 1);
            let control = &fixture.panel.controls[indices[row - offset]];
            assert_eq!(
                root_rows
                    .iter()
                    .filter(|row| row.kind.focusable())
                    .nth(row + 1)
                    .unwrap()
                    .name,
                control.label
            );
            if control.kind.cycles_on_enter() {
                fixture.press_with_modifiers(NamedKey::Enter, ModifiersState::SHIFT);
            } else {
                fixture.press(NamedKey::Enter);
            }
            let needs_entry = matches!(&fixture.panel.focus,Focus::Editing(Editor{draft:Draft::Binding(values),..})if values.is_empty());
            if needs_entry {
                fixture.editor_row(|command| matches!(command, Command::Add));
                fixture.press(NamedKey::Enter);
            }
            let Focus::Editing(editor) = &fixture.panel.focus else {
                panic!("real editor opens")
            };
            let control = &fixture.panel.controls[editor.control];
            let visible = fixture.panel.rows().1;
            let editor_rows = fixture.panel.editor_rows(editor);
            assert_eq!(visible.len(), editor_rows.len());
            for (index, edited) in editor_rows.iter().enumerate() {
                assert!(!visible[index].name.is_empty());
                match (&editor.draft, &edited.command) {
                    (Draft::Fields(_), Command::Field(field)) => {
                        reached.insert(control.paths[*field].join("."));
                    }
                    (Draft::Strings(_) | Draft::Binding(_), Command::Field(_)) => {
                        reached.insert(control.key());
                    }
                    (Draft::Ansi(_), Command::Field(field)) => {
                        reached.insert(control.key());
                        ansi.insert(*field);
                    }
                    (Draft::Remote(_), Command::RemoteField(_, field)) => {
                        reached.insert(format!("remote[].{}", ["id", "ssh", "label"][*field]));
                    }
                    (Draft::Font(_), Command::Font(_)) | (Draft::Theme(_), Command::Theme(_)) => {
                        reached.insert(control.key());
                    }
                    _ => {}
                }
            }
            fixture.press(NamedKey::Escape);
        }
        while !matches!(fixture.panel.focus, Focus::Sections) {
            fixture.press(NamedKey::ArrowUp);
        }
        fixture.press(NamedKey::ArrowRight);
    }
    assert_eq!(reached, expected);
    assert_eq!(ansi, (0..16).collect());
}

#[test]
fn plain_arrows_separate_section_navigation_values_and_text_caret() {
    let mut fixture = Fixture::new("font_px=15.0\n");
    let original = std::fs::read_to_string(&fixture.panel.path).unwrap();
    fixture.press(NamedKey::ArrowRight);
    assert_eq!(fixture.panel.section, 1);
    fixture.press(NamedKey::ArrowLeft);
    assert_eq!(fixture.panel.section, 0);
    assert_eq!(
        std::fs::read_to_string(&fixture.panel.path).unwrap(),
        original
    );
    fixture.open_key("font_px");
    let section = fixture.panel.section;
    fixture.text("17.5");
    assert_eq!(fixture.panel.section, section);
    fixture.press(NamedKey::Enter); // exact-value text mode
    fixture.press(NamedKey::ArrowLeft);
    fixture.press(NamedKey::ArrowLeft);
    assert_eq!(fixture.panel.section, section);
    fixture.press(NamedKey::Escape); // cancel text
    fixture.press(NamedKey::Escape); // discard whole draft
    assert_eq!(
        std::fs::read_to_string(&fixture.panel.path).unwrap(),
        original
    );
    fixture.open_key("font_px");
    fixture.text("17.5");
    fixture.save();
    assert_eq!(
        config::load(&fixture.panel.path).unwrap().font_px,
        Some(17.5)
    );
    assert_eq!(fixture.panel.section, section);
}

fn json_at<'a>(root: &'a serde_json::Value, path: &[String]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(root, |value, key| value.get(key))
}

#[test]
fn every_setting_saves_literal_values_through_input_and_loads_them() {
    let mut fixture = Fixture::new("");
    let example_text = include_str!("probe.toml")
        .replace(
            "\"/tmp/settings-background.png\"",
            &toml::Value::String(
                fixture
                    .dir
                    .join("background.png")
                    .to_string_lossy()
                    .into_owned(),
            )
            .to_string(),
        )
        .replace(
            "\"/tmp/settings-example.sock\"",
            &toml::Value::String(
                fixture
                    .dir
                    .join("example.sock")
                    .to_string_lossy()
                    .into_owned(),
            )
            .to_string(),
        );
    let example: toml::Value = example_text.parse().unwrap();
    config::parse(&example_text, &fixture.panel.path).unwrap();
    // The dialog can open directly while its entry-point gate is disabled.
    std::fs::write(&fixture.panel.path, "settings_panel = false\n").unwrap();
    fixture.panel.refresh();
    let mut saved = BTreeSet::new();
    for control in controls::catalog()
        .into_iter()
        .filter(|control| !matches!(control.kind, Kind::Binding(_)))
    {
        let key = control.key();
        fixture.open_key(&key);
        let value = crate::config_document::value_at(&example, &control.paths[0])
            .unwrap_or_else(|| panic!("independent literal missing for {key}"));
        match &control.kind {
            Kind::Font => {
                fixture.editor_row(|command|matches!(command,Command::Font(Some(id))if id=="bundled:ibm-plex-mono"));
                fixture.press(NamedKey::Enter);
            }
            Kind::Theme => {
                fixture
                    .editor_row(|command| matches!(command,Command::Theme(id)if id=="tokyo-night"));
                fixture.press(NamedKey::Enter);
            }
            Kind::Strings => {
                for (index, value) in value.as_array().unwrap().iter().enumerate() {
                    fixture.editor_row(|command| matches!(command, Command::Add));
                    fixture.press(NamedKey::Enter);
                    fixture.editor_row(
                        |command| matches!(command,Command::Field(field)if *field==index),
                    );
                    fixture.text(value.as_str().unwrap());
                }
            }
            Kind::Ansi => {
                for (index, value) in value.as_array().unwrap().iter().enumerate() {
                    fixture.editor_row(
                        |command| matches!(command,Command::Field(field)if *field==index),
                    );
                    fixture.text(value.as_str().unwrap());
                }
            }
            Kind::Remote => {
                fixture.editor_row(|command| matches!(command, Command::Add));
                fixture.press(NamedKey::Enter);
                for (field, value) in ["sample-box", "sample-host", "Sample destination"]
                    .iter()
                    .enumerate()
                {
                    fixture.editor_row(
                        |command| matches!(command,Command::RemoteField(0,index)if *index==field),
                    );
                    fixture.text(value);
                }
            }
            _ => {
                for (index, path) in control.paths.iter().enumerate() {
                    let value =
                        crate::config_document::value_at(&example, path).expect("literal field");
                    fixture.editor_row(
                        |command| matches!(command,Command::Field(field)if *field==index),
                    );
                    fixture.text(&display_value(value));
                }
            }
        }
        fixture.save();
        let raw: toml::Value = std::fs::read_to_string(&fixture.panel.path)
            .unwrap()
            .parse()
            .unwrap();
        let loaded = serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap();
        for path in &control.paths {
            let expected = crate::config_document::value_at(&example, path).unwrap();
            assert_eq!(
                crate::config_document::value_at(&raw, path),
                Some(expected),
                "saved {key}"
            );
            assert_eq!(
                json_at(&loaded, path),
                Some(&serde_json::to_value(expected).unwrap()),
                "loaded {key}"
            );
            if key == "remote" {
                saved.extend(["remote[].id", "remote[].ssh", "remote[].label"].map(str::to_owned));
            } else {
                saved.insert(path.join("."));
            }
        }
        fixture.open_key(&key);
        fixture.editor_row(|command| matches!(command, Command::Reset));
        fixture.press(NamedKey::Enter);
        fixture.settle();
        let loaded = serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap();
        for path in &control.paths {
            if key == "remote" {
                assert_eq!(loaded["remote"], serde_json::json!([]));
            } else {
                assert!(
                    json_at(&loaded, path).is_none_or(serde_json::Value::is_null),
                    "reset {key}"
                );
            }
        }
    }
    let expected: BTreeSet<_> = crate::config_schema::leaves()
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| !path.starts_with("keys."))
        .collect();
    assert_eq!(saved, expected);
}

#[test]
fn every_binding_captures_saves_disables_and_resets() {
    let mut fixture = Fixture::new("");
    for action in crate::keybind::Action::all() {
        let key = format!("keys.{}", action.name());
        // Start with an explicitly disabled action, so no default aliases remain.
        config::save_preference(
            &fixture.panel.path,
            "keys",
            toml_edit::value(toml_edit::InlineTable::new()),
        )
        .unwrap();
        prismattyc_mux::transact_config(&fixture.panel.path, |doc| {
            doc["keys"][action.name()] = toml_edit::value(toml_edit::Array::new());
            Ok(())
        })
        .unwrap();
        fixture.panel.refresh();
        fixture.open_key(&key);
        fixture.editor_row(|command| matches!(command, Command::Add));
        fixture.press(NamedKey::Enter);
        fixture.editor_row(|command| matches!(command, Command::Field(0)));
        fixture.press(NamedKey::Enter);
        fixture.panel.key(
            &Key::Named(NamedKey::F24),
            ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::ALT,
            false,
        );
        fixture.save();
        let loaded = serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap();
        assert_eq!(
            loaded["keys"][action.name()],
            serde_json::json!(["ctrl+shift+alt+f24"]),
            "{key}"
        );
        fixture.open_key(&key);
        fixture.editor_row(|command| matches!(command, Command::Remove(0)));
        fixture.press(NamedKey::Enter);
        fixture.save();
        let loaded = serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap();
        assert_eq!(loaded["keys"][action.name()], serde_json::json!([]));
        fixture.open_key(&key);
        fixture.editor_row(|command| matches!(command, Command::Reset));
        fixture.press(NamedKey::Enter);
        fixture.settle();
        let loaded = serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap();
        assert!(loaded["keys"].get(action.name()).is_none());
    }
}

/// Open the binding editor for `keys.find` set to `ctrl+shift+f` and start
/// capturing a new chord for that binding.
fn capture_find_binding(fixture: &mut Fixture) {
    prismattyc_mux::transact_config(&fixture.panel.path, |doc| {
        let mut chords = toml_edit::Array::new();
        chords.push("ctrl+shift+f");
        doc["keys"]["find"] = toml_edit::value(chords);
        Ok(())
    })
    .unwrap();
    fixture.panel.refresh();
    fixture.open_key("keys.find");
    fixture.editor_row(|command| matches!(command, Command::Field(0)));
    fixture.press(NamedKey::Enter);
}

fn saved_find(fixture: &mut Fixture) -> serde_json::Value {
    fixture.save();
    serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap()["keys"]["find"]
        .clone()
}

/// The capturing row as (label, detail), if a binding is waiting for a chord.
fn capture_row(fixture: &Fixture) -> Option<(String, String)> {
    fixture
        .panel
        .rows()
        .1
        .into_iter()
        .find(|row| row.name.ends_with(": press a chord"))
        .map(|row| (row.name, row.describe))
}

#[test]
fn escape_cancels_binding_capture_and_keeps_the_binding() {
    let mut fixture = Fixture::new("");
    capture_find_binding(&mut fixture);
    assert_eq!(
        capture_row(&fixture),
        Some(("1: press a chord".into(), super::CAPTURE_HINT.into())),
        "capture shows the Esc hint"
    );
    fixture.press(NamedKey::Escape);
    assert_eq!(capture_row(&fixture), None, "Escape must leave capture");
    // Capture is over, so this chord does not replace the binding.
    fixture.press_with_modifiers(
        NamedKey::F24,
        ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::ALT,
    );
    assert_eq!(
        saved_find(&mut fixture),
        serde_json::json!(["ctrl+shift+f"])
    );
}

#[test]
fn keys_that_cannot_be_bound_are_refused_briefly_and_never_bind_another_chord() {
    let cases = [
        // No table entry: it once round-tripped through "ctrl+?" into ctrl+/.
        (
            Key::Named(NamedKey::MediaPlayPause),
            "This key can't be bound. Esc cancels.",
        ),
        (
            Key::Character("é".into()),
            "ctrl+é can't be bound. Esc cancels.",
        ),
    ];
    for (key, detail) in cases {
        let mut fixture = Fixture::new("");
        capture_find_binding(&mut fixture);
        fixture.panel.key(&key, ModifiersState::CONTROL, false);
        assert_eq!(
            capture_row(&fixture),
            Some(("1: press a chord".into(), detail.into())),
            "{key:?}"
        );
        fixture.press(NamedKey::Escape);
        assert_eq!(
            saved_find(&mut fixture),
            serde_json::json!(["ctrl+shift+f"]),
            "{key:?} must not change the binding"
        );
    }
}

#[test]
fn a_typed_space_binds_as_the_space_key() {
    let mut fixture = Fixture::new("");
    capture_find_binding(&mut fixture);
    fixture.panel.key(
        &Key::Character(" ".into()),
        ModifiersState::CONTROL | ModifiersState::ALT,
        false,
    );
    assert_eq!(
        saved_find(&mut fixture),
        serde_json::json!(["ctrl+alt+space"])
    );
}

#[test]
fn a_key_without_a_modifier_is_refused_with_the_reason_and_capture_continues() {
    let mut fixture = Fixture::new("");
    capture_find_binding(&mut fixture);
    fixture
        .panel
        .key(&Key::Character("a".into()), ModifiersState::empty(), false);
    assert_eq!(
        capture_row(&fixture),
        Some((
            "1: press a chord".into(),
            "a needs Ctrl, Alt or Super. Esc cancels.".into()
        )),
        "the refused key says why and how to cancel"
    );
    // Still capturing: a real chord binds.
    fixture.press_with_modifiers(NamedKey::F24, ModifiersState::CONTROL | ModifiersState::ALT);
    assert_eq!(
        saved_find(&mut fixture),
        serde_json::json!(["ctrl+alt+f24"])
    );
}

#[test]
fn escape_with_a_modifier_is_still_a_bindable_chord() {
    let mut fixture = Fixture::new("");
    capture_find_binding(&mut fixture);
    fixture.press_with_modifiers(
        NamedKey::Escape,
        ModifiersState::CONTROL | ModifiersState::ALT,
    );
    assert_eq!(
        saved_find(&mut fixture),
        serde_json::json!(["ctrl+alt+escape"])
    );
}

#[test]
fn enter_cycles_every_finite_choice_and_persists_immediately() {
    let cases: &[(&str, &[&str])] = &[
        ("tab_strip", &["auto", "always", "multi"]),
        ("link_click", &["plain", "modifier"]),
        ("pane_titles", &["focused", "hover"]),
        ("chrome_style", &["classic", "graphite"]),
        ("bar_color", &["graphite", "harbor", "moss", "plum"]),
        ("layout", &["bars", "sidebar"]),
        ("render_timer", &["off", "osd", "log", "both"]),
        ("renderer", &["gpu", "cpu"]),
        ("macos_present", &["tiles", "iosurface"]),
        ("focus_border_animation", &["none", "light-cycle"]),
        ("space_rail", &["bottom", "left", "top", "right", "off"]),
        ("session_naming", &["ask", "auto", "blank"]),
        ("space_startup", &["ask", "restore", "fresh"]),
        ("toasts", &["all", "errors", "off"]),
        ("mux.space_open_runs_commands", &["agents", "all", "none"]),
        ("mux.remote_size", &["latest", "host"]),
        ("mux.activity_graph_style", &["braille", "block", "ascii"]),
    ];
    let mut fixture = Fixture::new("");
    let mut covered = BTreeSet::new();
    for &(key, expected) in cases {
        fixture.open_key(key);
        fixture.press(NamedKey::Escape);
        let mut actual = BTreeSet::new();
        for _ in 0..expected.len() {
            fixture.press(NamedKey::Enter);
            fixture.settle();
            let loaded = serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap();
            let path: Vec<_> = key.split('.').map(str::to_owned).collect();
            actual.insert(
                json_at(&loaded, &path)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
        }
        assert_eq!(
            actual,
            expected.iter().map(|value| value.to_string()).collect(),
            "{key}"
        );
        covered.insert(key.to_string());
    }
    let controls = controls::catalog()
        .into_iter()
        .filter(|control| matches!(control.kind, Kind::Choice(_)))
        .map(|control| control.key())
        .collect();
    assert_eq!(covered, controls);
}

#[test]
fn enter_toggles_boolean_and_shift_enter_opens_its_editor() {
    let mut fixture = Fixture::new("async_paste = false\n");
    fixture.open_key("async_paste");
    fixture.press(NamedKey::Escape);
    fixture.press(NamedKey::Enter);
    fixture.settle();

    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(&fixture.panel.path).unwrap()).unwrap();
    assert_eq!(saved["async_paste"].as_bool(), Some(true));

    fixture.press(NamedKey::Enter);
    fixture.settle();
    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(&fixture.panel.path).unwrap()).unwrap();
    assert_eq!(saved["async_paste"].as_bool(), Some(false));

    fixture.press_with_modifiers(NamedKey::Enter, ModifiersState::SHIFT);
    assert!(matches!(fixture.panel.focus, Focus::Editing(_)));
}

#[test]
fn enter_on_an_absent_default_on_mux_key_turns_it_off() {
    // The activity feed is on when the key is left out, so the first Enter
    // must write the opt-out, not the value already in effect.
    let mut fixture = Fixture::new("");
    fixture.open_key("mux.experimental_activity");
    fixture.press(NamedKey::Escape);
    fixture.press(NamedKey::Enter);
    fixture.settle();
    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(&fixture.panel.path).unwrap()).unwrap();
    assert_eq!(saved["mux"]["experimental_activity"].as_bool(), Some(false));
}

fn open_multiplexer(fixture: &mut Fixture) {
    for _ in 0..4 {
        fixture.press(NamedKey::ArrowLeft);
    }
    assert_eq!(fixture.panel.rows().0, "SETTINGS — Multiplexer (11 / 14)");
}

#[test]
fn multiplexer_keyboard_keeps_stop_confirmation_on_the_server_row() {
    let mut fixture = Fixture::new("");
    open_multiplexer(&mut fixture);
    fixture.press(NamedKey::ArrowDown);
    assert_eq!(fixture.panel.selected(), 1);
    // Feed the result of a completed count through the panel's receipt path.
    let (count, receipt) = mpsc::channel();
    fixture.panel.stop_confirmation = Some(StopConfirmation::Counting(receipt));
    fixture.press(NamedKey::Enter);
    assert_eq!(fixture.panel.server_request, None);
    count.send(Some(2)).unwrap();
    assert_eq!(fixture.panel.poll(), (true, false));
    let (_, rows) = fixture.panel.rows();
    assert_eq!(rows[1].name, "Running");
    assert!(!rows[1].kind.focusable());
    assert_eq!(rows[2].name, "Stop the pmux server…");
    assert!(rows[2].describe.contains("2 sessions"));
    assert!(!fixture
        .panel
        .key(&Key::Named(NamedKey::Enter), ModifiersState::empty(), true));
    assert_eq!(fixture.panel.server_request, None);
    fixture.press(NamedKey::Escape);
    assert_eq!(fixture.panel.selected(), 1);
    assert!(fixture.panel.stop_confirmation.is_none());

    fixture.panel.stop_confirmation = Some(StopConfirmation::Ready(2));
    fixture.press(NamedKey::Enter);
    assert_eq!(fixture.panel.server_request, Some(CardAction::Stop));
}

#[test]
fn a_server_of_another_generation_offers_no_stop() {
    // Stop saves every session first, with requests the server refuses.
    for update_server in [true, false] {
        let mut fixture = Fixture::new("");
        open_multiplexer(&mut fixture);
        fixture.panel.update_server(
            &ServerState::Incompatible {
                server_generation: 7,
                update_server,
            },
            false,
        );
        let (_, rows) = fixture.panel.rows();
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert!(names.contains(&"Needs update"), "{names:?}");
        assert!(
            !names
                .iter()
                .any(|name| name.starts_with("Stop the pmux server")),
            "{names:?}"
        );
        // The row after the status is a setting, not a server action.
        fixture.press(NamedKey::ArrowDown);
        fixture.press(NamedKey::Enter);
        assert_eq!(fixture.panel.server_request, None);
    }
}

#[cfg(unix)]
#[test]
fn the_first_stop_counts_live_sessions_and_only_the_second_stops() {
    use prismattyc_mux::{ControlPlane, ControlServer, Domain, WindowBounds};

    let mut fixture = Fixture::new("");
    // A real control plane answers the count; it starts with one session.
    let socket = fixture.dir.join("pmux.sock");
    let domain = Domain::bootstrap("seat").unwrap();
    let window = domain
        .sessions()
        .next()
        .and_then(|session| session.windows.first().copied())
        .unwrap();
    let plane = ControlPlane::new(
        domain,
        [WindowBounds {
            window_id: window.get(),
            cols: 80,
            rows: 24,
        }],
        Some(64),
    )
    .unwrap();
    let _server = ControlServer::bind(&socket, plane).unwrap();
    let (woke, wakes) = mpsc::channel();
    fixture.panel.wake = std::sync::Arc::new(move || {
        let _ = woke.send(());
    });
    fixture.panel.server_socket = Some(socket);
    open_multiplexer(&mut fixture);
    fixture.press(NamedKey::ArrowDown);
    assert_eq!(fixture.panel.selected(), 1);
    assert!(fixture.panel.stop_confirmation.is_none(), "starts unarmed");

    fixture.press(NamedKey::Enter);
    assert!(matches!(
        fixture.panel.stop_confirmation,
        Some(StopConfirmation::Counting(_))
    ));
    assert_eq!(
        fixture.panel.server_request, None,
        "the first Stop only starts the count"
    );
    wakes
        .recv_timeout(Duration::from_secs(5))
        .expect("the count reports back");
    assert_eq!(fixture.panel.poll(), (true, false));
    assert!(matches!(
        fixture.panel.stop_confirmation,
        Some(StopConfirmation::Ready(1))
    ));
    assert_eq!(fixture.panel.server_request, None);
    let (_, rows) = fixture.panel.rows();
    assert!(
        rows[2].describe.contains("save 1 session and stop"),
        "{}",
        rows[2].describe
    );

    fixture.press(NamedKey::Enter);
    assert_eq!(fixture.panel.server_request, Some(CardAction::Stop));
}

#[test]
fn running_badge_shows_live_session_and_space_counts() {
    let mut fixture = Fixture::new("");
    open_multiplexer(&mut fixture);
    let status = |fixture: &Fixture| {
        let (_, rows) = fixture.panel.rows();
        (rows[1].name.clone(), rows[1].describe.clone())
    };
    let running = |text: &str| ("Running".to_owned(), text.to_owned());
    assert_eq!(status(&fixture), running("pmux server"));
    assert!(fixture.panel.update_live(Some((1, 1))));
    assert_eq!(
        status(&fixture),
        running("pmux server · 1 session · 1 Space")
    );
    assert!(fixture.panel.update_live(Some((3, 2))));
    assert_eq!(
        status(&fixture),
        running("pmux server · 3 sessions · 2 Spaces")
    );
    assert!(fixture.panel.update_live(Some((0, 0))));
    assert_eq!(
        status(&fixture),
        running("pmux server · 0 sessions · 0 Spaces")
    );
    assert!(
        !fixture.panel.update_live(Some((0, 0))),
        "unchanged counts need no repaint"
    );

    // Counts describe a running server only.
    fixture.panel.update_server(&ServerState::Starting, false);
    fixture.panel.update_live(Some((2, 1)));
    assert_eq!(
        status(&fixture),
        ("Starting".to_owned(), "pmux server".to_owned())
    );
    fixture.panel.update_server(&ServerState::Running, true);
    fixture.panel.update_live(Some((2, 1)));
    assert_eq!(status(&fixture), running("Update or restart in progress"));
}

#[test]
fn live_counts_count_sessions_and_the_spaces_that_own_them() {
    let snapshot: prismattyc_mux::Snapshot = serde_json::from_value(serde_json::json!({
        "sequence": 1,
        "sessions": [
            {"id": 1, "name": "a", "space_id": "one", "windows": []},
            {"id": 2, "name": "b", "space_id": "one", "windows": []},
            {"id": 3, "name": "loose", "windows": []},
            {"id": 4, "name": "c", "space_id": "two", "windows": []}
        ]
    }))
    .unwrap();
    assert_eq!(live_counts(&snapshot), (4, 2));
    assert_eq!(
        live_counts(&prismattyc_mux::Snapshot {
            sequence: 0,
            sessions: Vec::new()
        }),
        (0, 0)
    );
}

#[test]
fn multiplexer_clicks_open_the_right_editor_after_the_action_shifts() {
    let mut fixture = Fixture::new("[mux]\ninstance = \"demo\"");
    open_multiplexer(&mut fixture);
    fixture.panel.activate(2);
    assert!(fixture.panel.rows().0.starts_with("Instance"));
    fixture.press(NamedKey::Escape);
    assert_eq!(fixture.panel.selected(), 2);
    fixture.panel.update_server(&ServerState::Starting, false);
    assert_eq!(fixture.panel.selected(), 1);
    fixture.panel.activate(1);
    assert!(fixture.panel.rows().0.starts_with("Instance"));
    fixture
        .panel
        .update_server(&ServerState::Failed("Connection failed".into()), false);
    fixture.press(NamedKey::Escape);
    assert_eq!(fixture.panel.selected(), 2);
    fixture.panel.activate(1);
    assert_eq!(fixture.panel.server_request, Some(CardAction::Start));
}

#[test]
fn mux_rows_take_their_defaults_from_the_shared_mux_table() {
    let default = |key: &str| {
        controls::catalog()
            .into_iter()
            .find(|control| control.paths[0].join(".") == key)
            .unwrap_or_else(|| panic!("no row for {key}"))
            .default
    };
    assert_eq!(default("mux.experimental_activity"), Some(true.into()));
    assert_eq!(default("mux.program_status_display"), Some(true.into()));
    assert_eq!(default("mux.activity_graph_style"), Some("braille".into()));
    assert_eq!(default("mux.attach_on_new"), Some(true.into()));
    assert_eq!(
        default("mux.allow_mixed_case_session_names"),
        Some(true.into())
    );
    assert_eq!(default("mux.remote_size"), Some("latest".into()));
    assert_eq!(
        default("mux.socket"),
        None,
        "a commented example is not a default"
    );
}

#[test]
fn enter_cycles_border_color_and_arrows_still_reverse_choices() {
    let mut fixture = Fixture::new("focus_border = \"blue\"\nspace_startup = \"ask\"\n");
    fixture.open_key("focus_border");
    fixture.press(NamedKey::Escape);
    fixture.press(NamedKey::Enter);
    fixture.settle();

    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(&fixture.panel.path).unwrap()).unwrap();
    assert_eq!(saved["focus_border"].as_str(), Some("indigo"));

    fixture.open_key("space_startup");
    fixture.press(NamedKey::Escape);
    fixture.press(NamedKey::ArrowRight);
    fixture.settle();
    fixture.press(NamedKey::ArrowLeft);
    fixture.settle();
    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(&fixture.panel.path).unwrap()).unwrap();
    assert_eq!(saved["space_startup"].as_str(), Some("ask"));
}

#[test]
fn scrolling_and_pointer_hover_preserve_text_focus() {
    let mut fixture = Fixture::new("");
    fixture.panel.scroll_rows(4);
    assert_eq!(fixture.panel.selected(), 4);
    fixture.panel.scroll_rows(-2);
    assert_eq!(fixture.panel.selected(), 2);
    fixture.open_key("font_px");
    fixture.press(NamedKey::Enter);
    fixture.panel.hover(5);
    fixture.panel.scroll_rows(9);
    assert_eq!(fixture.panel.selected(), 0);
    assert!(matches!(
        fixture.panel.focus,
        Focus::Editing(Editor {
            cursor: EditorFocus::Text { .. },
            ..
        })
    ));
}

#[test]
fn reload_coalescing_settles_receipt_and_shows_latest_file() {
    let mut fixture = Fixture::new("font_px=15.0\n");
    fixture.open_key("font_px");
    fixture.text("18.5");
    fixture.editor_row(|command| matches!(command, Command::Save));
    fixture.press(NamedKey::Enter);
    // Wait for the commit without consuming its receipt, then supersede it.
    let deadline = Instant::now() + Duration::from_secs(5);
    while config::load(&fixture.panel.path).unwrap().font_px != Some(18.5) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    config::save_preference(&fixture.panel.path, "font_px", toml_edit::value(22.0)).unwrap();
    config::save_preference(&fixture.panel.path, "pane_gap_px", toml_edit::value(13)).unwrap();
    fixture.panel.refresh(); // Only the final watcher snapshot is delivered.
    fixture.settle();
    assert_eq!(fixture.panel.config.font_px, Some(22.0));
    assert_eq!(fixture.panel.config.pane_gap_px, Some(13));
    assert_eq!(fixture.panel.values["font_px"], toml::Value::Float(22.0));
    assert!(fixture.panel.notice.contains("newer reload"));
}

#[test]
fn stale_draft_rejects_same_field_change_after_watcher_refresh() {
    let mut fixture = Fixture::new("font_px=15.0\n");
    fixture.open_key("font_px");
    fixture.text("18.5");
    config::save_preference(&fixture.panel.path, "font_px", toml_edit::value(22.0)).unwrap();
    fixture.panel.refresh();
    fixture.editor_row(|command| matches!(command, Command::Save));
    fixture.press(NamedKey::Enter);
    let deadline = Instant::now() + Duration::from_secs(5);
    while fixture.panel.pending.is_some() {
        fixture.panel.poll();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        fixture.panel.notice.contains("changed in another editor"),
        "{}",
        fixture.panel.notice
    );
    assert_eq!(
        config::load(&fixture.panel.path).unwrap().font_px,
        Some(22.0)
    );
    assert!(
        matches!(&fixture.panel.focus,Focus::Editing(Editor{draft:Draft::Fields(values),..})if values==&vec![toml::Value::Float(18.5)])
    );
}

#[test]
fn compound_colors_validate_together_and_unrelated_external_edit_survives() {
    let mut fixture=Fixture::new("# keep root\nfuture_setting = { untouched = 73 }\n[theme_overrides]\n# preserve this explanation\nfuture_color = \"#aabbcc\"\n");
    fixture.open_key("theme_overrides.cursor_fg");
    fixture.text("#123456");
    fixture.editor_row(|command| matches!(command, Command::Field(1)));
    fixture.text("#654321");
    config::save_preference(&fixture.panel.path, "pane_gap_px", toml_edit::value(13)).unwrap();
    fixture.save();
    let loaded = config::load(&fixture.panel.path).unwrap();
    let theme = loaded.loaded_theme();
    assert_eq!(theme.cursor_fg, Some([0x12, 0x34, 0x56]));
    assert_eq!(theme.cursor_bg, Some([0x65, 0x43, 0x21]));
    assert_eq!(loaded.pane_gap_px, Some(13));
    fixture.open_key("theme_overrides.cursor_fg");
    fixture.editor_row(|command| matches!(command, Command::Reset));
    fixture.press(NamedKey::Enter);
    fixture.settle();
    let raw = std::fs::read_to_string(&fixture.panel.path).unwrap();
    assert!(raw.contains("# keep root"));
    assert!(raw.contains("# preserve this explanation"));
    assert!(raw.contains("future_color = \"#aabbcc\""));
    let parsed: toml::Value = raw.parse().unwrap();
    assert_eq!(
        parsed["future_setting"]["untouched"],
        toml::Value::Integer(73)
    );
    assert!(parsed["theme_overrides"].get("cursor_fg").is_none());
    assert!(parsed["theme_overrides"].get("cursor_bg").is_none());
}

#[test]
fn ordered_list_actions_keep_values_and_entry_comments() {
    let mut fixture=Fixture::new("font_features = [\n  # ligature explanation\n  \"liga\",\n  # contextual explanation\n  \"calt\",\n]\n");
    fixture.open_key("font_features");
    fixture.editor_row(|command| matches!(command, Command::Later(0)));
    fixture.press(NamedKey::Enter);
    fixture.editor_row(|command| matches!(command, Command::Field(0)));
    fixture.text("-calt");
    fixture.editor_row(|command| matches!(command, Command::Remove(1)));
    fixture.press(NamedKey::Enter);
    fixture.editor_row(|command| matches!(command, Command::Add));
    fixture.press(NamedKey::Enter);
    fixture.editor_row(|command| matches!(command, Command::Field(1)));
    fixture.text("ss01");
    fixture.save();
    assert_eq!(
        config::load(&fixture.panel.path).unwrap().font_features,
        Some(vec!["-calt".into(), "ss01".into()])
    );
    let raw = std::fs::read_to_string(&fixture.panel.path).unwrap();
    assert!(raw.contains("# ligature explanation"));
    assert!(raw.contains("# contextual explanation"));
}

#[test]
fn remote_edit_reorders_and_deletes_records_with_explicit_extension_ownership() {
    let mut fixture=Fixture::new("[[remote]]\nid=\"first\"\nssh=\"host-a\"\nfuture = { color=\"violet\" }\n[[remote]]\nid=\"second\"\nssh=\"host-b\"\nlabel=\"Old label\" # label explanation\n");
    fixture.open_key("remote");
    fixture.editor_row(|command| matches!(command, Command::Later(0)));
    fixture.press(NamedKey::Enter);
    fixture.editor_row(|command| matches!(command, Command::RemoteField(0, 2)));
    fixture.text("New label");
    fixture.save();
    let raw = std::fs::read_to_string(&fixture.panel.path).unwrap();
    let parsed: toml::Value = raw.parse().unwrap();
    assert_eq!(parsed["remote"][0]["id"].as_str(), Some("second"));
    assert_eq!(parsed["remote"][0]["label"].as_str(), Some("New label"));
    assert_eq!(
        parsed["remote"][1]["future"]["color"].as_str(),
        Some("violet")
    );
    assert!(raw.contains("# label explanation"));
    fixture.open_key("remote");
    fixture.editor_row(|command| matches!(command, Command::Remove(0)));
    fixture.press(NamedKey::Enter);
    fixture.save();
    let loaded = config::load(&fixture.panel.path).unwrap();
    let entries = loaded.remote.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "first");
    let raw: toml::Value = std::fs::read_to_string(&fixture.panel.path)
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(raw["remote"][0]["future"]["color"].as_str(), Some("violet"));
}

#[test]
fn invalid_known_values_leave_disk_and_draft_intact() {
    for (key, input) in [
        ("font_px", "9999"),
        ("focus_border_animation_ms", "1"),
        ("theme_overrides.default_fg", "invalid-color"),
        ("font_features", "invalid-tag"),
    ] {
        let mut fixture = Fixture::new("");
        let before = std::fs::read_to_string(&fixture.panel.path).unwrap();
        fixture.open_key(key);
        if key == "font_features" {
            fixture.editor_row(|command| matches!(command, Command::Add));
            fixture.press(NamedKey::Enter);
            fixture.editor_row(|command| matches!(command, Command::Field(0)));
        }
        fixture.text(input);
        fixture.editor_row(|command| matches!(command, Command::Save));
        fixture.press(NamedKey::Enter);
        let deadline = Instant::now() + Duration::from_secs(5);
        while fixture.panel.pending.is_some() {
            fixture.panel.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            fixture.panel.notice.starts_with("Could not save:"),
            "{key}: {}",
            fixture.panel.notice
        );
        assert_eq!(
            std::fs::read_to_string(&fixture.panel.path).unwrap(),
            before,
            "{key}"
        );
        assert!(matches!(fixture.panel.focus, Focus::Editing(_)));
    }
}

#[test]
fn legacy_autosave_writer_keeps_inline_extensions_and_reset_keeps_comments() {
    let fixture=Fixture::new("spaces = { autosave = false, future_policy = \"keep\" } # inline explanation\n# font explanation\nfont_features = [\n  # entry explanation\n  \"liga\",\n]\n");
    config::save_spaces_autosave(&fixture.panel.path, true).unwrap();
    config::clear_preference(&fixture.panel.path, "font_features").unwrap();
    let raw = std::fs::read_to_string(&fixture.panel.path).unwrap();
    let values: toml::Value = raw.parse().unwrap();
    assert_eq!(values["spaces"]["autosave"], toml::Value::Boolean(true));
    assert_eq!(values["spaces"]["future_policy"].as_str(), Some("keep"));
    assert!(values.get("font_features").is_none());
    for comment in [
        "# inline explanation",
        "# font explanation",
        "# entry explanation",
    ] {
        assert!(raw.contains(comment), "lost {comment}: {raw}");
    }
}

#[test]
fn host_input_adapter_captures_paste_chord_and_pastes_only_in_text() {
    let mut fixture = Fixture::new("[keys]\ncopy = []\n");
    fixture.open_key("keys.copy");
    fixture.editor_row(|command| matches!(command, Command::Add));
    fixture.press(NamedKey::Enter);
    fixture.editor_row(|command| matches!(command, Command::Field(0)));
    fixture.press(NamedKey::Enter);
    assert_eq!(
        fixture
            .panel
            .input_key(&Key::Character("v".into()), ModifiersState::CONTROL, false),
        InputResult::Consumed
    );
    fixture.save();
    let loaded = serde_json::to_value(config::load(&fixture.panel.path).unwrap()).unwrap();
    assert_eq!(loaded["keys"]["copy"], serde_json::json!(["ctrl+v"]));
    fixture.open_key("walkthrough_voice");
    fixture.press(NamedKey::Enter);
    assert_eq!(
        fixture
            .panel
            .input_key(&Key::Character("v".into()), ModifiersState::CONTROL, false),
        InputResult::Paste
    );
    fixture.panel.paste("clipboard voice");
    fixture.press(NamedKey::Enter);
    fixture.save();
    assert_eq!(
        config::load(&fixture.panel.path)
            .unwrap()
            .walkthrough_voice
            .as_deref(),
        Some("clipboard voice")
    );
}

#[test]
fn host_reload_boundary_updates_saved_startup_values_before_effective_dedup() {
    let mut fixture = Fixture::new("async_file_writes=false\n");
    let running = config::load(&fixture.panel.path).unwrap();
    config::save_preference(
        &fixture.panel.path,
        "async_file_writes",
        toml_edit::value(true),
    )
    .unwrap();
    let newest = config::load(&fixture.panel.path).unwrap();
    assert!(
        crate::prepare_config_reload(newest, &running, std::iter::once(&mut fixture.panel))
            .is_none()
    );
    assert_eq!(fixture.panel.config.async_file_writes, Some(true));
    #[cfg(target_os = "macos")]
    {
        config::save_preference(
            &fixture.panel.path,
            "macos_present",
            toml_edit::value("iosurface"),
        )
        .unwrap();
        let newest = config::load(&fixture.panel.path).unwrap();
        assert!(crate::prepare_config_reload(
            newest,
            &running,
            std::iter::once(&mut fixture.panel)
        )
        .is_none());
        assert_eq!(
            fixture.panel.config.macos_present.as_deref(),
            Some("iosurface")
        );
    }
    config::save_preference(&fixture.panel.path, "font_px", toml_edit::value(22.0)).unwrap();
    let newest = config::load(&fixture.panel.path).unwrap();
    let effective =
        crate::prepare_config_reload(newest, &running, std::iter::once(&mut fixture.panel))
            .unwrap();
    assert_eq!(effective.font_px, Some(22.0));
    assert_eq!(effective.async_file_writes, Some(false));
    assert_eq!(fixture.panel.config.async_file_writes, Some(true));
}

#[test]
fn host_settings_entry_keeps_blocking_prompt_and_releases_rail_editor() {
    for (session, restore) in [(true, false), (false, true), (false, false)] {
        let mut rail = crate::space_rail::SpaceRail::new(Some("sample".into()));
        rail.focus = Some(0);
        rail.keyboard = true;
        rail.edit = Some(crate::space_rail::RailEdit {
            target: Some(0),
            buffer: "unsaved name".into(),
            selected: true,
        });
        let opened = prepare_entry(session, restore, &mut rail);
        if session || restore {
            assert!(!opened);
            assert_eq!(rail.edit.unwrap().buffer, "unsaved name");
        } else {
            assert!(opened);
            assert!(rail.edit.is_none());
            assert!(rail.focus.is_none());
            assert!(!rail.keyboard);
        }
        assert_eq!(rail.current.as_deref(), Some("sample"));
    }
}

#[test]
fn settings_painters_keep_selected_rows_visible_and_clickable_in_both_chromes() {
    use crate::raster::{FontMetrics, OverlaySurface, PaletteFrame, PaletteSection};
    let font = FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = crate::theme::shipped_default();
    let mut fixture = Fixture::new("font_px=18.5\n");
    for editor in [false, true] {
        if editor {
            fixture.open_key("font_px");
        }
        let (header, rows) = fixture.panel.rows();
        assert_eq!(
            rows[fixture.panel.selected()].name,
            if editor { "Value: 18.5" } else { "Appearance" }
        );
        for graphite in [false, true] {
            let sections = [PaletteSection {
                header: &header,
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: Panel::layout_mode(),
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected: fixture.panel.selected(),
                scroll: 0,
                detail: None,
                footer: "↑/↓ rows · ←/→ section or value · Enter edit/reset · Escape back",
            };
            let (width, height) = (1200, 800);
            let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
            let layout = crate::paint_palette_overlay(
                &font,
                &theme,
                crate::mux::ChromeGeom {
                    graphite,
                    scale_milli: 1000,
                },
                [0x62, 0xa8, 0xff],
                &frame,
                OverlaySurface::default(),
                &mut pixels,
                width,
                height,
            )
            .expect("settings paints");
            let row = layout
                .rows
                .iter()
                .find(|row| row.global == fixture.panel.selected())
                .expect("selected setting is visible");
            assert_eq!(
                crate::raster::palette_hit(
                    &layout,
                    layout.panel_x + layout.panel_w / 2,
                    row.y + layout.geom.row_pitch_px / 2
                ),
                Some(fixture.panel.selected())
            );
            let mut blank_rows = rows.clone();
            blank_rows[fixture.panel.selected()].name.clear();
            let blank_sections = [PaletteSection {
                header: &header,
                subtitle: "",
                rows: &blank_rows,
            }];
            let blank_frame = PaletteFrame {
                sections: &blank_sections,
                ..frame
            };
            let mut blank_pixels =
                vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
            crate::paint_palette_overlay(
                &font,
                &theme,
                crate::mux::ChromeGeom {
                    graphite,
                    scale_milli: 1000,
                },
                [0x62, 0xa8, 0xff],
                &blank_frame,
                OverlaySurface::default(),
                &mut blank_pixels,
                width,
                height,
            )
            .unwrap();
            let band = row.y * width..(row.y + layout.geom.row_pitch_px).min(height) * width;
            assert!(
                pixels[band.clone()] != blank_pixels[band],
                "selected label paints visible glyphs"
            );
            if let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_SETTINGS") {
                let dir = PathBuf::from(dir);
                std::fs::create_dir_all(&dir).unwrap();
                crate::write_present_png(
                    &dir.join(format!(
                        "{}-{}.png",
                        if graphite { "graphite" } else { "classic" },
                        if editor { "font-size" } else { "sections" }
                    )),
                    &pixels,
                    width as u32,
                    height as u32,
                )
                .unwrap();
            }
        }
    }
}

#[test]
fn root_rows_show_saved_values_and_put_help_in_detail_card() {
    let mut fixture = Fixture::new("focus_border_animation_ms=850\n");
    let rows = fixture.panel.rows().1;
    let index = rows
        .iter()
        .position(|row| row.name == "Focus border animation ms")
        .unwrap();
    let row = &rows[index];
    assert_eq!(row.describe, "850");
    assert!(!row.describe.contains("Live after config reload"));

    fixture.panel.select(index);
    let detail = fixture
        .panel
        .detail()
        .expect("detail card for selected row");
    assert_eq!(detail.name, "Focus border animation ms");
    assert!(detail.text.contains("Light-cycle"), "{}", detail.text);
    let meta = detail.meta_line.as_deref().unwrap_or("");
    assert!(meta.contains("Live after config reload"), "{meta}");
    assert!(meta.contains("key: focus_border_animation_ms"), "{meta}");
}

#[test]
fn appearance_rows_put_animation_controls_next_to_focus_border() {
    use crate::raster::{
        FontMetrics, OverlaySurface, PaletteFrame, PaletteLayoutMode, PaletteSection,
    };
    let mut fixture = Fixture::new("");
    // Walk sections like open_key, but stop with the animation row focused
    // instead of opening its editor.
    let mut focused = None;
    'sections: for _ in 0..Section::ALL.len() {
        let indices = fixture.panel.indices();
        if let Some(row) = indices
            .iter()
            .position(|&index| fixture.panel.controls[index].key() == "focus_border_animation")
        {
            fixture.press(NamedKey::ArrowDown);
            while let Focus::Rows(current) = fixture.panel.focus {
                if current == 0 {
                    break;
                }
                fixture.press(NamedKey::ArrowUp);
            }
            if matches!(fixture.panel.focus, Focus::Sections) {
                fixture.press(NamedKey::ArrowDown);
            }
            let current = match fixture.panel.focus {
                Focus::Rows(row) => row,
                _ => panic!("row focus"),
            };
            for _ in row..current {
                fixture.press(NamedKey::ArrowUp);
            }
            for _ in current..row {
                fixture.press(NamedKey::ArrowDown);
            }
            focused = Some(row);
            break 'sections;
        }
        fixture.press(NamedKey::ArrowRight);
    }
    let focused = focused.expect("animation control is reachable");
    let (header, rows) = fixture.panel.rows();
    assert_eq!(header, "SETTINGS — Appearance (1 / 14)");
    // Root row 0 is the section label; setting rows follow in control order.
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    let border = names
        .iter()
        .position(|name| *name == "Focus border")
        .expect("border color row");
    assert_eq!(
        &names[border..border + 4],
        [
            "Focus border",
            "Focus border animation",
            "Focus border animation ms",
            "Focus border animation head"
        ],
        "animation controls sit directly after the border color"
    );
    assert_eq!(fixture.panel.selected(), focused + 1);
    assert_eq!(names[focused + 1], "Focus border animation");
    // Unset keys show their resolved built-in defaults (never "Default / inherit").
    for offset in 1..=3 {
        assert!(
            rows[border + offset].describe.ends_with("(default)"),
            "fresh config row {}: {}",
            names[border + offset],
            rows[border + offset].describe
        );
        assert!(
            !rows[border + offset].describe.contains("Default / inherit"),
            "fresh config row {}: {}",
            names[border + offset],
            rows[border + offset].describe
        );
    }
    // Cycling from the unset default steps from light-cycle, so the first
    // Enter turns the sweep off and persists it; the next turns it back on.
    fixture.press(NamedKey::Enter);
    fixture.settle();
    let loaded = config::load(&fixture.panel.path).unwrap();
    assert_eq!(
        loaded.focus_border_animation,
        Some(crate::config::FocusBorderAnimation::None),
        "first Enter from the on-by-default state writes none"
    );
    assert!(!loaded.light_cycle());
    fixture.press(NamedKey::Enter);
    fixture.settle();
    let loaded = config::load(&fixture.panel.path).unwrap();
    assert_eq!(
        loaded.focus_border_animation,
        Some(crate::config::FocusBorderAnimation::LightCycle)
    );
    assert!(loaded.light_cycle());
    let (_, rows) = fixture.panel.rows();
    assert!(
        rows[border + 1].describe.starts_with("light-cycle"),
        "saved value shows on the row: {}",
        rows[border + 1].describe
    );

    if let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_SETTINGS") {
        let font = FontMetrics::load_with(15.0, None, &[]).unwrap();
        let theme = crate::theme::shipped_default();
        for graphite in [false, true] {
            let sections = [PaletteSection {
                header: &header,
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: PaletteLayoutMode::FixedHeight,
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected: fixture.panel.selected(),
                scroll: 0,
                detail: None,
                footer: "↑/↓ rows · ←/→ section or value · Enter edit/reset · Escape back",
            };
            let (width, height) = (1200, 800);
            let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
            let layout = crate::paint_palette_overlay(
                &font,
                &theme,
                crate::mux::ChromeGeom {
                    graphite,
                    scale_milli: 1000,
                },
                [0x62, 0xa8, 0xff],
                &frame,
                OverlaySurface::default(),
                &mut pixels,
                width,
                height,
            )
            .expect("settings paints");
            assert!(
                layout
                    .rows
                    .iter()
                    .any(|row| row.global == fixture.panel.selected()),
                "selected animation row is visible"
            );
            let dir = PathBuf::from(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            crate::write_present_png(
                &dir.join(format!(
                    "{}-focus-animation.png",
                    if graphite { "graphite" } else { "classic" }
                )),
                &pixels,
                width as u32,
                height as u32,
            )
            .unwrap();
        }
    }
}

#[test]
fn stepping_an_extreme_integer_clamps_instead_of_overflowing() {
    let mut fixture = Fixture::new("");
    fixture.open_key("panes");
    fixture.text("9223372036854775807");
    fixture.press(NamedKey::ArrowRight);
    fixture.save();
    let saved = std::fs::read_to_string(&fixture.panel.path).unwrap();
    assert!(saved.contains("panes = 8"), "{saved}");

    fixture.open_key("panes");
    fixture.text("-9223372036854775808");
    fixture.press(NamedKey::ArrowLeft);
    fixture.save();
    let saved = std::fs::read_to_string(&fixture.panel.path).unwrap();
    assert!(saved.contains("panes = 1"), "{saved}");
}

/// Lay out every section the way the host paints the panel and report, per section, the
/// panel's left edge and width and the label column (cells for the cell painter, pixels
/// for Graphite).
fn section_geometry(
    mode: impl Fn() -> crate::raster::PaletteLayoutMode,
    cols: usize,
    rows: usize,
) -> Vec<(&'static str, usize, usize, usize, usize)> {
    use crate::raster::{FontMetrics, PaletteFrame, PaletteSection};
    let mut fixture = Fixture::new("");
    let panel = &mut fixture.panel;
    let font = FontMetrics::load(14.0).expect("bundled font");
    let chrome = crate::mux::ChromeGeom {
        graphite: true,
        scale_milli: 1000,
    };
    let (width, height) = (cols * font.cell_w, rows * font.cell_h);
    Section::ALL
        .iter()
        .enumerate()
        .map(|(index, section)| {
            panel.section = index;
            let (header, rows) = panel.rows();
            let sections = [PaletteSection {
                header: &header,
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: mode(),
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected: 0,
                scroll: 0,
                detail: None,
                footer: "↑/↓ rows · ←/→ section or value · Enter edit/reset · Escape back",
            };
            let layout = crate::raster::palette_layout(&font, &frame, width, height)
                .expect("panel fits the window");
            let inner = layout
                .geom
                .width_cells
                .saturating_sub(layout.geom.inset_cells * 2);
            (
                section.label(),
                layout.panel_x,
                layout.panel_w,
                crate::raster::palette_label_cells(&frame, layout.geom, inner),
                crate::graphite_overlays::palette_label_width(
                    &frame,
                    chrome,
                    chrome.px(13.0) as f32,
                ),
            )
        })
        .collect()
}

#[test]
fn the_settings_panel_and_its_label_column_keep_one_width_in_every_section() {
    use crate::raster::PaletteLayoutMode;
    let fixed = Panel::layout_mode;
    // A wide window, a default 80x24 terminal and a narrow one.
    for (cols, rows) in [(200, 50), (80, 24), (48, 20)] {
        let geometry = section_geometry(fixed, cols, rows);
        let first = geometry[0];
        for each in &geometry {
            assert_eq!(
                (each.1, each.2, each.3, each.4),
                (first.1, first.2, first.3, first.4),
                "{cols}x{rows}: {} moved the panel or its label column",
                each.0
            );
        }
    }
    // Fitting the rows, as before, moves both between sections; the fixed panel is
    // what keeps them still.
    let fitted = section_geometry(|| PaletteLayoutMode::FixedHeight, 200, 50);
    assert!(fitted.iter().any(|each| each.2 != fitted[0].2));
    assert!(fitted.iter().any(|each| each.3 != fitted[0].3));
    assert!(fitted.iter().any(|each| each.4 != fitted[0].4));
}

#[test]
fn the_label_column_fits_the_longest_built_in_label() {
    let widest = Panel::widest_label();
    let labels = controls::catalog()
        .into_iter()
        .map(|control| control.label)
        .chain(
            Section::ALL
                .iter()
                .map(|section| section.label().to_owned()),
        )
        .collect::<Vec<_>>();
    assert!(labels.iter().any(|label| label == widest));
    let cells = crate::raster::text_cells(widest);
    assert!(labels
        .iter()
        .all(|label| crate::raster::text_cells(label) <= cells));
    // At a wide window the column is exactly that label's width in every section.
    let geometry = section_geometry(Panel::layout_mode, 200, 50);
    assert!(geometry.iter().all(|each| each.3 == cells));
}

/// The rightmost column with ink in the given row's band, in pixels.
fn ink_right(pixels: &[u32], width: usize, top: usize, height: usize, background: &[u32]) -> usize {
    (top..top + height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|&(x, y)| pixels[y * width + x] != background[y * width + x])
        .map(|(x, _)| x)
        .max()
        .unwrap_or(0)
}

#[test]
fn a_label_longer_than_the_column_is_cut_at_its_edge_in_both_painters() {
    use crate::raster::{FontMetrics, OverlaySurface, PaletteFrame, PaletteSection};
    let font = FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = crate::theme::shipped_default();
    let widest = Panel::widest_label();
    let long = format!("org.example.{}", "very-long-plug-in-name-".repeat(4));
    assert!(crate::raster::text_cells(&long) > 2 * crate::raster::text_cells(widest));
    let (width, height) = (1400, 820);
    for graphite in [false, true] {
        // The right edge of the second row's label, with no description beside it.
        let paint = |label: &str| {
            let rows = vec![
                PaletteRow::plain("Plug-ins".into(), String::new(), String::new()),
                PaletteRow::plain(label.to_owned(), String::new(), String::new()),
            ];
            let sections = [PaletteSection {
                header: "SETTINGS — Plug-ins",
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: Panel::layout_mode(),
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected: 0,
                scroll: 0,
                detail: None,
                footer: "",
            };
            let paint_rows = |rows: &[PaletteRow]| {
                let sections = [PaletteSection {
                    rows,
                    ..sections[0]
                }];
                let mut pixels =
                    vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
                let layout = crate::paint_palette_overlay(
                    &font,
                    &theme,
                    crate::mux::ChromeGeom {
                        graphite,
                        scale_milli: 1000,
                    },
                    [0x62, 0xa8, 0xff],
                    &PaletteFrame {
                        sections: &sections,
                        ..frame
                    },
                    OverlaySurface::default(),
                    &mut pixels,
                    width,
                    height,
                )
                .expect("panel paints");
                (pixels, layout)
            };
            let (pixels, layout) = paint_rows(&rows);
            let mut blank = rows.clone();
            blank[1].name.clear();
            let (background, _) = paint_rows(&blank);
            let row = layout.rows.iter().find(|row| row.global == 1).unwrap();
            ink_right(&pixels, width, row.y, layout.geom.row_pitch_px, &background)
        };
        let fits = paint(widest);
        let cut = paint(&long);
        let chrome = if graphite { "Graphite" } else { "cell" };
        // The cut label ends at the column edge: no further right than the widest
        // built-in label plus one ellipsis.
        assert!(cut > fits / 2, "{chrome}: the long label painted nothing");
        assert!(
            cut <= fits + font.cell_w,
            "{chrome}: a long label ran to x {cut}, past the column that ends near x {fits}"
        );
    }
}

/// Paint three sections, before and after the fixed panel, through the host's palette
/// painter when `PRISMATTYC_SETTINGS_WIDTH_SHOTS` names a directory. "Before" is the
/// fixed-height, fit-to-rows layout the host used for settings until now.
#[test]
fn settings_width_review_captures() {
    use crate::raster::{
        FontMetrics, OverlaySurface, PaletteFrame, PaletteLayoutMode, PaletteSection,
    };
    let Some(dir) = std::env::var_os("PRISMATTYC_SETTINGS_WIDTH_SHOTS").map(PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let font = FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = crate::theme::shipped_default();
    let mut fixture = Fixture::new("");
    let (width, height) = (1400, 820);
    for (name, mode) in [
        ("before", PaletteLayoutMode::FixedHeight),
        ("after", Panel::layout_mode()),
    ] {
        for label in ["Accessibility", "Remote destinations", "Multiplexer"] {
            fixture.panel.section = Section::ALL
                .iter()
                .position(|section| section.label() == label)
                .unwrap();
            let (header, rows) = fixture.panel.rows();
            let sections = [PaletteSection {
                header: &header,
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: mode,
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected: 0,
                scroll: 0,
                detail: None,
                footer: "↑/↓ rows · ←/→ section or value · Enter edit/reset · Escape back",
            };
            let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
            crate::paint_palette_overlay(
                &font,
                &theme,
                crate::mux::ChromeGeom {
                    graphite: true,
                    scale_milli: 1000,
                },
                [0x62, 0xa8, 0xff],
                &frame,
                OverlaySurface::default(),
                &mut pixels,
                width,
                height,
            )
            .expect("settings paints");
            let file = label.to_lowercase().replace(' ', "-");
            crate::write_present_png(
                &dir.join(format!("{name}-{file}.png")),
                &pixels,
                width as u32,
                height as u32,
            )
            .unwrap();
        }
    }
}

#[test]
fn remapped_settings_keys_act_and_the_old_keys_do_not() {
    use crate::keybind::{action_in, keymap_from_contexts, Context};
    let keymap = keymap_from_contexts("[key_contexts.settings]\nright = \"l\"\ncancel = \"q\"\n");
    let mut fixture = Fixture::new("");
    let none = ModifiersState::empty();
    let press = |panel: &mut Panel, key: Key, mods: ModifiersState| {
        let actions = (
            action_in(&keymap, Context::Settings, &key, mods),
            action_in(&keymap, Context::Text, &key, mods),
        );
        panel.key_resolved(&key, mods, false, actions)
    };
    let start = fixture.panel.section;
    assert!(!press(&mut fixture.panel, Key::Character("l".into()), none));
    assert_ne!(fixture.panel.section, start, "L moves to the next section");
    let moved = fixture.panel.section;
    assert!(!press(
        &mut fixture.panel,
        Key::Named(NamedKey::ArrowRight),
        none
    ));
    assert_eq!(fixture.panel.section, moved, "Right no longer moves");
    assert!(
        !press(&mut fixture.panel, Key::Named(NamedKey::Escape), none),
        "Escape no longer closes Settings"
    );
    assert!(
        press(&mut fixture.panel, Key::Character("q".into()), none),
        "Q closes it"
    );
}

#[test]
fn settings_panel_defaults_on_and_only_explicit_false_falls_back() {
    let mut fixture = Fixture::new("");
    // Overwrite config without settings_panel so the omitted-key default is exercised.
    std::fs::write(&fixture.panel.path, "tab_strip = \"auto\"\n").unwrap();
    fixture.panel.refresh();
    assert_eq!(fixture.panel.config.settings_panel, None);

    // Saving an unrelated setting while settings_panel is omitted must NOT disable Full Settings.
    fixture.open_key("tab_strip");
    fixture.press(NamedKey::ArrowRight);
    fixture.editor_row(|command| matches!(command, Command::Save));
    fixture.press(NamedKey::Enter);
    assert!(
        !fixture.settle_disabled(),
        "omitted settings_panel must default to true and keep Full Settings open"
    );

    // Explicitly setting settings_panel = false must request fallback to the compact menu.
    fixture.open_key("settings_panel");
    fixture.press(NamedKey::ArrowLeft);
    fixture.editor_row(|command| matches!(command, Command::Save));
    fixture.press(NamedKey::Enter);
    assert!(
        fixture.settle_disabled(),
        "explicit settings_panel = false must fall back to the compact menu"
    );
}

#[test]
fn keybindings_section_labels_use_sentence_case() {
    let mut fixture = Fixture::new("");
    fixture.panel.section = controls::Section::ALL
        .iter()
        .position(|section| *section == controls::Section::Keybindings)
        .expect("Keybindings section");
    let (_, rows) = fixture.panel.rows();
    assert!(rows.len() > 1, "expected keybinding controls");
    for row in rows.iter().skip(1) {
        assert!(
            !row.name.contains('_'),
            "keybinding label {:?} must not contain underscores",
            row.name
        );
        assert!(
            row.name.chars().next().is_some_and(char::is_uppercase),
            "keybinding label {:?} must use Sentence case",
            row.name
        );
    }
    assert!(rows.iter().any(|row| row.name == "Split right"));
    assert!(rows.iter().any(|row| row.name == "Check plug-ins"));
}

#[test]
fn detail_editor_header_and_footer_are_context_aware_and_plugins_keeps_section_hint() {
    let mut fixture = Fixture::new("font_px = 16.0\n");

    // Section focus mentions sections in footer.
    let root_footer = fixture.panel.footer();
    assert!(root_footer.contains("sections"), "{root_footer}");

    // Row focus on a steppable setting omits sections and describes value adjustment.
    let none = ModifiersState::empty();
    assert!(!fixture
        .panel
        .key(&Key::Named(NamedKey::ArrowDown), none, false));
    assert!(matches!(fixture.panel.focus, Focus::Rows(0)));
    let row_footer = fixture.panel.footer();
    assert!(!row_footer.contains("section"), "{row_footer}");
    assert!(row_footer.contains("←/→ value"), "{row_footer}");
    assert!(!fixture
        .panel
        .key(&Key::Named(NamedKey::Escape), none, false));
    assert!(matches!(fixture.panel.focus, Focus::Sections));

    // Row focus on a non-steppable setting (e.g. Keybindings) omits sections and Left/Right.
    let keys_idx = controls::Section::ALL
        .iter()
        .position(|section| *section == controls::Section::Keybindings)
        .expect("Keybindings section");
    fixture.panel.section = keys_idx;
    fixture.panel.focus = Focus::Rows(0);
    let key_row_footer = fixture.panel.footer();
    assert!(!key_row_footer.contains("section"), "{key_row_footer}");
    assert!(!key_row_footer.contains("←/→"), "{key_row_footer}");

    // Detail editor header does not repeat nav hints, and footer omits sections.
    fixture.open_key("font_px");
    let (editor_header, _) = fixture.panel.rows();
    assert_eq!(editor_header, "Font px");
    let editor_footer = fixture.panel.footer();
    assert!(!editor_footer.contains("section"), "{editor_footer}");
    assert!(editor_footer.contains("value"), "{editor_footer}");

    // Text-field editing mode has its own context-aware footer.
    assert!(!fixture.panel.key(&Key::Named(NamedKey::Enter), none, false));
    let text_footer = fixture.panel.footer();
    assert!(!text_footer.contains("section"), "{text_footer}");
    assert!(text_footer.contains("caret"), "{text_footer}");
    assert!(!fixture
        .panel
        .key(&Key::Named(NamedKey::Escape), none, false));
    assert!(!fixture
        .panel
        .key(&Key::Named(NamedKey::Escape), none, false));

    // Key-capture mode has its own context-aware footer.
    fixture.open_key("keys.find");
    assert!(!fixture.panel.key(&Key::Named(NamedKey::Enter), none, false));
    let capture_footer = fixture.panel.footer();
    assert!(!capture_footer.contains("section"), "{capture_footer}");
    assert!(capture_footer.contains("chord"), "{capture_footer}");
    assert!(!fixture
        .panel
        .key(&Key::Named(NamedKey::Escape), none, false));
    assert!(!fixture
        .panel
        .key(&Key::Named(NamedKey::Escape), none, false));

    // Plug-ins row 0 keeps the section + plug-ins hint when idle, and omits raw Unix socket paths.
    let plugins_idx = controls::Section::ALL
        .iter()
        .position(|section| *section == controls::Section::Plugins)
        .expect("Plugins section");
    let mut idle_fixture = Fixture::new("");
    idle_fixture.panel.section = plugins_idx;
    idle_fixture.panel.focus = Focus::Sections;
    let (_, idle_plugin_rows) = idle_fixture.panel.rows();
    assert!(
        idle_plugin_rows[0].describe.contains("←/→ sections")
            && idle_plugin_rows[0].describe.contains("↓ plug-ins"),
        "Plug-ins row 0 must keep section and plug-ins hints: {:?}",
        idle_plugin_rows[0].describe
    );
    fixture.panel.section = plugins_idx;
    fixture.panel.focus = Focus::Sections;
    fixture.panel.plugins.bind(
        Some(PathBuf::from("/tmp/test-pmux.sock")),
        std::sync::Arc::new(|| {}),
    );
    let (_, plugin_rows) = fixture.panel.rows();
    assert!(
        plugin_rows[0].describe.contains("←/→ sections"),
        "Plug-ins row 0 must keep section hint: {:?}",
        plugin_rows[0].describe
    );
    assert!(
        plugin_rows
            .iter()
            .all(|row| !row.describe.contains("test-pmux.sock")
                && !row.name.contains("test-pmux.sock")),
        "raw Unix socket path must not appear at top level of Plug-ins: {plugin_rows:?}"
    );
    // Row focus inside Plug-ins omits both section navigation and Left/Right hints.
    fixture.panel.focus = Focus::Rows(0);
    let plugin_row_footer = fixture.panel.footer();
    assert!(
        !plugin_row_footer.contains("section"),
        "{plugin_row_footer}"
    );
    assert!(!plugin_row_footer.contains("←/→"), "{plugin_row_footer}");
}

#[test]
fn legacy_autosave_override_is_under_advanced_not_spaces() {
    let mut fixture = Fixture::new("");
    let spaces_idx = controls::Section::ALL
        .iter()
        .position(|section| *section == controls::Section::Spaces)
        .expect("Spaces section");
    let advanced_idx = controls::Section::ALL
        .iter()
        .position(|section| *section == controls::Section::Advanced)
        .expect("Advanced section");

    fixture.panel.section = spaces_idx;
    let (_, spaces_rows) = fixture.panel.rows();
    assert!(
        spaces_rows
            .iter()
            .all(|row| row.name != "Legacy autosave override"),
        "Spaces section should not list Legacy autosave override: {spaces_rows:?}"
    );
    assert!(
        spaces_rows.iter().any(|row| row.name == "Spaces autosave"),
        "Spaces section keeps primary Spaces autosave control"
    );

    fixture.panel.section = advanced_idx;
    let (_, advanced_rows) = fixture.panel.rows();
    assert!(
        advanced_rows
            .iter()
            .any(|row| row.name == "Legacy autosave override"),
        "Advanced section owns Legacy autosave override"
    );
}

#[test]
fn effective_values_swatches_and_detail_card_cover_defaults_without_boilerplate() {
    use crate::raster::{FontMetrics, OverlaySurface, PaletteFrame, PaletteSection};

    let mut fixture = Fixture::new("");

    // Appearance: chrome_style & focus_border show real defaults + focus border swatch.
    let (_, appearance_rows) = fixture.panel.rows();
    for row in appearance_rows.iter().skip(1) {
        assert!(
            !row.describe.contains("Default / inherit"),
            "row {} still shows Default / inherit: {}",
            row.name,
            row.describe
        );
        assert!(
            !row.describe.contains("Live after config reload"),
            "row {} still has timing boilerplate in middle column: {}",
            row.name,
            row.describe
        );
        assert!(
            !row.describe
                .contains("Enter cycles; Shift+Enter opens editor"),
            "row {} still has interaction boilerplate in middle column: {}",
            row.name,
            row.describe
        );
    }
    let focus_row = appearance_rows
        .iter()
        .find(|row| row.name == "Focus border")
        .unwrap();
    assert_eq!(focus_row.describe, "blue (default)");
    assert_eq!(
        focus_row.swatches[0],
        Some(crate::raster::focus_border_rgb(
            crate::raster::DEFAULT_FOCUS_BORDER_INDEX
        ))
    );
    let bg_opacity_row = appearance_rows
        .iter()
        .find(|row| row.name == "Background opacity")
        .unwrap();
    assert_eq!(bg_opacity_row.describe, "0.35 (default)");

    // Layout: layout shows "bars (default)" and detail card has full untruncated help + timing + hint.
    fixture.panel.section = Section::ALL
        .iter()
        .position(|s| *s == Section::Layout)
        .unwrap();
    let (_, layout_rows) = fixture.panel.rows();
    let layout_idx = layout_rows
        .iter()
        .position(|row| row.name == "Layout" && row.chord_label == "bars | sidebar")
        .unwrap();
    assert_eq!(layout_rows[layout_idx].describe, "bars (default)");
    fixture.panel.select(layout_idx);
    let layout_detail = fixture.panel.detail().expect("Layout detail card");
    assert_eq!(layout_detail.name, "Layout");
    assert!(
        layout_detail.text.contains("Chrome arrangement"),
        "{}",
        layout_detail.text
    );
    let layout_meta = layout_detail.meta_line.as_deref().unwrap_or("");
    assert!(
        layout_meta.contains("Live after config reload"),
        "{layout_meta}"
    );
    assert!(layout_meta.contains("Enter cycles"), "{layout_meta}");
    assert!(layout_meta.contains("Shift+Enter"), "{layout_meta}");
    assert!(layout_meta.contains("key: layout"), "{layout_meta}");

    // Keybindings: default bound action shows chord label + (default); unbound shows unbound (default).
    fixture.panel.section = Section::ALL
        .iter()
        .position(|s| *s == Section::Keybindings)
        .unwrap();
    let (_, key_rows) = fixture.panel.rows();
    let split_right = key_rows
        .iter()
        .find(|row| row.name == "Split right")
        .unwrap();
    let expected_chord =
        crate::keybind::KeyMap::default().label(crate::keybind::Action::SplitRight);
    assert_eq!(split_right.describe, format!("{expected_chord} (default)"));
    let unbound_row = key_rows
        .iter()
        .find(|row| row.name == "Bar color previous")
        .unwrap();
    assert_eq!(unbound_row.describe, "unbound (default)");

    // Theme colors: default color rows show RGB swatch + #hex (default) and paint the swatch pixels.
    fixture.panel.section = Section::ALL
        .iter()
        .position(|s| *s == Section::Colors)
        .unwrap();
    let (header, color_rows) = fixture.panel.rows();
    let fg_row = color_rows
        .iter()
        .find(|row| row.name == "Default fg")
        .unwrap();
    let theme = fixture.panel.config.loaded_theme();
    let expected_hex = format!(
        "#{:02x}{:02x}{:02x} (default)",
        theme.default_fg[0], theme.default_fg[1], theme.default_fg[2]
    );
    assert_eq!(fg_row.describe, expected_hex);
    assert_eq!(fg_row.swatches, [Some(theme.default_fg), None]);

    // Verify both Classic and Graphite paint the swatch RGB pixels and detail card cleanly.
    let font = FontMetrics::load_with(15.0, None, &[]).unwrap();
    fixture.panel.select(1);
    let detail = fixture.panel.detail().unwrap();
    let sections = [PaletteSection {
        header: &header,
        subtitle: "",
        rows: &color_rows,
    }];
    let frame = PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&detail),
        footer: fixture.panel.footer(),
    };
    let (width, height) = (1280usize, 800usize);
    let target_swatch = crate::raster::pack_argb(255, theme.default_fg);
    for graphite in [false, true] {
        let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
        let layout = crate::paint_palette_overlay(
            &font,
            &theme,
            crate::mux::ChromeGeom {
                graphite,
                scale_milli: 1000,
            },
            [0x62, 0xa8, 0xff],
            &frame,
            OverlaySurface::default(),
            &mut pixels,
            width,
            height,
        )
        .expect("settings paints");
        assert!(layout.detail_y.is_some() && !layout.detail_hidden);
        assert!(
            pixels.contains(&target_swatch),
            "swatch pixel for default_fg must be painted (graphite={graphite})"
        );
    }
}

#[test]
fn section_tabs_show_all_14_sections_and_jump_in_one_step() {
    let mut fixture = Fixture::new("");
    let (chips, active) = fixture.panel.section_chips().expect("section chips");
    assert_eq!(chips.len(), 14);
    assert_eq!(active, 0);
    assert_eq!(fixture.panel.rows().0, "SETTINGS — Appearance (1 / 14)");

    // Paint both Classic and Graphite and confirm all 14 tabs are laid out and hit-testable.
    let font = crate::FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = fixture.panel.config.loaded_theme();
    let (header, rows) = fixture.panel.rows();
    let detail = fixture.panel.detail().unwrap();
    let sections = [crate::PaletteSection {
        header: &header,
        subtitle: "",
        rows: &rows,
    }];
    let frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: fixture.panel.query(),
        query_focused: fixture.panel.query_focused(),
        chips: fixture.panel.section_chips(),
        sections: &sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&detail),
        footer: fixture.panel.footer(),
    };
    let (width, height) = (1280usize, 800usize);
    for graphite in [false, true] {
        let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
        let layout = crate::paint_palette_overlay(
            &font,
            &theme,
            crate::mux::ChromeGeom {
                graphite,
                scale_milli: 1000,
            },
            [0x62, 0xa8, 0xff],
            &frame,
            crate::OverlaySurface::default(),
            &mut pixels,
            width,
            height,
        )
        .expect("Full Settings with section tabs paints");
        assert_eq!(
            layout.filter_chips.len(),
            14,
            "all 14 section tabs must be laid out (graphite={graphite})"
        );
        for chip in &layout.filter_chips {
            let hit = crate::raster::palette_pointer_hit(
                &layout,
                chip.x + chip.width / 2,
                chip.y + chip.height / 2,
            );
            assert_eq!(
                hit,
                Some(crate::raster::PalettePointerTarget::Filter(chip.index)),
                "tab {} must be clickable (graphite={graphite})",
                chip.index
            );
        }
        if graphite {
            crate::overlay_fit_tests::write_png(
                "after-full-settings-section-tabs",
                &pixels,
                width,
                height,
            );
        }
    }

    // Clicking or selecting section 13 (Advanced) jumps in one step.
    fixture.panel.select_section(13);
    assert_eq!(fixture.panel.section_chips().unwrap().1, 13);
    assert_eq!(fixture.panel.rows().0, "SETTINGS — Advanced (14 / 14)");
}

#[test]
fn live_search_matches_labels_toml_keys_and_keybindings_across_all_sections() {
    let mut fixture = Fixture::new("");

    // Type a TOML key from Multiplexer while standing on Appearance (section 0).
    for ch in "mux.socket".chars() {
        let s = ch.to_string();
        assert_eq!(
            fixture
                .panel
                .input_key(&Key::Character(s.into()), ModifiersState::empty(), false),
            InputResult::Consumed
        );
    }
    assert_eq!(fixture.panel.query(), Some("mux.socket"));
    let (header, rows) = fixture.panel.rows();
    assert!(
        header.contains("SETTINGS SEARCH") && header.contains("across 14 sections"),
        "header: {header}"
    );
    assert!(!rows.is_empty(), "TOML key search must find mux.socket");
    let detail = fixture.panel.detail().expect("search result detail");
    assert_eq!(detail.config_key, "mux.socket");
    assert!(
        detail
            .meta_line
            .as_deref()
            .is_some_and(|line| line.contains("Multiplexer") && line.contains("mux.socket")),
        "detail meta should name section and key: {:?}",
        detail.meta_line
    );

    // Escape clears search without closing Full Settings.
    assert_eq!(
        fixture.panel.input_key(
            &Key::Named(NamedKey::Escape),
            ModifiersState::empty(),
            false
        ),
        InputResult::Consumed
    );
    assert_eq!(fixture.panel.query(), Some(""));
    assert_eq!(fixture.panel.rows().0, "SETTINGS — Appearance (1 / 14)");

    // Type a keybinding action name from Keybindings.
    for ch in "split_right".chars() {
        let s = ch.to_string();
        fixture
            .panel
            .input_key(&Key::Character(s.into()), ModifiersState::empty(), false);
    }
    let (search_header, key_rows) = fixture.panel.rows();
    assert!(
        key_rows.iter().any(|row| row.name == "Split right"),
        "keybinding action search must find split_right"
    );

    // Paint the live search view in Graphite for screenshot proof.
    let font = crate::FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = fixture.panel.config.loaded_theme();
    let search_detail = fixture.panel.detail();
    let sections = [crate::PaletteSection {
        header: &search_header,
        subtitle: "",
        rows: &key_rows,
    }];
    let frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: fixture.panel.query(),
        query_focused: fixture.panel.query_focused(),
        chips: fixture.panel.section_chips(),
        sections: &sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: search_detail.as_ref(),
        footer: fixture.panel.footer(),
    };
    let (width, height) = (1280usize, 800usize);
    let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        [0x62, 0xa8, 0xff],
        &frame,
        crate::OverlaySurface::default(),
        &mut pixels,
        width,
        height,
    )
    .expect("Full Settings live search paints");
    crate::overlay_fit_tests::write_png("after-full-settings-live-search", &pixels, width, height);

    // Backspace removes one character cleanly.
    fixture.panel.input_key(
        &Key::Named(NamedKey::Backspace),
        ModifiersState::empty(),
        false,
    );
    assert_eq!(fixture.panel.query(), Some("split_righ"));

    // Selecting a section tab clears search and jumps straight to that section.
    fixture.panel.select_section(1);
    assert_eq!(fixture.panel.query(), Some(""));
    assert_eq!(fixture.panel.rows().0, "SETTINGS — Fonts (2 / 14)");
}

#[test]
fn open_config_action_row_appears_in_full_settings_and_dispatches_open_config() {
    let mut fixture = Fixture::new("");
    let (_, rows) = fixture.panel.rows();
    let index = rows
        .iter()
        .position(|row| row.name == "Open config.toml in editor")
        .expect("Open config.toml in editor row in Full Settings");
    assert_eq!(rows[index].chord_label, "Open");

    fixture.panel.select(index);
    let detail = fixture.panel.detail().expect("Open config detail card");
    assert_eq!(detail.name, "Open config.toml in editor");
    assert_eq!(detail.config_key, "open_config");

    let (header, rows) = fixture.panel.rows();
    let font = crate::FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = fixture.panel.config.loaded_theme();
    let sections = [crate::PaletteSection {
        header: &header,
        subtitle: "",
        rows: &rows,
    }];
    let frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&detail),
        footer: fixture.panel.footer(),
    };
    let (width, height) = (1280usize, 800usize);
    let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    let layout = crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        [0x62, 0xa8, 0xff],
        &frame,
        crate::OverlaySurface::default(),
        &mut pixels,
        width,
        height,
    )
    .expect("Full Settings paints Open config row");
    assert!(layout.detail_y.is_some() && !layout.detail_hidden);
    crate::overlay_fit_tests::write_png("after-full-settings-open-config", &pixels, width, height);

    let mac_keymap = crate::keybind::KeyMap::from_config_with_platform(None, false, true).unwrap();
    let mut palette = crate::palette::Palette::default();
    palette.filter = Some(crate::keybind::ActionGroup::Settings);
    let view = palette.view(&mac_keymap);
    assert_eq!(
        view.matches[0].entry,
        crate::palette::PaletteEntry::Action(crate::keybind::Action::FullSettings)
    );
    assert_eq!(view.matches[0].chord_label, "Su-,");
    let pal_detail = view.detail(0);
    let pal_sections = [crate::PaletteSection {
        header: "SETTINGS",
        subtitle: "",
        rows: &view.matches,
    }];
    let chips = crate::palette::Palette::chip_labels();
    let pal_frame = crate::PaletteFrame {
        layout_mode: crate::raster::PaletteLayoutMode::FixedSize,
        query: Some(""),
        query_focused: true,
        chips: Some((&chips, palette.chip_index())),
        sections: &pal_sections,
        selected: 0,
        scroll: 0,
        detail: pal_detail.as_ref(),
        footer: palette.footer(),
    };
    let mut pal_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        [0x62, 0xa8, 0xff],
        &pal_frame,
        crate::OverlaySurface::default(),
        &mut pal_pixels,
        width,
        height,
    )
    .expect("Settings tab paints with Cmd+, on Full settings");
    crate::overlay_fit_tests::write_png("after-settings-tab", &pal_pixels, width, height);

    let result =
        fixture
            .panel
            .input_key(&Key::Named(NamedKey::Enter), ModifiersState::empty(), false);
    assert_eq!(result, InputResult::OpenConfig);

    // Mouse activation sets the open_config request flag cleanly.
    let mut mouse_fixture = Fixture::new("");
    let (_, mouse_rows) = mouse_fixture.panel.rows();
    let mouse_index = mouse_rows
        .iter()
        .position(|row| row.name == "Open config.toml in editor")
        .expect("Open config.toml in editor row");
    mouse_fixture.panel.activate(mouse_index);
    assert!(mouse_fixture.panel.take_open_config_request());
    assert!(!mouse_fixture.panel.take_open_config_request());
}

#[test]
fn settings_panel_lives_in_advanced_and_macos_present_cycles_choices() {
    let mut fixture = Fixture::new("");
    // Appearance row 1 is Tab strip, not Settings panel.
    let (app_header, app_rows) = fixture.panel.rows();
    assert_eq!(app_header, "SETTINGS — Appearance (1 / 14)");
    assert_ne!(app_rows[1].name, "Settings panel");
    assert_eq!(app_rows[1].name, "Tab strip");
    assert!(
        !app_rows.iter().any(|row| row.name == "Settings panel"),
        "settings_panel must not appear in Appearance"
    );

    // Paint Appearance after relocation for screenshot proof.
    let font = crate::FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = fixture.panel.config.loaded_theme();
    let (width, height) = (1280usize, 800usize);
    fixture.panel.select(1);
    let app_detail = fixture.panel.detail().unwrap();
    let app_sections = [crate::PaletteSection {
        header: &app_header,
        subtitle: "",
        rows: &app_rows,
    }];
    let app_frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &app_sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&app_detail),
        footer: fixture.panel.footer(),
    };
    let mut app_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        [0x62, 0xa8, 0xff],
        &app_frame,
        crate::OverlaySurface::default(),
        &mut app_pixels,
        width,
        height,
    )
    .expect("Appearance paints without settings_panel");
    crate::overlay_fit_tests::write_png("after-appearance", &app_pixels, width, height);

    // Switch to Advanced: both Settings panel and Macos present (Cycle) live here.
    fixture.panel.section = Section::ALL
        .iter()
        .position(|section| *section == Section::Advanced)
        .expect("Advanced section");
    let (adv_header, adv_rows) = fixture.panel.rows();
    assert!(
        adv_rows.iter().any(|row| row.name == "Settings panel"),
        "settings_panel must appear in Advanced"
    );
    let macos_index = adv_rows
        .iter()
        .position(|row| row.name == "Macos present")
        .expect("Macos present row in Advanced");
    assert_eq!(
        adv_rows[macos_index].chord_label, "tiles | iosurface",
        "macos_present must be a segmented choice, not free-form text"
    );

    // Select Macos present and paint Advanced for screenshot proof.
    fixture.panel.select(macos_index);
    let adv_detail = fixture.panel.detail().unwrap();
    assert_eq!(adv_detail.config_key, "macos_present");
    let adv_sections = [crate::PaletteSection {
        header: &adv_header,
        subtitle: "",
        rows: &adv_rows,
    }];
    let adv_frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &adv_sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&adv_detail),
        footer: fixture.panel.footer(),
    };
    let mut adv_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        [0x62, 0xa8, 0xff],
        &adv_frame,
        crate::OverlaySurface::default(),
        &mut adv_pixels,
        width,
        height,
    )
    .expect("Advanced paints settings_panel and macos_present");
    crate::overlay_fit_tests::write_png("after-advanced-macos-present", &adv_pixels, width, height);

    // Pressing Enter cycles macos_present from tiles -> iosurface -> tiles without opening a text editor.
    fixture
        .panel
        .key(&Key::Named(NamedKey::Enter), ModifiersState::empty(), false);
    fixture.settle();
    assert_eq!(
        fixture.panel.config.macos_present.as_deref(),
        Some("iosurface")
    );
    fixture
        .panel
        .key(&Key::Named(NamedKey::Enter), ModifiersState::empty(), false);
    fixture.settle();
    assert_eq!(fixture.panel.config.macos_present.as_deref(), Some("tiles"));
}

#[test]
fn settings_rows_show_toggle_pills_segmented_choices_and_numeric_steppers() {
    use crate::palette::RowControl;

    let mut fixture = Fixture::new("");
    fixture.panel.section = Section::ALL
        .iter()
        .position(|section| *section == Section::Layout)
        .expect("Layout section");

    let (layout_header, layout_rows) = fixture.panel.rows();
    let layout_idx = layout_rows
        .iter()
        .position(|row| row.name == "Layout" && row.control.is_some())
        .expect("Layout setting row");
    assert_eq!(layout_rows[layout_idx].chord_label, "bars | sidebar");
    assert_eq!(
        layout_rows[layout_idx].control,
        Some(RowControl::Segmented {
            options: vec!["bars".into(), "sidebar".into()],
            active: Some(0),
        })
    );

    let width_idx = layout_rows
        .iter()
        .position(|row| row.name == "Sidebar width px")
        .expect("Sidebar width px row");
    assert_eq!(layout_rows[width_idx].chord_label, "− 256 +");
    assert_eq!(
        layout_rows[width_idx].control,
        Some(RowControl::Stepper {
            value: "256".into(),
        })
    );

    let collapsed_idx = layout_rows
        .iter()
        .position(|row| row.name == "Sidebar collapsed")
        .expect("Sidebar collapsed row");
    assert_eq!(layout_rows[collapsed_idx].chord_label, "OFF");
    assert_eq!(
        layout_rows[collapsed_idx].control,
        Some(RowControl::Toggle { on: false })
    );

    let icons_idx = layout_rows
        .iter()
        .position(|row| row.name == "Sidebar harness icons")
        .expect("Sidebar harness icons row");
    assert_eq!(layout_rows[icons_idx].chord_label, "ON");
    assert_eq!(
        layout_rows[icons_idx].control,
        Some(RowControl::Toggle { on: true })
    );

    // Paint Layout in both Graphite and Classic and verify active accent pixels appear.
    let font = crate::FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = fixture.panel.config.loaded_theme();
    let (width, height) = (1280usize, 800usize);
    fixture.panel.select(layout_idx);
    let layout_detail = fixture.panel.detail().unwrap();
    let layout_sections = [crate::PaletteSection {
        header: &layout_header,
        subtitle: "",
        rows: &layout_rows,
    }];
    let layout_frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &layout_sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&layout_detail),
        footer: fixture.panel.footer(),
    };
    let focus_rgb = [0x62, 0xa8, 0xff];
    for graphite in [false, true] {
        let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
        crate::paint_palette_overlay(
            &font,
            &theme,
            crate::mux::ChromeGeom {
                graphite,
                scale_milli: 1000,
            },
            focus_rgb,
            &layout_frame,
            crate::OverlaySurface::default(),
            &mut pixels,
            width,
            height,
        )
        .expect("Layout paints toggle pills, segmented choices, and numeric steppers");
        if graphite {
            let accent = crate::graphite::accent(crate::graphite::tokens(theme.variant), focus_rgb);
            let accent_pixel = crate::raster::pack_argb(255, accent);
            assert!(
                pixels.contains(&accent_pixel),
                "Graphite toggle/segmented controls must paint accent fill pixels"
            );
            crate::overlay_fit_tests::write_png("after-layout-controls", &pixels, width, height);
        }
    }

    // Mutating each control updates its visual affordance immediately.
    fixture.panel.select(layout_idx);
    fixture
        .panel
        .key(&Key::Named(NamedKey::Enter), ModifiersState::empty(), false);
    fixture.settle();
    let (_, after_layout) = fixture.panel.rows();
    assert_eq!(
        after_layout[layout_idx].control,
        Some(RowControl::Segmented {
            options: vec!["bars".into(), "sidebar".into()],
            active: Some(1),
        })
    );

    fixture.panel.select(width_idx);
    fixture.panel.key(
        &Key::Named(NamedKey::ArrowRight),
        ModifiersState::empty(),
        false,
    );
    fixture.settle();
    let (_, after_step) = fixture.panel.rows();
    assert_eq!(
        after_step[width_idx].control,
        Some(RowControl::Stepper {
            value: "266".into(),
        })
    );
    assert_eq!(after_step[width_idx].chord_label, "− 266 +");

    fixture.panel.select(collapsed_idx);
    fixture
        .panel
        .key(&Key::Named(NamedKey::Enter), ModifiersState::empty(), false);
    fixture.settle();
    let (_, after_toggle) = fixture.panel.rows();
    assert_eq!(
        after_toggle[collapsed_idx].control,
        Some(RowControl::Toggle { on: true })
    );
    assert_eq!(after_toggle[collapsed_idx].chord_label, "ON");

    // Paint Appearance in Graphite for before/after comparison with bare Cycle/Enter labels.
    fixture.panel.section = Section::ALL
        .iter()
        .position(|section| *section == Section::Appearance)
        .expect("Appearance section");
    let (app_header, app_rows) = fixture.panel.rows();
    fixture.panel.select(1);
    let app_detail = fixture.panel.detail().unwrap();
    let app_sections = [crate::PaletteSection {
        header: &app_header,
        subtitle: "",
        rows: &app_rows,
    }];
    let app_frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &app_sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&app_detail),
        footer: fixture.panel.footer(),
    };
    let mut app_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        focus_rgb,
        &app_frame,
        crate::OverlaySurface::default(),
        &mut app_pixels,
        width,
        height,
    )
    .expect("Appearance paints with upgraded controls");
    crate::overlay_fit_tests::write_png("after-appearance-controls", &app_pixels, width, height);
}

#[test]
fn graphite_palette_controls_never_panic_with_small_cell_height() {
    let mut fixture = Fixture::new("");
    fixture.panel.section = Section::ALL
        .iter()
        .position(|section| *section == Section::Layout)
        .expect("Layout section");
    let (header, rows) = fixture.panel.rows();
    fixture.panel.select(1);
    let detail = fixture.panel.detail().unwrap();
    let sections = [crate::PaletteSection {
        header: &header,
        subtitle: "",
        rows: &rows,
    }];
    let theme = fixture.panel.config.loaded_theme();
    let mut font = crate::FontMetrics::load_with(10.0, None, &[]).unwrap();
    // Explicitly exercise cell_h = 13 (10px Menlo / SF Mono / Courier New on 1x displays)
    // where cell_h + 4 = 17 < 18 previously panicked in usize::clamp.
    font.cell_h = 13;
    for (width, height) in [(1280usize, 800usize), (520usize, 320usize)] {
        let frame = crate::PaletteFrame {
            layout_mode: Panel::layout_mode(),
            query: None,
            query_focused: false,
            chips: None,
            sections: &sections,
            selected: fixture.panel.selected(),
            scroll: 0,
            detail: Some(&detail),
            footer: fixture.panel.footer(),
        };
        let mut pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
        let layout = crate::paint_palette_overlay(
            &font,
            &theme,
            crate::mux::ChromeGeom {
                graphite: true,
                scale_milli: 1000,
            },
            [0x62, 0xa8, 0xff],
            &frame,
            crate::OverlaySurface::default(),
            &mut pixels,
            width,
            height,
        );
        assert!(
            layout.is_some(),
            "Graphite palette with cell_h=13 must paint cleanly at {width}x{height}"
        );
    }
}

#[test]
fn graphite_chips_use_proportional_width_and_long_lists_have_draggable_scrollbar_and_previews() {
    use crate::palette::PalettePreview;

    let mut fixture = Fixture::new("");
    let font = crate::FontMetrics::load_with(15.0, None, &[]).unwrap();
    let theme = fixture.panel.config.loaded_theme();
    let (width, height) = (1280usize, 800usize);
    let focus_rgb = [0x62, 0xa8, 0xff];

    // 1. Graphite Command Palette filter chips use proportional Face::Regular width (no extra right-side padding).
    let keymap = crate::keybind::KeyMap::default();
    let palette = crate::palette::Palette::default();
    let view = palette.view(&keymap);
    let pal_detail = view.detail(0);
    let pal_sections = [crate::PaletteSection {
        header: "COMMANDS",
        subtitle: "",
        rows: &view.matches,
    }];
    let chips = crate::palette::Palette::chip_labels();
    let pal_frame = crate::PaletteFrame {
        layout_mode: crate::raster::PaletteLayoutMode::FixedSize,
        query: Some(""),
        query_focused: true,
        chips: Some((&chips, palette.chip_index())),
        sections: &pal_sections,
        selected: 0,
        scroll: 0,
        detail: pal_detail.as_ref(),
        footer: palette.footer(),
    };
    let mut pal_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    let pal_layout = crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        focus_rgb,
        &pal_frame,
        crate::OverlaySurface::default(),
        &mut pal_pixels,
        width,
        height,
    )
    .expect("Graphite palette paints with proportional chips");
    assert!(!pal_layout.filter_chips.is_empty());
    for laid in &pal_layout.filter_chips {
        let label = chips[laid.index];
        let mono_pill_w = (crate::raster::text_cells(label) + 2) * font.cell_w;
        assert!(
            laid.width < mono_pill_w,
            "Graphite chip {label:?} width ({}) must be narrower than monospace pill width ({mono_pill_w})",
            laid.width
        );
        assert!(
            laid.width >= 24,
            "Graphite chip {label:?} width ({}) must include symmetric horizontal padding",
            laid.width
        );
    }
    crate::overlay_fit_tests::write_png("after-palette-chips", &pal_pixels, width, height);

    // 2. Long scrollable list (Keybindings) paints a scrollbar thumb whose drag math maps across the full range.
    fixture.panel.section = Section::ALL
        .iter()
        .position(|section| *section == Section::Keybindings)
        .expect("Keybindings section");
    let (kb_header, kb_rows) = fixture.panel.rows();
    fixture.panel.select(1);
    let kb_detail = fixture.panel.detail().unwrap();
    let kb_sections = [crate::PaletteSection {
        header: &kb_header,
        subtitle: "",
        rows: &kb_rows,
    }];
    let kb_frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &kb_sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&kb_detail),
        footer: fixture.panel.footer(),
    };
    let mut kb_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    let kb_layout = crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        focus_rgb,
        &kb_frame,
        crate::OverlaySurface::default(),
        &mut kb_pixels,
        width,
        height,
    )
    .expect("Keybindings paints with scrollbar");
    let sb = kb_layout
        .scrollbar
        .expect("Keybindings list overflows and must expose a draggable scrollbar");
    assert!(sb.total > sb.shown);
    assert!(sb.thumb.height >= 20 && sb.thumb.height < sb.track.height);
    let max_scroll = sb.total - sb.shown;
    let travel = (sb.track.height - sb.thumb.height) as f64;
    let dragged_mid = sb.scroll_from_drag(sb.thumb.y as f64, sb.thumb.y as f64 + travel / 2.0, 0);
    assert!(
        dragged_mid > 0 && dragged_mid < max_scroll,
        "midpoint drag must scroll to middle: {dragged_mid} (max {max_scroll})"
    );
    let dragged_end = sb.scroll_from_drag(sb.thumb.y as f64, sb.thumb.y as f64 + travel, 0);
    assert_eq!(dragged_end, max_scroll);
    assert!(sb.scroll_from_track_y(sb.track.y + sb.track.height) == max_scroll);
    crate::overlay_fit_tests::write_png("after-keybindings-scrollbar", &kb_pixels, width, height);

    // 3. Short Full Settings section (Fonts) shows live font specimen preview above detail card.
    fixture.panel.section = Section::ALL
        .iter()
        .position(|section| *section == Section::Fonts)
        .expect("Fonts section");
    let (fonts_header, fonts_rows) = fixture.panel.rows();
    fixture.panel.select(1);
    let fonts_detail = fixture.panel.detail().unwrap();
    match fonts_detail.preview.as_ref() {
        Some(PalettePreview::FontSpecimen { label, specimen }) => {
            assert!(label.contains("Live font preview"), "{label}");
            assert!(specimen.contains("0O 1Il {} [] != ->"), "{specimen}");
        }
        other => panic!("Fonts detail must include FontSpecimen preview, got {other:?}"),
    }
    let fonts_sections = [crate::PaletteSection {
        header: &fonts_header,
        subtitle: "",
        rows: &fonts_rows,
    }];
    let fonts_frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &fonts_sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&fonts_detail),
        footer: fixture.panel.footer(),
    };
    let mut fonts_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        focus_rgb,
        &fonts_frame,
        crate::OverlaySurface::default(),
        &mut fonts_pixels,
        width,
        height,
    )
    .expect("Fonts paints with live specimen preview");
    crate::overlay_fit_tests::write_png("after-fonts-live-preview", &fonts_pixels, width, height);

    // 4. Theme colors section exposes live color swatch preview (including 16 ANSI swatches).
    fixture.panel.section = Section::ALL
        .iter()
        .position(|section| *section == Section::Colors)
        .expect("Colors section");
    let (colors_header, colors_rows) = fixture.panel.rows();
    fixture.panel.select(1);
    let colors_detail = fixture.panel.detail().unwrap();
    match colors_detail.preview.as_ref() {
        Some(PalettePreview::ColorSwatches { label, swatches }) => {
            assert!(label.contains("Live theme swatches"), "{label}");
            assert!(swatches.len() >= 6);
        }
        other => panic!("Colors detail must include ColorSwatches preview, got {other:?}"),
    }
    let ansi_idx = colors_rows
        .iter()
        .position(|row| row.name == "Ansi")
        .expect("Ansi row");
    fixture.panel.select(ansi_idx);
    let ansi_detail = fixture.panel.detail().unwrap();
    match ansi_detail.preview.as_ref() {
        Some(PalettePreview::ColorSwatches { swatches, .. }) => {
            assert_eq!(
                swatches.len(),
                16,
                "ANSI preview must include all 16 swatches"
            );
        }
        other => panic!("Ansi detail must include 16 ColorSwatches, got {other:?}"),
    }
    let colors_sections = [crate::PaletteSection {
        header: &colors_header,
        subtitle: "",
        rows: &colors_rows,
    }];
    let colors_frame = crate::PaletteFrame {
        layout_mode: Panel::layout_mode(),
        query: None,
        query_focused: false,
        chips: None,
        sections: &colors_sections,
        selected: fixture.panel.selected(),
        scroll: 0,
        detail: Some(&ansi_detail),
        footer: fixture.panel.footer(),
    };
    let mut colors_pixels = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
    let colors_layout = crate::paint_palette_overlay(
        &font,
        &theme,
        crate::mux::ChromeGeom {
            graphite: true,
            scale_milli: 1000,
        },
        focus_rgb,
        &colors_frame,
        crate::OverlaySurface::default(),
        &mut colors_pixels,
        width,
        height,
    )
    .expect("Colors paints with live ANSI swatch preview");
    let ansi_red = crate::raster::pack_argb(255, theme.ansi[1]);
    let detail_top = colors_layout.detail_y.expect("detail_y");
    let preview_band = &colors_pixels[..detail_top * width];
    assert!(
        preview_band.contains(&ansi_red),
        "live ANSI swatch preview must paint ANSI color pixels above detail_y"
    );
    crate::overlay_fit_tests::write_png("after-colors-live-preview", &colors_pixels, width, height);
}

#[test]
fn live_search_accepts_named_space_for_multi_term_queries_and_clears_whitespace_on_escape() {
    let mut fixture = Fixture::new("");
    for ch in "focus".chars() {
        fixture.panel.input_key(
            &Key::Character(ch.to_string().into()),
            ModifiersState::empty(),
            false,
        );
    }
    fixture
        .panel
        .input_key(&Key::Named(NamedKey::Space), ModifiersState::empty(), false);
    for ch in "border".chars() {
        fixture.panel.input_key(
            &Key::Character(ch.to_string().into()),
            ModifiersState::empty(),
            false,
        );
    }
    assert_eq!(fixture.panel.query(), Some("focus border"));
    let (_, rows) = fixture.panel.rows();
    assert!(
        rows.iter().any(|row| row.name == "Focus border"),
        "multi-word query typed with NamedKey::Space must match Focus border"
    );

    // Clear with Escape, then type only spaces: Escape must clear the whitespace query
    // rather than closing Full Settings.
    assert_eq!(
        fixture.panel.input_key(
            &Key::Named(NamedKey::Escape),
            ModifiersState::empty(),
            false
        ),
        InputResult::Consumed
    );
    assert_eq!(fixture.panel.query(), Some(""));
    fixture
        .panel
        .input_key(&Key::Named(NamedKey::Space), ModifiersState::empty(), false);
    assert_eq!(fixture.panel.query(), Some(" "));
    assert_eq!(
        fixture.panel.input_key(
            &Key::Named(NamedKey::Escape),
            ModifiersState::empty(),
            false
        ),
        InputResult::Consumed
    );
    assert_eq!(fixture.panel.query(), Some(""));
}

#[test]
fn search_focus_stays_on_active_match_after_cycling_and_canceling_editor() {
    let mut fixture = Fixture::new("reduced_motion = false\n");
    // Browse deep into Appearance so remembered[0] is larger than a single-match search result.
    fixture.panel.select(9);
    assert!(fixture.panel.remembered[0] >= 8);

    // Search for a single boolean setting, then toggle it directly.
    for ch in "reduced_motion".chars() {
        fixture.panel.input_key(
            &Key::Character(ch.to_string().into()),
            ModifiersState::empty(),
            false,
        );
    }
    let (_, rows) = fixture.panel.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "Reduced motion");
    assert_eq!(rows[0].control, Some(RowControl::Toggle { on: false }));
    assert_eq!(rows[0].chord_label, "OFF");
    assert_eq!(fixture.panel.selected(), 0);

    fixture
        .panel
        .input_key(&Key::Named(NamedKey::Enter), ModifiersState::empty(), false);
    fixture.settle();
    assert_eq!(
        fixture.panel.selected(),
        0,
        "settling a save while searching must keep focus on the active search match"
    );
    assert_eq!(fixture.panel.detail().unwrap().config_key, "reduced_motion");

    let (_, rows) = fixture.panel.rows();
    assert_eq!(rows[0].control, Some(RowControl::Toggle { on: true }));
    assert_eq!(rows[0].chord_label, "ON");

    // Open the editor with Shift+Enter, then cancel with Escape: focus must stay on row 0.
    fixture
        .panel
        .input_key(&Key::Named(NamedKey::Enter), ModifiersState::SHIFT, false);
    fixture.panel.input_key(
        &Key::Named(NamedKey::Escape),
        ModifiersState::empty(),
        false,
    );
    assert_eq!(
        fixture.panel.selected(),
        0,
        "canceling an editor while searching must keep focus on the active search match"
    );
    assert_eq!(fixture.panel.detail().unwrap().config_key, "reduced_motion");
}
