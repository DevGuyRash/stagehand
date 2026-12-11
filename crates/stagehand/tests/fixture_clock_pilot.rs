//! Exercise the private day-length pilot through the actual fixture's Kahlua command and update callbacks.

const FIXTURE: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const ENGINE: &str = include_str!("support/fixture_clock_pilot.lua");

fn run(case: &str, paused_hook: bool) {
    let mut lua = stagehand::lua::state(None).unwrap();
    let controls = if paused_hook { "ARGS = {}" } else { "ARGS = {'without-paused-hook'}" };
    for (label, code) in [("controls", controls), ("engine double", ENGINE), ("Stagehand.lua", FIXTURE), ("case", case)]
    {
        let chunk = lua.load(code, label).unwrap_or_else(|error| panic!("{label}: {error}"));
        lua.call(chunk, &[]).unwrap_or_else(|error| panic!("{label}: {}", stagehand::lua::error_text(&error)));
    }
}

#[test]
fn pilot_requires_an_explicit_quiet_idle_single_player_opt_in() {
    run("clockPilotTests.optInAndIdle()", true);
}

#[test]
fn the_temporary_day_length_targets_actual_world_rate_and_restores_exactly() {
    run("clockPilotTests.success()", true);
}

#[test]
fn a_machine_too_slow_to_hit_target_does_not_report_passing() {
    run("clockPilotTests.tooSlow()", true);
}

#[test]
fn a_paused_world_rolls_back_an_expired_pulse() {
    run("clockPilotTests.paused()", true);
}

#[test]
fn no_paused_tick_hook_means_no_pilot() {
    run("clockPilotTests.lacksPauseHook()", false);
}

#[test]
fn a_changed_fixed_rate_cannot_leave_the_compressed_day_running() {
    run("clockPilotTests.otherRate()", true);
}

#[test]
fn the_lua_day_length_setter_must_be_available_and_match_its_readback() {
    run("clockPilotTests.missingSetter()", true);
    run("clockPilotTests.clampedSetter()", true);
}

#[test]
fn measured_overshoot_or_physics_changes_abort_and_restore() {
    run("clockPilotTests.overshot()", true);
    run("clockPilotTests.physicsChanged()", true);
}

#[test]
fn a_refused_restore_is_fatal_instead_of_reporting_success() {
    run("clockPilotTests.restoreFailed()", true);
}
