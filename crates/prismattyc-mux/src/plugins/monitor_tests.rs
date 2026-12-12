// SPDX-License-Identifier: MIT

use super::*;
use prismattyc_core::activity::{ActivitySession, ActivitySessionState, ActivitySessions};

#[test]
fn a_busy_control_plane_defers_the_view_poll_until_a_later_tick() -> Result<()> {
    use std::sync::mpsc;
    let mut plane = ControlPlane::new(crate::Domain::new(), [], None)?;
    plane.enable_activity()?;
    let plane = Arc::new(Mutex::new(plane));
    let held = plane.lock().unwrap();
    let polling = Arc::clone(&plane);
    let (send, receive) = mpsc::channel();
    let task = std::thread::spawn(move || {
        let _ = send.send(local_activity_page(&polling, true, None, 1));
    });
    let result = receive.recv_timeout(Duration::from_secs(1));
    drop(held);
    task.join().unwrap();
    assert!(matches!(result?, Err(read::Error::RateLimited)));
    assert!(local_activity_page(&plane, true, None, 1).is_ok());
    Ok(())
}

#[test]
fn a_pixel_budget_failure_switches_to_cells_once() {
    let mut viewport = frame::Viewport {
        columns: 100,
        rows: 24,
        pixels: Some(frame::PixelSize {
            width: 8,
            height: 16,
        }),
    };
    let mut recovery = ViewRecovery::default();
    assert!(recovery.after(Interruption::OutOfFuel, &mut viewport));
    assert!(viewport.pixels.is_none());
    assert!(recovery.notice.unwrap().contains("Showing cells"));
    assert!(!recovery.after(Interruption::OutOfFuel, &mut viewport));
}

#[cfg(unix)]
#[test]
#[ignore = "requires the matching daemon with a bundled monitor"]
fn a_guest_epoch_timeout_redraws_the_same_view_once() -> Result<()> {
    let socket = super::tests::socket();
    let directory = socket.parent().unwrap();
    let plane = Arc::new(Mutex::new(ControlPlane::new(
        crate::Domain::new(),
        [],
        None,
    )?));
    let mut manager = Manager::new(&socket, &directory.join("state"), Arc::downgrade(&plane))?;
    manager.store = Store::new(directory.join("store"))?;
    manager.executable = std::env::current_exe()?
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("pmuxd");
    let manager = Arc::new(manager);
    let id = DEFAULT_PLUGINS[0];
    ensure!(
        manager.seed_one(&Catalog::bundled()?, id)?,
        "missing bundled monitor"
    );
    let viewport = frame::Viewport {
        columns: 100,
        rows: 24,
        pixels: None,
    };
    let open = || -> Result<String> {
        match manager.open_view(
            "terminal",
            id,
            "main".into(),
            viewport,
            Default::default(),
            None,
        )? {
            Reply::ViewOpened { handle } => Ok(handle),
            _ => bail!("expected a view handle"),
        }
    };
    let quit = frame::Event::Key(frame::Key {
        code: frame::KeyCode::Character('q'),
        modifiers: 0,
    });
    let control = open()?;
    assert_eq!(
        manager.view_event("terminal", &control, quit)?,
        Reply::ViewClosed { handle: control }
    );
    let handle = open()?;
    let interrupt_quit = || -> Result<Reply> {
        {
            let mut state = manager.state.lock().unwrap();
            let worker = state.views[&handle].worker.clone();
            let worker = state.workers.get_mut(&worker).unwrap();
            worker.cancel.cancel();
            worker.phase = Phase::Running(Arc::new(ActiveWorker::with_epoch_interrupt(directory)?));
        }
        manager.view_event("terminal", &handle, quit)
    };
    // Replaying quit would close the replacement instead of leaving it ready to draw.
    assert_eq!(interrupt_quit()?, Reply::Idle);
    let tick = frame::Event::Tick(frame::Clock {
        wall_ms: 1000,
        monotonic_ms: 0,
    });
    let Reply::Frame {
        handle: redrawn,
        content,
        ..
    } = manager.view_event("terminal", &handle, tick)?
    else {
        bail!("expected the replacement monitor to draw");
    };
    assert_eq!(redrawn, handle);
    assert!(super::super::decode_frame(&content, &viewport)?
        .text()
        .contains("view has restarted"));
    let second = interrupt_quit().unwrap_err();
    assert_eq!(
        second.downcast_ref::<Interruption>(),
        Some(&Interruption::Stopped)
    );
    assert!(second.to_string().contains("worker stopped"));
    assert!(!manager.state.lock().unwrap().views.contains_key(&handle));
    drop(manager);
    std::fs::remove_dir_all(directory)?;
    Ok(())
}

