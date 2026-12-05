//! Every host chrome change must reach the retained framebuffer.
//!
//! Frames render only when damage is presented, so a chrome mutation that the
//! damage snapshot cannot see produces an empty frame and stays invisible
//! until something else repaints the window. Each case below mutates one class
//! of chrome state on a settled frame, repaints through the retained path, and
//! requires the pixels to equal a full repaint of the same state.
use super::render_window_tests::full_frame_oracle;
use super::*;
use winit::keyboard::Key;

/// 1×1 red and green PNGs, same encoded length, used to prove a replacement
/// of equal size still changes the paint inputs and the pixels.
const RED_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0,
    1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0x90, 0x77, 0x53, 0xde, 0, 0, 0, 0x0c, 0x49, 0x44, 0x41, 0x54,
    0x78, 0xda, 0x63, 0xf8, 0xcf, 0xc0, 0, 0, 3, 1, 1, 0, 0xf7, 3, 0x41, 0x43, 0, 0, 0, 0, 0x49,
    0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];
const GREEN_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0,
    1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0x90, 0x77, 0x53, 0xde, 0, 0, 0, 0x0c, 0x49, 0x44, 0x41, 0x54,
    0x78, 0xda, 0x63, 0x60, 0xf8, 0xcf, 0, 0, 2, 2, 1, 0, 0x45, 0xf4, 0x52, 0xd4, 0, 0, 0, 0, 0x49,
    0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

struct Case {
    name: &'static str,
    /// The change must alter pixels. A case that changes nothing would pass
    /// vacuously, so the harness insists on it.
    apply: fn(&mut HostState),
    undo: fn(&mut HostState),
}

fn settle(host: &mut HostState, pixels: &mut [u32]) {
    let size = host.window.inner_size();
    for _ in 0..3 {
        rasterize_frame(host, pixels, size.width, size.height, true);
    }
}

fn damage_is_visible(damage: &FrameDamage) -> bool {
    !matches!(damage, FrameDamage::Rects(rects) if rects.is_empty())
}

/// Apply one change, repaint on the retained path, and compare with a full
/// repaint. Returns the damage the retained frame presented.
fn repaint_matches_full(
    host: &mut HostState,
    pixels: &mut Vec<u32>,
    name: &str,
    apply: impl FnOnce(&mut HostState),
) -> FrameDamage {
    let size = host.window.inner_size();
    settle(host, pixels);
    let before = pixels.clone();
    apply(host);
    host.dirty = true;
    let damage = rasterize_frame(host, pixels, size.width, size.height, true);
    let oracle = full_frame_oracle(host);
    assert_ne!(before, oracle, "{name}: the change must alter pixels");
    if *pixels != oracle {
        let width = size.width as usize;
        let differing: Vec<usize> = (0..oracle.len())
            .filter(|index| pixels[*index] != oracle[*index])
            .collect();
        let (min_x, max_x) = differing.iter().fold((usize::MAX, 0), |(lo, hi), i| {
            (lo.min(i % width), hi.max(i % width))
        });
        let (min_y, max_y) = differing.iter().fold((usize::MAX, 0), |(lo, hi), i| {
            (lo.min(i / width), hi.max(i / width))
        });
        let sample = differing.first().copied().unwrap_or(0);
        eprintln!(
            "first differing pixel ({}, {}): retained {:08x} oracle {:08x}; before {:08x}",
            sample % width,
            sample / width,
            pixels[sample],
            oracle[sample],
            before[sample],
        );
        host.dirty = true;
        rasterize_frame(host, pixels, size.width, size.height, true);
        eprintln!(
            "converges on the next retained frame: {}",
            *pixels == oracle
        );
        let again = full_frame_oracle(host);
        eprintln!("oracle stable across calls: {}", again == oracle);
        panic!(
            "{name}: the retained frame is stale against a full repaint: {} pixels differ in x {min_x}..={max_x}, y {min_y}..={max_y}; layout {:?}; damage {damage:?}",
            differing.len(),
            host.spacing.layout,
        );
    }
    assert!(
        damage_is_visible(&damage),
        "{name}: a visible change produced empty damage"
    );
    damage
}

