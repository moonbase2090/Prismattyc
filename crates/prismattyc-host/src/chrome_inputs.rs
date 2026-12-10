//! The host inputs that chrome paints from, folded into one fingerprint.
//!
//! A frame renders only when presented damage says something changed. Pane
//! output and the known chrome boxes describe their own damage. Everything
//! else the chrome reads (the Graphite bar color, theme grounds, sidebar
//! scroll, the rail's rows, fonts, alpha, drags) has no box, so a change to it
//! was invisible: the frame came out with empty damage and was skipped.
//!
//! [`fingerprint`] closes that gap in one place. It destructures `HostState`
//! without a `..`, so adding a field fails the build until the field is
//! classified here, either folded into the fingerprint or listed with the
//! mechanism that already covers it. A changed fingerprint makes the composer
//! return a full frame, which is always correct.

use super::*;
use std::collections::hash_map::DefaultHasher;
use std::fmt::{self, Debug, Write as _};
use std::hash::{Hash, Hasher};

/// Streams text and words into a hasher without building a `String`.
pub(crate) struct Fingerprint(DefaultHasher);

impl Fingerprint {
    pub(crate) fn new() -> Self {
        Self(DefaultHasher::new())
    }

    pub(crate) fn word(&mut self, value: impl Hash) {
        value.hash(&mut self.0);
    }

    pub(crate) fn debug(&mut self, value: &impl Debug) {
        let _ = write!(self, "{value:?}|");
    }

    pub(crate) fn finish(&self) -> u64 {
        self.0.finish()
    }
}

impl fmt::Write for Fingerprint {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0.write(text.as_bytes());
        Ok(())
    }
}

