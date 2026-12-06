//! What a new window starts with: its attributes, the sessions it attaches, the stored tab
//! layout, the Space it opens in, the restore prompt and the program its first pane runs.

use super::*;

/// A new window's mux, with the session each attached pane shows and when it was bound.
pub(super) struct WindowMux {
    pub(super) mux: mux::MuxRuntime,
    pub(super) attach_pane_sessions: HashMap<PaneId, String>,
    pub(super) attach_bound_at: HashMap<PaneId, SystemTime>,
}

impl App {
    /// The new window's attributes, whether it publishes an accessibility tree (it stays hidden
    /// until the tree is ready), and whether it asks for an alpha visual. Fails when `--gpu` is
    /// given to a build without GPU rendering.
    pub(super) fn window_attributes(
        &self,
    ) -> Result<(winit::window::WindowAttributes, bool, bool)> {
        // Provisional size; cell metrics re-resolved after we know scale factor.
        // `mut` is used only by the Wayland app-id block below (Linux/BSD).
        #[allow(unused_mut)]
        let os_tree = self.file_config.a11y_os_tree();
        let mut attrs = Window::default_attributes()
            .with_title("Prismattyc")
            .with_window_icon(icon::load_window_icon())
            .with_inner_size(winit::dpi::LogicalSize::new(80.0 * 9.0, 24.0 * 18.0))
            .with_visible(!os_tree);
        // App id / WM_CLASS so desktop files and compositors match the brand icon.
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs = attrs.with_name("prismattyc-host", "Prismattyc");
        }
        // Request alpha at creation time. Other platforms keep their opaque
        // visual unless configured otherwise. macOS presentation remains alpha
        // capable for hot reload, independently of the native window background.
        let want_alpha = cfg!(target_os = "macos") || wants_alpha_visual(&self.file_config);
        if wants_alpha_visual(&self.file_config) {
            attrs = attrs.with_transparent(true);
        }
        if self.cli.gpu {
            #[cfg(not(feature = "gpu"))]
            bail!(
                "prismattyc-host --gpu requires a build with --features gpu \
                 (CPU rendering remains the default; see docs/rendering.md)"
            );
        }
        Ok((attrs, os_tree, want_alpha))
    }

    /// The sessions a new window attaches (none for the config editor or while an update
    /// completes) and its startup plan: how it groups them and whether it writes the shared
    /// layout cache.
    pub(super) fn startup_targets(
        &self,
        first_window: bool,
        config_editor: bool,
        complete_update: bool,
    ) -> (Vec<AttachTarget>, StartupWindowPlan) {
        let attach_sessions = if config_editor || complete_update {
            Vec::new()
        } else {
            startup_attach_targets(
                first_window || self.restart_view.is_some(),
                &self.cli.attach_sessions,
            )
            .to_vec()
        };
        let startup = if config_editor {
            StartupWindowPlan {
                attach: StartupAttachPlan::Bare,
                cache_writer: false,
            }
        } else {
            startup_window_plan(
                first_window,
                self.registered_host.is_some(),
                !attach_sessions.is_empty(),
            )
        };
        (attach_sessions, startup)
    }

    /// Settles a window just stored: its theme, whether it writes the layout cache and starts
    /// fresh, the configured answer to the restore prompt, the Space rail hint, and focus for
    /// the config editor (and on Windows, a focus request that arrived before it opened).
    pub(super) fn settle_new_window(
        &mut self,
        id: WindowId,
        config_editor: bool,
        complete_update: bool,
    ) {
        if let Some(host) = self.windows.get_mut(&id) {
            let configured = host.theme.clone();
            apply_host_theme(host, configured);
            host.cache_writer = !config_editor && !complete_update;
            host.local_views.fresh = complete_update
                || self
                    .file_config
                    .space_startup
                    .map(crate::config::SpaceStartup::as_str)
                    == Some("fresh");
            if host.restore_prompt.is_some() {
                match self
                    .file_config
                    .space_startup
                    .map(crate::config::SpaceStartup::as_str)
                {
                    Some("restore") => restore_prompt::finish(host, true),
                    Some("fresh") => restore_prompt::finish(host, false),
                    _ => {}
                }
            }
            if host.cache_writer {
                persist_attach_layout_from_live(host);
            }
            if !config_editor {
                maybe_space_rail_hint(host);
            }
            if config_editor {
                host.window.focus_window();
            }
            #[cfg(windows)]
            if self.pending_focus {
                self.pending_focus = false;
                instance::foreground(&host.window);
            }
        }
    }

    /// The view a restart or `PMUX_VIEW_PATH` names, and where this window's tab layout is read
    /// and written: that view, the shared cache when this window writes it, or a file of its own.
    pub(super) fn startup_layout_paths(
        &self,
        first_window: bool,
        startup: StartupWindowPlan,
        window: WindowId,
    ) -> (Option<PathBuf>, Option<PathBuf>) {
        let explicit_view = self.restart_view.clone().or_else(|| {
            first_window
                .then(|| std::env::var_os("PMUX_VIEW_PATH"))
                .flatten()
                .map(PathBuf::from)
        });
        let attach_layout_path = explicit_view.clone().or_else(|| {
            host_mux_socket().map(|socket| {
                if startup.cache_writer {
                    attach_tabs::layout_path_from_socket(&socket)
                } else {
                    attach_tabs::window_layout_path(&socket, std::process::id(), u64::from(window))
                }
            })
        });
        (explicit_view, attach_layout_path)
    }

    /// The Space this window opens in and that Space's id. When there is one, attach targets
    /// that are not live sessions of that Space are dropped.
    pub(super) fn startup_space(
        &self,
        first_window: bool,
        config_editor: bool,
        stored_layout: Option<&attach_tabs::AttachTabsFile>,
        attach_sessions: &mut Vec<AttachTarget>,
    ) -> (Option<String>, Option<String>) {
        let startup_space = if (first_window || self.restart_view.is_some()) && !config_editor {
            stored_layout
                .and_then(|layout| layout.space.clone())
                .or_else(live_env_space)
        } else {
            None
        };
        let startup_owner = startup_space
            .as_deref()
            .and_then(|name| load_space(&spaces_dir(), name).ok())
            .and_then(|space| space.id);
        if startup_space.is_some() {
            let snapshot = attach_log::live_snapshot();
            attach_sessions.retain(|target| {
                startup_owner
                    .as_ref()
                    .zip(snapshot.as_ref())
                    .is_some_and(|(owner, snapshot)| {
                        snapshot.sessions.iter().any(|session| {
                            session.id.to_string() == target.session
                                && session.space_id.as_ref() == Some(owner)
                        })
                    })
            });
        }
        (startup_space, startup_owner)
    }

    /// The restore prompt the first window that writes the shared cache offers: the stored
    /// layout, or the mux's saved workspace, when it belongs to the current Space. Unless startup
    /// is set to fresh, it is armed to log in to the mux when the mux asks for a login.
    pub(super) fn startup_restore_prompt(
        &self,
        complete_update: bool,
        startup: StartupWindowPlan,
        attach_layout_path: Option<&PathBuf>,
    ) -> Option<restore_prompt::RestorePrompt> {
        let mut restore_prompt = if !complete_update
            && startup.cache_writer
            && startup.attach == StartupAttachPlan::Bare
        {
            attach_layout_path
                .and_then(|path| attach_tabs::load(path))
                .or_else(|| {
                    host_mux_socket().and_then(|socket| {
                        prismattyc_mux::workspace::load(&socket)
                            .ok()
                            .flatten()
                            .or_else(|| {
                                prismattyc_mux::workspace::Workspace::from_saved_spaces(&socket)
                                    .ok()
                                    .flatten()
                            })
                            .and_then(|saved| saved.view)
                    })
                })
                .filter(|layout| restore_prompt::cache_matches_space(layout, &spaces_dir()))
                .and_then(restore_prompt::RestorePrompt::new)
        } else {
            None
        };
        if self
            .file_config
            .space_startup
            .map(crate::config::SpaceStartup::as_str)
            != Some("fresh")
        {
            if let Some(prompt) = restore_prompt.as_mut() {
                if let Some(socket) =
                    host_mux_socket().filter(|s| prismattyc_mux::login::enabled(s).unwrap_or(false))
                {
                    prompt.arm(socket, find_mux_bin(), Arc::clone(&self.wake));
                }
            }
        }
        restore_prompt
    }

    /// The program the first pane runs: the empty Space placeholder while an update completes
    /// or when a Space opens with nothing to attach, the config editor, or the attach command.
    pub(super) fn startup_boot_command(
        &self,
        complete_update: bool,
        editor_command: Option<EditorCommand>,
        has_startup_space: bool,
        attach_sessions: &[AttachTarget],
        attach_groups: &[(String, Vec<AttachTarget>)],
    ) -> (String, Vec<String>) {
        if complete_update {
            (mux::EMPTY_SPACE_PROGRAM.to_string(), Vec::new())
        } else if let Some(command) = editor_command {
            (command.program, command.args)
        } else if has_startup_space && attach_sessions.is_empty() {
            (mux::EMPTY_SPACE_PROGRAM.to_string(), Vec::new())
        } else {
            attach_boot_command(attach_sessions, &self.cli, attach_groups)
        }
    }

    /// The new window's presentation: the backend, whether it carries alpha, whether macOS blurs
    /// behind the window, and whether it presents through an IOSurface. Prints a notice when
    /// the config asks for transparency or blur this window cannot give.
    pub(super) fn open_window_present(
        &self,
        window: &Arc<Window>,
        want_alpha: bool,
    ) -> Result<(PresentBackend, bool, bool, bool)> {
        #[cfg(target_os = "macos")]
        let use_iosurface = self.macos_present == config::MacosPresent::Iosurface;
        #[cfg(not(target_os = "macos"))]
        let use_iosurface = false;
        let present = open_present_backend(
            window.clone(),
            want_gpu_panes(
                self.cli.gpu,
                &self.file_config,
                std::env::var("PRISMATTYC_RENDERER").ok().as_deref(),
            ),
            want_alpha,
            self.file_config.window_blur(),
            use_iosurface,
        )?;
        let alpha_visual = want_alpha && present.carries_alpha(window);
        if wants_alpha_visual(&self.file_config) && !alpha_visual {
            eprintln!("prismattyc-host: {}", ALPHA_UNSUPPORTED_NOTICE);
        }
        #[cfg(target_os = "macos")]
        let native_window_blur = alpha_visual
            && self.file_config.window_blur()
            && macos_window::set_window_blur(window, true);
        #[cfg(not(target_os = "macos"))]
        let native_window_blur = false;
        let blur_installed = native_window_blur || present.blur_active();
        let blur_surface = if cfg!(target_os = "macos") {
            BlurSurface::Macos
        } else {
            BlurSurface::Compositor
        };
        if blur_notice(self.file_config.window_blur(), blur_surface, blur_installed) {
            eprintln!("prismattyc-host: {}", BLUR_UNSUPPORTED_NOTICE);
        }
        Ok((present, alpha_visual, native_window_blur, use_iosurface))
    }

    /// Spawns the window's mux with its first pane running the boot program. Then it either
    /// splits that pane until there are `pane_count`, alternating right and down, or opens the
    /// attached sessions as tabs and notes when each pane was bound to its session. A
    /// `PRISMATTYC_MAIL_ATTENTION` depth marks the focused pane.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_window_mux(
        &self,
        window: &Window,
        font: &FontMetrics,
        geom: mux::HostGeom,
        (boot_program, boot_args): (&str, &[String]),
        startup_owner: Option<String>,
        split_only: bool,
        pane_count: usize,
        grouped: &attach_tabs::AttachGroups,
    ) -> Result<WindowMux> {
        let (cols, rows) = size_to_cells(window.inner_size(), font, geom);
        let mut attach_pane_sessions: HashMap<PaneId, String> = HashMap::new();
        let mut attach_bound_at: HashMap<PaneId, SystemTime> = HashMap::new();
        let mut mux = mux::MuxRuntime::spawn_with_geom(
            boot_program,
            boot_args,
            cols,
            rows,
            geom,
            self.cli.experimental(),
            self.cli.alt_screen_scrollback || self.file_config.alt_screen_scrollback(),
            Some(self.wake.clone()),
        )
        .with_context(|| format!("spawn {boot_program:?}"))?;
        mux.space_id = startup_owner;
        if split_only {
            for index in 1..pane_count {
                let axis = if index % 2 == 1 {
                    prismattyc_mux::Axis::Horizontal
                } else {
                    prismattyc_mux::Axis::Vertical
                };
                mux.split_focused(&self.cli.program, &self.cli.child_args, axis, 0.5)?;
            }
        } else {
            let pane_sessions = open_attach_session_tabs(&mut mux, grouped)?;
            seed_attach_focus(&mut mux, grouped, &pane_sessions);
            attach_pane_sessions = pane_sessions.into_iter().collect();
            // Stamp at creation. An empty map would let a process-wide cache
            // from before this window treat the new attachment as already gone.
            let bound_at = SystemTime::now();
            for pane in attach_pane_sessions.keys() {
                attach_bound_at.insert(*pane, bound_at);
            }
        }
        if let Ok(raw) = std::env::var("PRISMATTYC_MAIL_ATTENTION") {
            if let Ok(depth) = raw.parse::<u32>() {
                let pane = mux.focused_id().get();
                let _ = mux.apply_mail_attention(pane, depth);
            }
        }
        Ok(WindowMux {
            mux,
            attach_pane_sessions,
            attach_bound_at,
        })
    }
}