fn graphite_rail(host: &mut HostState, count: usize) {
    host.space_rail.names = (0..count).map(|index| format!("space-{index}")).collect();
    host.space_rail.current = host.space_rail.names.first().cloned();
}

/// What else is on screen while the change lands. Before the polling floor
/// went away, any open overlay forced a full frame on every pass and hid
/// every chrome change that the damage snapshot missed, so each change is also
/// tried under the overlays that used to mask it.
#[derive(Clone, Copy, Debug)]
enum Masked {
    Plain,
    Hovering,
    FooterChip,
}

fn mask(host: &mut HostState, masked: Masked) {
    host.hover_target = None;
    host.pointer_px = None;
    host.modifiers = ModifiersState::empty();
    match masked {
        Masked::Plain => {}
        Masked::Hovering => host.hover_target = Some(HoverTarget::ThemePickerClose),
        Masked::FooterChip => {
            host.modifiers = ModifiersState::CONTROL | ModifiersState::SHIFT;
        }
    }
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "Ctrl+Shift+B bar color",
            apply: |host| cycle_bar_color(host, true),
            undo: |host| {
                host.bar_color = None;
                host.pending_full_repaint = Some(FullRepaintReason::Theme);
            },
        },
        Case {
            name: "theme chrome ground edited in place",
            apply: |host| host.theme.chrome_bg = [0x30, 0x10, 0x50],
            undo: |host| host.theme.chrome_bg = [0x1b, 0x1e, 0x26],
        },
        Case {
            name: "focus border color",
            apply: |host| host.focus_border += 1,
            undo: |host| host.focus_border -= 1,
        },
        Case {
            name: "space rail names",
            apply: |host| graphite_rail(host, 3),
            undo: |host| graphite_rail(host, 0),
        },
        Case {
            name: "space rail keyboard focus",
            apply: |host| {
                graphite_rail(host, 3);
                host.space_rail.focus = Some(1);
                host.space_rail.keyboard = true;
            },
            undo: |host| {
                host.space_rail.focus = None;
                host.space_rail.keyboard = false;
                graphite_rail(host, 0);
            },
        },
    ]
}

/// Sidebar layout: the tree has no chrome box of its own.
fn sidebar_cases() -> Vec<Case> {
    vec![
        Case {
            name: "sidebar scroll",
            apply: |host| host.sidebar_scroll = 4,
            undo: |host| host.sidebar_scroll = 0,
        },
        Case {
            name: "sidebar space collapse",
            apply: |host| host.space_rail.set_collapsed("space-0", true),
            undo: |host| host.space_rail.set_collapsed("space-0", false),
        },
        Case {
            name: "sidebar current space",
            apply: |host| host.space_rail.current = Some("space-2".into()),
            undo: |host| host.space_rail.current = Some("space-0".into()),
        },
        Case {
            name: "sidebar tab title from the program",
            apply: |host| {
                let pane = host.mux.focused_id();
                host.mux.set_pane_title(pane, Some("a-new-title".into()));
            },
            undo: |host| {
                let pane = host.mux.focused_id();
                host.mux.set_pane_title(pane, None);
            },
        },
        Case {
            name: "sidebar width collapse to the icon strip",
            apply: |host| {
                host.spacing.sidebar_collapsed = true;
                App::refit_geom(host, host.window.inner_size(), Some("test"));
            },
            undo: |host| {
                host.spacing.sidebar_collapsed = false;
                App::refit_geom(host, host.window.inner_size(), Some("test"));
            },
        },
    ]
}