/// Fingerprint of every host input that chrome paints from and that no
/// bounded damage box describes. Cheap enough for every presented frame.
pub(super) fn fingerprint(host: &HostState) -> u64 {
    let mut fp = Fingerprint::new();
    let HostState {
        // hashed: chrome input folded into the fingerprint
        font,
        font_base_px,
        font_zoom_steps,
        font_path,
        font_fallback,
        font_ligatures,
        font_features,
        snapshot_client,
        mux,
        local_views,
        rail_resizing,
        rail_thumb_drag,
        sidebar_scroll,
        sidebar_thumb_drag,
        sidebar_drag,
        sidebar_grip_hot,
        theme,
        space_polish,
        space_rail,
        focus_border,
        bar_color,
        tab_strip_mode,
        pane_titles,
        spacing,
        light_cycle,
        light_cycle_ms,
        light_cycle_head,
        reduced_motion,
        selective_border_rings,
        attention_badge,
        scrollbar_drag,
        strip_drag,
        space_reorder_drag,
        divider_drag,
        background_png_digest,
        background_opacity,
        background_blur_px,
        pane_opacity_active,
        overlay_opacity,
        pane_opacity_inactive,
        window_alpha,
        chrome_alpha,
        alpha_visual,
        #[cfg(feature = "gpu")]
        capture_gpu_panes,
        #[cfg(target_os = "macos")]
        window_blur_active,
        // output: what the last frame recorded: hit boxes, caches, counters
        pending_font_load: _,
        render_timer: _,
        render_timer_log_every_frame: _,
        render_frame: _,
        #[cfg(feature = "gpu")]
            gpu_chrome_retained: _,
        #[cfg(feature = "gpu")]
            gpu_panes: _,
        render_window: _,
        render_osd: _,
        pane_damage: _,
        last_pane_views: _,
        last_painted_cursor_rows: _,
        last_painted_selection: _,
        frame_pace: _,
        arm_pace_callback: _,
        frame_pacer: _,
        last_refresh_query: _,
        pre_scrim: _,
        last_layout_snapshot: _,
        last_chrome_snapshot: _,
        last_overlay_bits: _,
        backdrop_revision: _,
        backdrop_extras: _,
        last_frame_size: _,
        last_render_log: _,
        sidebar_rows: _,
        sidebar_needs_you_hits: _,
        sidebar_actions: _,
        sidebar_arrange: _,
        sidebar_list: _,
        sidebar_thumb: _,
        sidebar_row_count: _,
        sidebar_tree: _,
        sidebar_toggle: _,
        sidebar_tree_fold: _,
        sidebar_icons: _,
        server_card_buttons: _,
        palette_layout: _,
        palette_thumb_drag: _,
        dump_present: _,
        dump_present_seq: _,
        last_pulse_step: _,
        last_caret_phase_on: _,
        last_focused: _,
        border_underlay: _,
        last_cycle_step: _,
        last_walkthrough_sound: _,
        last_attention_notify: _,
        last_bell_notify: _,
        last_bell_sound: _,
        background: _,
        last_mail_depths: _,
        last_handle_titles: _,
        // The PNG bytes are digested when they are loaded or replaced; only
        // that digest is hashed each frame, so a large wallpaper does not
        // add image-sized work to typing or other paints.
        background_png: _,
        // bounded: bounded damage: hover boxes, pulse and sweep steps, pane damage, bells
        window_focused: _,
        window_occluded: _,
        pending_full_repaint: _,
        modal_scrim: _,
        cursor_cell: _,
        pulse_epoch: _,
        caret_blink_epoch: _,
        caret_blink_armed: _,
        border_anim: _,
        pane_bells: _,
        bell_flash: _,
        pointer_px: _,
        touch_tap: _,
        hover_target: _,
        hyperlink_hover: _,
        hover_blend: _,
        // overlay: transient overlay bits and modal state, see `overlay_bits` and `open_modal`
        terminal_targets: _,
        attach_picker: _,
        move_target: _,
        toast_update_action: _,
        server: _,
        server_compat: _,
        server_busy: _,
        server_card_dismissed: _,
        server_card_shown: _,
        server_card_request: _,
        theme_picker: _,
        settings: _,
        transparency: _,
        palette: _,
        dir_picker: _,
        space_picker: _,
        context_menu: _,
        space_panel: _,
        context_menu_target: _,
        context_menu_float: _,
        remote: _,
        remote_open: _,
        preedit: _,
        find: _,
        splash: _,
        restore_prompt: _,
        start_fresh_release: _,
        restart_modal: _,
        tab_overview: _,
        session_prompt: _,
        walkthrough: _,
        walkthrough_demo: _,
        bell_toasts: _,
        drag_toaster: _,
        status_history: _,
        config_error: _,
        config_path: _,
        footer_until: _,
        tab_rename: _,
        title_notice: _,
        // unpainted: never read by a painter: input routing, IO, plumbing, announcements
        window: _,
        #[cfg(target_os = "macos")]
            _clipboard_responder: _,
        present: _,
        #[cfg(feature = "gpu")]
            cpu_use_iosurface: _,
        font_loader: _,
        pending_session_focus: _,
        sidebar_drag_at: _,
        sidebar_grip_at: _,
        terminal_messages: _,
        modifiers: _,
        left_button_down: _,
        suppress_left_release: _,
        caption_click: _,
        app_mouse_button: _,
        last_app_mouse_cell: _,
        multi_click: _,
        link_click_gesture: _,
        clipboard: _,
        theme_overrides: _,
        ui_wake: _,
        palette_recent: _,
        palette_recent_path: _,
        space_team_focus: _,
        team_attention_feed: _,
        ui_events_last: _,
        launch_window: _,
        launch_first_frame_pending: _,
        ui_events_pending: _,
        e2e_dismiss_at: _,
        e2e_second_dump_at: _,
        walkthrough_save_after_open: _,
        keymap: _,
        smart_ctrl_c: _,
        #[cfg(native_transport)]
            native_blink: _,
        visual_bell: _,
        pane_visual_bell: _,
        audible_bell: _,
        walkthrough_audio: _,
        bell_toaster: _,
        bell_toaster_ms: _,
        toasts: _,
        link_click_mode: _,
        async_paste: _,
        paste_jobs: _,
        os_notify_bell: _,
        attention_sound: _,
        os_notify_attention: _,
        dirty: _,
        layout_dirty: _,
        space_reorder_enabled: _,
        space_autosave_enabled: _,
        restore_blank_terminals: _,
        space_client: _,
        space_command_pending: _,
        space_poll_loaded: _,
        divider_cursor: _,
        attach_layout: _,
        attach_layout_path: _,
        attach_pane_sessions: _,
        pending_exited_cleanups: _,
        attach_bound_at: _,
        attach_daemon_pid: _,
        attach_rebound_same_id: _,
        adopted: _,
        #[cfg(windows)]
            windows_scan: _,
        #[cfg(windows)]
            windows_agents: _,
        #[cfg(windows)]
            windows_server_pid: _,
        #[cfg(windows)]
            windows_cwds: _,
        space_opens: _,
        activity_monitor: _,
        space_open_observation: _,
        last_space_open: _,
        last_space_refresh: _,
        space_epoch: _,
        observed_space_sessions: _,
        attach_cache_stamp: _,
        attach_own_stamp: _,
        file_writer: _,
        pending_attach_write: _,
        attach_write_retry_used: _,
        force_attach_write: _,
        cache_writer: _,
        a11y: _,
        a11y_announce: _,
        announce_memory: _,
        pending_mail_announce: _,
        pending_attention_announce: _,
        pending_selection_announce: _,
        pending_title_announce: _,
    } = host;

    // Fonts: a face or size change moves every glyph in the chrome.
    fp.word((font.cell_w, font.cell_h));
    fp.word(font_base_px.to_bits());
    fp.word(*font_zoom_steps);
    fp.debug(font_path);
    fp.debug(font_fallback);
    fp.word(*font_ligatures);
    fp.debug(font_features);

    // Theme grounds, and the chrome presets that read them.
    fp.word(&theme.id);
    for color in [
        theme.default_fg,
        theme.default_bg,
        theme.chrome_fg,
        theme.chrome_bg,
        theme.tab_active_bg,
        theme.pane_backdrop,
        theme.pane_border,
        theme.overlay_bg,
        theme.unseen_badge,
        theme.mail_letter,
        theme.active_badge,
        theme.attention_badge,
    ] {
        fp.word(color);
    }
    fp.debug(bar_color);
    fp.debug(tab_strip_mode);
    fp.debug(pane_titles);
    fp.debug(spacing);
    fp.word(*focus_border);
    fp.word((*light_cycle, *light_cycle_ms, *light_cycle_head));
    fp.word((*reduced_motion, *selective_border_rings, *attention_badge));

    // Surface alpha, blur and the background image.
    fp.word((*window_alpha, *chrome_alpha, *alpha_visual));
    #[cfg(feature = "gpu")]
    fp.word(*capture_gpu_panes);
    fp.word((
        background_opacity.to_bits(),
        background_blur_px,
        pane_opacity_active.to_bits(),
        pane_opacity_inactive.to_bits(),
        overlay_opacity.to_bits(),
    ));
    // Digest of the image bytes, computed at load/replace, so same-length
    // replacements still change the fingerprint without hashing the file
    // on every frame.
    fp.word(*background_png_digest);
    #[cfg(target_os = "macos")]
    fp.word(*window_blur_active);

    // Sidebar and rail state with no chrome box.
    fp.word((*sidebar_scroll, *sidebar_grip_hot));
    fp.word((sidebar_drag.is_some(), sidebar_thumb_drag.is_some()));
    fp.word((*rail_resizing, rail_thumb_drag.is_some()));
    space_rail.paint_signature(&mut fp);
    fp.word((
        space_polish.failed,
        space_polish.armed,
        space_polish.save_in_flight,
        space_polish.undo.is_some(),
        space_polish.changed.as_ref().map(|(name, _)| name),
    ));
    fp.word(
        snapshot_client
            .as_deref()
            .map(snapshot_client::SnapshotClient::observed_revision),
    );
    if spacing.layout == config::LayoutMode::Sidebar {
        sidebar_tree_inputs(&mut fp, mux, local_views);
    }

    // Drag visuals.
    fp.word(scrollbar_drag.map(|drag| drag.pane));
    fp.word(strip_drag.map(|drag| (drag.active, format!("{:?}", drag.kind))));
    fp.word(
        space_reorder_drag
            .as_ref()
            .map(|drag| (drag.active, &drag.name)),
    );
    fp.word(divider_drag.is_some());
    fp.finish()
}

/// The sidebar tree reads session names and parked views that the strip
/// snapshot does not carry.
fn sidebar_tree_inputs(
    fp: &mut Fingerprint,
    mux: &mux::MuxRuntime,
    local_views: &local_views::Views,
) {
    for (_, panes) in mux.tab_panes() {
        for pane in panes {
            fp.word((mux.attach_name_of(pane), mux.attach_session_of(pane)));
        }
    }
    let mut parked: Vec<_> = local_views.parked.iter().collect();
    parked.sort_unstable_by(|a, b| a.0.cmp(b.0));
    for (owner, view) in parked {
        fp.word(owner);
        for info in view.mux.tab_infos() {
            fp.word((
                &info.title,
                &info.fixed_name,
                info.selected,
                info.unseen,
                info.attention,
                info.handles,
                &info.handle_titles,
                &info.pane_title,
                &info.git_label,
            ));
        }
        fp.word(view.mux.tab_pane_mail());
        fp.word(view.mux.tab_pane_attention());
    }
}
