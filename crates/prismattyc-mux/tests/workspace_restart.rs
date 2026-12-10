//! Exercise process lifetime and durable state through the real daemon and CLI.
#![cfg(unix)]

use std::path::Path;

fn run(case: &str) -> serde_json::Value {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/native/login-restore-e2e.py");
    let bins = Path::new(env!("CARGO_BIN_EXE_pmux")).parent().unwrap();
    let output = prismattyc_process::spawn(
        prismattyc_process::capture_command("python3")
            .arg(script)
            .args(["--bins", bins.to_str().unwrap(), "--case", case]),
    )
    .and_then(std::process::Child::wait_with_output)
    .expect("run isolated restart test");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("restart proof result")
}

#[test]
fn single_instance_restart_never_spawns_duplicate_children() {
    let proof = run("single-instance");
    assert_eq!(proof["child_launches"], 1);
}

#[test]
fn concurrent_cli_starts_wait_for_one_daemon() {
    let proof = run("concurrent");
    assert_eq!(proof["callers"], 6);
    assert_eq!(proof["single_daemon"], true);
}

#[test]
fn foreground_replay_keeps_the_shell_and_respects_policy_changes() {
    let proof = run("foreground");
    assert_eq!(proof["command"], "resumed");
    assert_eq!(proof["policy_change"], "honored");
}

#[test]
fn foreground_replay_survives_a_versioned_binary_update() {
    let proof = run("stable-replay");
    assert_eq!(proof["saved_command"], "fixture-agent 117");
    assert_eq!(proof["updated_binary"], "resumed");
}

#[test]
fn reboot_restores_saved_sessions_and_mail() {
    let proof = run("reboot");
    assert_eq!(proof["sessions"], 3);
    assert_eq!(proof["mail"], "recovered");
    assert_eq!(proof["space"], "restored");
}

#[test]
fn crashed_daemon_restarts_but_stop_does_not() {
    let proof = run("supervisor");
    assert_eq!(proof["daemon_replaced"], true);
    assert_eq!(proof["intentional_stop"], "honored");
}

#[test]
fn a_daemon_started_by_up_comes_back_after_sigkill_with_its_sessions() {
    let proof = run("up-crash-restart");
    assert_eq!(proof["daemon_replaced"], true);
    assert_eq!(proof["cause"], "killed by SIGKILL");
    assert!(proof["restored"].as_u64().unwrap() >= 1);
}

#[test]
fn quick_crashes_stop_after_five_and_up_and_restart_print_the_cause() {
    let proof = run("crash-loop");
    assert_eq!(proof["crashes"], 5);
    assert_eq!(proof["cause"], "too many open files");
}

#[test]
fn overlapping_ups_both_report_the_failed_start() {
    let proof = run("up-overlap-crash");
    assert_eq!(proof["callers"], 2);
    assert_eq!(proof["both_told"], true);
}

#[test]
fn sigterm_mid_output_keeps_the_layout_and_the_scrollback_tail() {
    let proof = run("sigterm-save");
    assert_eq!(proof["exit"], 0);
    assert_eq!(proof["layout"], "restored");
}

#[test]
fn workspace_snapshots_list_and_restore_an_earlier_layout() {
    let proof = run("snapshots-cli");
    assert_eq!(proof["restored_earlier"], true);
    assert_eq!(proof["kept_replaced"], true);
}

#[test]
fn a_crash_restores_the_sessions_with_login_restore_off() {
    let proof = run("crash-restore-login-off");
    assert!(proof["restored"].as_u64().unwrap() >= 1);
    assert_eq!(proof["login_restore"], "disabled");
}

#[test]
fn a_crash_never_restores_an_out_of_date_save() {
    let proof = run("stale-save-set-aside");
    assert_eq!(proof["set_aside"], true);
}

#[test]
fn a_fresh_start_does_not_import_an_old_session_from_a_saved_space() {
    let proof = run("stale-save-archived-space");
    assert_eq!(proof["sessions_after"], serde_json::json!(["default"]));
}

#[test]
fn a_fresh_start_survives_a_first_attempt_that_fails() {
    let proof = run("stale-save-fresh-retry");
    assert_eq!(proof["sessions_after"], serde_json::json!(["default"]));
}

#[test]
fn an_adopted_daemon_gone_before_the_first_look_does_not_restore_an_old_save() {
    let proof = run("adopt-gone-first-look");
    assert_eq!(proof["sessions_after"], serde_json::json!(["default"]));
    assert_eq!(proof["set_aside"], true);
}