fn run_cases(host: &mut HostState, pixels: &mut Vec<u32>, cases: Vec<Case>) {
    let size = host.window.inner_size();
    for case in cases {
        for masked in [Masked::Plain, Masked::Hovering, Masked::FooterChip] {
            mask(host, masked);
            let name = format!("{} ({masked:?})", case.name);
            repaint_matches_full(host, pixels, &name, case.apply);
            (case.undo)(host);
            mask(host, Masked::Plain);
            host.dirty = true;
            rasterize_frame(host, pixels, size.width, size.height, false);
        }
    }
}

/// The real chord, through the keymap and the dispatcher, with the footer chip
/// that Ctrl+Shift raises already on screen.
fn verify_ctrl_shift_b(host: &mut HostState, pixels: &mut Vec<u32>) {
    use winit::keyboard::{KeyCode, PhysicalKey};
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
    let action = event_action_from_keys(
        &host.keymap,
        &Key::Character("B".into()),
        &Key::Character("b".into()),
        PhysicalKey::Code(KeyCode::KeyB),
        chord,
        keybind::Facts::default(),
    );
    assert_eq!(action, Some(keybind::Action::BarColorNext));
    let before = host.bar_color;
    host.modifiers = chord;
    repaint_matches_full(host, pixels, "Ctrl+Shift+B chord", |host| {
        let _ = dispatch_action(host, keybind::Action::BarColorNext, "/bin/cat", &[]);
    });
    assert_ne!(host.bar_color, before);
    host.modifiers = ModifiersState::empty();
    host.bar_color = before;
    host.pending_full_repaint = Some(FullRepaintReason::Theme);
}

/// A settled window with nothing changing must stay idle: the fingerprint is
/// stable and a forced pass over it never promotes to a full frame. The fingerprint
/// runs once per rendered frame, so its cost is printed for the record.
fn verify_idle(host: &mut HostState, pixels: &mut [u32]) {
    let size = host.window.inner_size();
    settle(host, pixels);
    let first = chrome_inputs::fingerprint(host);
    for _ in 0..4 {
        host.dirty = true;
        let damage = rasterize_frame(host, pixels, size.width, size.height, true);
        assert!(
            !matches!(damage, FrameDamage::Full),
            "a pass over an unchanged window promoted to a full frame"
        );
        assert_eq!(
            chrome_inputs::fingerprint(host),
            first,
            "idle fingerprint moved"
        );
    }
    let started = std::time::Instant::now();
    let runs = 2000;
    for _ in 0..runs {
        std::hint::black_box(chrome_inputs::fingerprint(host));
    }
    eprintln!(
        "chrome paint fingerprint: {:?} per frame",
        started.elapsed() / runs
    );
}

/// A background image of the same encoded length as the one already on
/// screen must still repaint. The digest is computed at replace time, so a
/// same-length swap still changes the fingerprint without hashing the file
/// on every frame.
fn verify_same_length_background(host: &mut HostState, pixels: &mut Vec<u32>) {
    assert_eq!(RED_PNG.len(), GREEN_PNG.len());
    set_background_png(host, Some(RED_PNG.to_vec()));
    host.background = None;
    host.dirty = true;
    let size = host.window.inner_size();
    rasterize_frame(host, pixels, size.width, size.height, false);
    settle(host, pixels);
    let before = chrome_inputs::fingerprint(host);
    repaint_matches_full(host, pixels, "same-length background image", |host| {
        set_background_png(host, Some(GREEN_PNG.to_vec()));
        host.background = None;
    });
    assert_ne!(
        chrome_inputs::fingerprint(host),
        before,
        "same-length replacement must change the paint fingerprint"
    );
    set_background_png(host, None);
    host.background = None;
    host.dirty = true;
    rasterize_frame(host, pixels, size.width, size.height, false);
}

/// Centre of a stored sidebar box, as a pointer position.
fn centre(rect: graphite::Rect) -> (f64, f64) {
    ((rect.x + rect.w / 2) as f64, (rect.y + rect.h / 2) as f64)
}