struct Fleet(u64);

impl ActivityProvider for Fleet {
    fn endpoints(&mut self) -> Result<Vec<read::Endpoint>, read::Error> {
        Ok(vec![read::Endpoint {
            handle: 1,
            label: "local".into(),
            kind: read::EndpointKind::Local,
            min_interval_ms: 250,
        }])
    }

    fn poll(
        &mut self,
        _: u64,
        _: Option<ActivityCursor>,
        _: u16,
    ) -> Result<ActivityPage, read::Error> {
        Ok(ActivityPage {
            epoch: "abcd".into(),
            oldest_sequence: 1,
            current_sequence: 0,
            records: Vec::new(),
            cursor: ActivityCursor {
                epoch: "abcd".into(),
                sequence: 0,
            },
            has_more: false,
            reset: None,
            sessions: Some(ActivitySessions {
                observed_at_ms: 1000,
                seats: (1..=self.0)
                    .map(|id| ActivitySession {
                        seat: prismattyc_core::AgentId::new(format!("seat-{id}")).unwrap(),
                        session_id: id,
                        state: ActivitySessionState::Working,
                        last_output_at_ms: Some(1000),
                        harness: None,
                        model: None,
                        quota: None,
                        project: None,
                        program_statuses: Vec::new(),
                    })
                    .collect(),
            }),
        })
    }

    fn remove_stopped(&mut self, _: u64, _: u64) -> Result<manage::Removal, String> {
        Err("unavailable".into())
    }
}

#[test]
#[ignore = "requires a build with the production monitor package embedded"]
fn packaged_monitor_draws_large_pixel_frames_with_fuel_to_spare() -> Result<()> {
    let catalog = Catalog::bundled()?;
    let archive = catalog.get(DEFAULT_PLUGINS[0], None)?.download()?;
    let package = Package::parse(&archive)?;
    let runtime = pmux_plugin_runtime::Runtime::new()?;
    // The reported viewport with seven seats, a tall pixel view, and a dense
    // raster just under the byte limit after reserving space for the cell grid.
    let dense_raster_limit = MAX_FRAME_BYTES - 132 * 30 * 160 - 256;
    for (columns, rows, width, height, seats, minimum_raster) in [
        (198, 42, 22, 44, 7, 0),
        (100, 110, 20, 40, 1, 1),
        (132, 30, 25, 68, 4, dense_raster_limit * 98 / 100),
    ] {
        let viewport = frame::Viewport {
            columns,
            rows,
            pixels: Some(frame::PixelSize { width, height }),
        };
        let reference = lifecycle::ViewReference {
            id: 7,
            contribution: "main".into(),
            viewport,
            preferences: Default::default(),
        };
        let context = context(
            &package.manifest,
            &default_grants(DEFAULT_PLUGINS[0]).into_iter().collect(),
            lifecycle::Role::View(reference),
        )?;
        let mut active = runtime
            .prepare(
                &package.component,
                context,
                Box::new(Fleet(seats)),
                package.assets.clone(),
            )?
            .activate();
        let mut graphite_bytes = 0;
        let mut frames = 0;
        for tick in 0..4 {
            let reply = active.handle(lifecycle::Message::View(lifecycle::ViewEvent {
                id: 7,
                event: frame::Event::Tick(frame::Clock {
                    wall_ms: 1000,
                    monotonic_ms: tick * 40,
                }),
            }))?;
            let (remaining, budget) = active.call_fuel()?;
            let tiles = match reply {
                lifecycle::Reply::Frame(f) => {
                    let frame = ValidatedFrame::new(f.content, &viewport)?;
                    assert!(frame.text().contains("seat-1"));
                    frames += 1;
                    let bytes = frame
                        .content()
                        .tiles
                        .iter()
                        .map(|tile| tile.rgba.len())
                        .sum::<usize>();
                    if frame.content().tiles.iter().any(|tile| tile.y == 0) {
                        graphite_bytes = bytes;
                    }
                    bytes
                }
                lifecycle::Reply::Idle => 0,
                _ => bail!("unexpected monitor reply"),
            };
            eprintln!(
                "{columns}x{rows} at {width}x{height}, tick {tick}: {} fuel, {tiles} raster bytes",
                budget - remaining
            );
            assert!(remaining >= budget / 5, "less than 20% compute headroom");
        }
        assert!(frames >= 2, "the monitor did not keep drawing");
        assert!(
            graphite_bytes >= minimum_raster,
            "{graphite_bytes} Graphite raster bytes"
        );
    }
    Ok(())
}