#[test]
fn a_crash_starts_fresh_when_the_out_of_date_save_cannot_be_moved() {
    let proof = run("stale-save-read-only");
    assert_eq!(proof["set_aside"], false);
    assert_eq!(proof["sessions_after"], serde_json::json!(["default"]));
}

#[test]
fn saved_space_migration_respects_explicit_opt_out() {
    let proof = run("migration");
    assert_eq!(proof["saved_space"], "restored");
    assert_eq!(proof["opt_out"], "honored");
}

#[test]
fn invalid_checkpoint_never_launches_children_or_replaces_saved_state() {
    let proof = run("corrupt");
    assert_eq!(proof["child_launches"], 1);
    assert_eq!(proof["checkpoint_preserved"], true);
}

#[test]
fn cli_only_install_stays_opted_out_after_saving_a_space_and_restarting() {
    let proof = run("new-install");
    assert_eq!(proof["first_space"], "still opted out");
    assert_eq!(proof["restart"], "still opted out");
}

#[test]
fn a_live_update_keeps_running_programs_their_screens_and_input() {
    let proof = run("live-update");
    assert_eq!(proof["program"], "kept");
    assert_eq!(proof["screen"], "kept");
    assert_eq!(proof["restart"], "updated_live");
}

#[test]
fn a_failed_live_update_leaves_the_server_or_restores_the_sessions() {
    let proof = run("live-update-fallbacks");
    assert_eq!(proof["probe_refused"], "unchanged");
    assert_eq!(proof["exec_failed"], "restored");
    assert_eq!(proof["import_failed"], "restored");
}

#[test]
fn a_newer_pmux_updates_a_server_of_the_previous_generation_live() {
    let proof = run("live-update-previous");
    assert_eq!(proof["versions"], "previous");
    assert_eq!(proof["changed"], "refused, nothing stopped");
    assert_eq!(proof["restart"], "updated_live");
    assert_eq!(proof["program"], "kept");
    assert_eq!(proof["screen"], "kept");
    assert_eq!(proof["consent_restore"], "refused");
    assert_eq!(proof["delete"], "consented sessions ended");
}

#[test]
fn a_live_update_keeps_the_first_pane_with_either_launch_form() {
    let proof = run("live-update-launch-forms");
    assert_eq!(
        proof["kept"],
        serde_json::json!(["/bin/sh -i", "-- /bin/sh -i"])
    );
}

#[test]
fn interactive_attach_repaints_and_forwards_input_after_a_live_update() {
    let proof = run("live-update-attach");
    assert_eq!(proof["observed"], format!("after-{}", proof["shell_pid"]));
}

#[test]
fn a_plain_restart_hands_running_sessions_to_the_new_server() {
    let proof = run("restart-hands-off");
    assert_eq!(proof["daemon"], "updated_live");
    assert_eq!(proof["pids"], "kept");
    assert_eq!(proof["scrollback"], "kept");
}

#[test]
fn a_refused_hand_off_restores_the_sessions_without_asking() {
    let proof = run("restart-falls-back");
    assert_eq!(proof["refused"], "restored");
    assert_eq!(proof["scrollback"], "kept");
}

#[test]
fn a_hand_off_that_never_answers_fails_closed_and_leaves_its_server_running() {
    let proof = run("restart-hand-off-timeout");
    assert_eq!(proof["sessions"], "left running");
    assert_eq!(proof["recovery"], "restored");
}

#[test]
fn a_silent_server_after_an_accepted_hand_over_is_left_running() {
    let proof = run("restart-silent-hand-off");
    assert_eq!(proof["server"], "left running");
    assert_eq!(proof["pane"], "kept");
}

#[test]
fn an_older_generation_server_is_handed_over_or_left_running() {
    let proof = run("restart-previous");
    assert_eq!(proof["handed_over"], "kept");
    assert_eq!(proof["refused"], "deferred");
}

#[test]
fn a_hand_off_that_finishes_late_keeps_its_sessions_running() {
    let proof = run("restart-late-hand-off");
    assert_eq!(proof["same_pid"], "kept");
    assert_eq!(proof["other_pid"], "kept");
}

#[test]
fn a_fallback_never_stops_a_session_made_after_the_save() {
    let proof = run("restart-keeps-a-later-session");
    assert_eq!(proof["changed"], "deferred");
    assert_eq!(proof["unchanged"], "restored");
}