/// Pointer stops down the lower part of the sidebar: three tree rows near the
/// bottom of the list, then the footer actions. The rows are other Spaces, so
/// none of them is the selected row, which a hover does not recolour.
fn sidebar_pointer_path(host: &HostState) -> Vec<graphite::Rect> {
    let rows: Vec<graphite::Rect> = host.sidebar_rows.iter().map(|(slot, _)| *slot).collect();
    assert!(rows.len() > 6, "the tree must show several rows");
    let mut path = rows[rows.len() - 4..rows.len() - 1].to_vec();
    path.extend_from_slice(&host.sidebar_actions);
    path
}

/// Moving the pointer from one sidebar control to the next keeps one hover
/// box, so the frame stays partial. The sidebar must still repaint on it: the
/// old row clears and the new row lights, as a full repaint draws them. Tried
/// on tree rows and the footer actions, with the tree at the top and scrolled.
fn verify_sidebar_hover_moves(host: &mut HostState, pixels: &mut Vec<u32>) {
    let size = host.window.inner_size();
    for scroll in [0, 6] {
        host.sidebar_scroll = scroll;
        host.hover_target = None;
        host.pointer_px = None;
        host.dirty = true;
        rasterize_frame(host, pixels, size.width, size.height, false);
        let path = sidebar_pointer_path(host);
        host.pointer_px = Some(centre(path[0]));
        assert!(
            sync_chrome_hover(host),
            "the pointer must reach a sidebar row"
        );
        for pair in path.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let name = format!("sidebar hover {from:?} to {to:?}, scroll {scroll}");
            let damage = repaint_matches_full(host, pixels, &name, |host| {
                host.pointer_px = Some(centre(to));
                assert!(
                    sync_chrome_hover(host),
                    "the pointer must reach another control"
                );
            });
            assert!(
                !matches!(damage, FrameDamage::Full),
                "{name}: a hover move must stay a partial frame"
            );
        }
    }
    host.sidebar_scroll = 0;
    host.pointer_px = None;
    host.hover_target = None;
    host.dirty = true;
    rasterize_frame(host, pixels, size.width, size.height, false);
}

/// The highlight lands on the row under the pointer, read from the pixels: a
/// long tree at the top and scrolled, and each footer action. The pixels that
/// change when the pointer arrives must include the pointer's row and stay
/// within one row of it.
fn verify_sidebar_highlight_under_pointer(host: &mut HostState, pixels: &mut [u32]) {
    let size = host.window.inner_size();
    let width = size.width as usize;
    for scroll in [0, 6] {
        host.sidebar_scroll = scroll;
        host.pointer_px = None;
        host.hover_target = None;
        host.dirty = true;
        rasterize_frame(host, pixels, size.width, size.height, false);
        let plain = pixels.to_vec();
        let column_right = host.sidebar_list.right();
        for stop in sidebar_pointer_path(host) {
            let (x, y) = centre(stop);
            host.pointer_px = Some((x, y));
            assert!(sync_chrome_hover(host));
            host.dirty = true;
            rasterize_frame(host, pixels, size.width, size.height, false);
            let changed: Vec<usize> = (0..plain.len())
                .filter(|index| index % width < column_right && pixels[*index] != plain[*index])
                .map(|index| index / width)
                .collect();
            let (top, bottom) = (
                *changed
                    .iter()
                    .min()
                    .unwrap_or_else(|| panic!("scroll {scroll}: hovering {stop:?} must light it")),
                *changed.iter().max().unwrap(),
            );
            let pointer_row = y as usize;
            assert!(
                top <= pointer_row && pointer_row <= bottom,
                "scroll {scroll}: highlight rows {top}..={bottom} miss the pointer at {pointer_row}"
            );
            assert!(
                bottom - top < stop.h + stop.h / 2,
                "scroll {scroll}: highlight rows {top}..={bottom} span more than the row at {pointer_row}"
            );
            host.pointer_px = None;
            sync_chrome_hover(host);
            host.dirty = true;
            rasterize_frame(host, pixels, size.width, size.height, false);
        }
    }
    host.sidebar_scroll = 0;
    host.dirty = true;
    rasterize_frame(host, pixels, size.width, size.height, false);
}