/// The stored tab layout this window starts from: loaded only when the plan (or an explicit
/// view with targets) uses the cache, and kept only when it belongs to the current Space and,
/// without an explicit view, holds every target being attached.
pub(super) fn startup_stored_layout(
    explicit_view: Option<&PathBuf>,
    attach_sessions: &[AttachTarget],
    plan: StartupAttachPlan,
    attach_layout_path: Option<&PathBuf>,
) -> Option<attach_tabs::AttachTabsFile> {
    let stored_layout = match if explicit_view.is_some() && !attach_sessions.is_empty() {
        StartupAttachPlan::ExplicitWithCache
    } else {
        plan
    } {
        StartupAttachPlan::ExplicitWithCache => {
            attach_layout_path.and_then(|path| attach_tabs::load(path))
        }
        StartupAttachPlan::Bare | StartupAttachPlan::ExplicitOneTabPerTarget => None,
    };
    // An explicit session selection must not inherit another Space's
    // global cache merely because this process becomes the registered host.
    let stored_layout = stored_layout.filter(|layout| {
        restore_prompt::cache_matches_space(layout, &spaces_dir())
            && (explicit_view.is_some()
                || attach_sessions.iter().all(|target| {
                    layout
                        .tabs
                        .iter()
                        .any(|tab| tab.sessions.contains(&target.session))
                }))
    });
    stored_layout
}