pub(super) fn verify(host: &mut HostState) {
    host.preedit = Preedit::default();
    host.find = FindMode::default();
    host.theme_picker = None;
    host.session_prompt = None;
    host.space_picker = None;
    host.space_panel = None;
    host.space_rail.edit = None;
    host.palette = None;
    host.hover_target = None;
    host.modifiers = ModifiersState::empty();
    host.footer_until = None;
    close_context_menu(host);
    let size = host.window.inner_size();
    let mut pixels = vec![0x12345678; size.width as usize * size.height as usize];
    rasterize_frame(host, &mut pixels, size.width, size.height, false);
    run_cases(host, &mut pixels, cases());
    verify_ctrl_shift_b(host, &mut pixels);
    verify_same_length_background(host, &mut pixels);
    verify_idle(host, &mut pixels);

    let layout = host.spacing.layout;
    host.spacing.layout = config::LayoutMode::Sidebar;
    App::refit_geom(host, host.window.inner_size(), Some("test"));
    graphite_rail(host, 40);
    rasterize_frame(host, &mut pixels, size.width, size.height, false);
    run_cases(host, &mut pixels, sidebar_cases());
    run_cases(host, &mut pixels, cases());
    // The cases above empty the rail on undo; the hover checks want many Spaces.
    graphite_rail(host, 40);
    verify_sidebar_hover_moves(host, &mut pixels);
    verify_sidebar_highlight_under_pointer(host, &mut pixels);
    host.spacing.layout = layout;
    App::refit_geom(host, host.window.inner_size(), Some("test"));
    graphite_rail(host, 0);
    rasterize_frame(host, &mut pixels, size.width, size.height, false);
    verify_header_drag_moves(host, &mut pixels);
}

/// A Graphite pane-header drag paints a chip at the pointer over the panes.
/// Each move must clear the chip from where it was and draw it where the
/// pointer is, also with the drag toast off, when nothing else on screen
/// changes with it.
fn verify_header_drag_moves(host: &mut HostState, pixels: &mut Vec<u32>) {
    let toaster = host.drag_toaster;
    host.drag_toaster = false;
    // With two panes the light cycle sweeps the rings over time; keep them
    // still so a retained frame can be compared with a full one.
    let motion = host.reduced_motion;
    host.reduced_motion = true;
    if host.mux.pane_count() < 2 {
        host.mux
            .split_focused("/bin/cat", &[], prismattyc_mux::Axis::Horizontal, 0.5)
            .unwrap();
    }
    let pane = host.mux.focused_id();
    host.pointer_px = Some((200.0, 180.0));
    host.strip_drag = Some(StripDrag {
        kind: StripDragKind::Pane { tab: 0, pane },
        start_x: 200.0,
        start_y: 180.0,
        active: true,
    });
    // There and back: the second move also clears the first move's chip.
    for (x, y) in [(400.0, 280.0), (200.0, 180.0)] {
        let damage = repaint_matches_full(
            host,
            pixels,
            &format!("header drag to ({x}, {y})"),
            |host| {
                host.pointer_px = Some((x, y));
            },
        );
        assert_eq!(
            damage,
            FrameDamage::Full,
            "a moving header drag repaints the whole frame"
        );
    }
    host.strip_drag = None;
    host.pointer_px = None;
    host.drag_toaster = toaster;
    host.reduced_motion = motion;
    host.dirty = true;
    let size = host.window.inner_size();
    rasterize_frame(host, pixels, size.width, size.height, false);
}
