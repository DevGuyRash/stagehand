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

#[test]
fn a_short_pause_cannot_bias_baseline_or_mask_active_overspeed() {
    run("clockPilotTests.intervalCannotMaskOverspeed()", true);
    run("clockPilotTests.baselineCannotIncludeShortPause()", true);
}

#[test]
fn paused_or_unverified_pause_state_cannot_admit_or_complete_the_pilot() {
    run("clockPilotTests.cannotStartPaused()", true);
    run("clockPilotTests.pauseObservationMustBeTyped()", true);
    run("clockPilotTests.pauseStateLossWhileCompressedRestores()", true);
    run("clockPilotTests.pauseDuringOrdinaryTickVetoes()", true);
}

#[test]
fn even_paused_hook_can_run_during_ordinary_frames_in_either_order() {
    run("clockPilotTests.bothHookOrdersStillWorkWhileUnpaused()", true);
}

#[test]
fn the_whole_world_age_resolution_interval_must_fit_the_pilot_target() {
    run("clockPilotTests.precisionCannotRoundALowRateIntoPassing()", true);
    run("clockPilotTests.precisionCannotRoundAHighRateIntoPassing()", true);
    run("clockPilotTests.aResolvedOldWindowCanStillPass()", true);
}

#[test]
fn ambiguous_world_age_can_refuse_the_baseline_but_not_change_ordinary_clock_samples() {
    run("clockPilotTests.theBaselineMustClearlyBeSlowerBeforeAnySetter()", true);
    run("clockPilotTests.ordinaryClockSampleRemainsDiagnostic()", true);
}

#[test]
fn the_pilot_preserves_both_step_vetoes_and_refuses_an_uncertain_step() {
    run("clockPilotTests.precisionCannotHideThe59SecondVeto()", true);
    run("clockPilotTests.theRawAndPredictedOversizeVetoesStillApply()", true);
}

#[test]
fn a_relative_pilot_targets_the_measured_stock_baseline_and_qualifies_both_intervals() {
    run("clockPilotTests.relativeUsesMeasuredBaselineAndKeepsTick()", true);
    run("clockPilotTests.relativeCannotPassOnRoundedPointsOrOnlyPulseUncertainty()", true);
}

#[test]
fn a_relative_pilot_refuses_unqualifiable_or_unattainable_targets_before_any_setter() {
    run("clockPilotTests.relativeRejectsAUnitFactorAndKeepsTheExplicitOptIn()", true);
    run("clockPilotTests.relativeCannotUseAnUnresolvablyWideBaseline()", true);
    run("clockPilotTests.relativeTargetCeilingUsesUnroundedBaselineBounds()", true);
    run("clockPilotTests.relativeCannotPassViaAClampedDayLength()", true);
}

#[test]
fn a_relative_pilot_enforces_the_measured_ceiling_and_still_restores_on_oversize() {
    run("clockPilotTests.relativeMeasuredCeilingDoesNotTurnAClampIntoSuccess()", true);
    run("clockPilotTests.relativeStillUsesThe59SecondVeto()", true);
}

#[test]
fn the_legacy_absolute_target_ceiling_still_allows_the_original_measurement_band() {
    run("clockPilotTests.absoluteRequestRemainsAnAbsoluteRequestCeiling()", true);
}

#[test]
fn pilot_rate_starts_after_application_and_boundary_receipts_are_correlated() {
    run("clockPilotTests.inactiveSetterTimeCannotMaskOverspeed()", true);
    run("clockPilotTests.boundedExactReadbacksBracketSetters()", true);
    run("clockPilotTests.alreadyOriginalCannotProveHeldRestore()", true);
    run("clockPilotTests.unavailableClosingClockStillRestores()", true);
    run("clockPilotTests.failedApplyReceiptAlwaysRestores()", true);
    run("clockPilotTests.failedRestoreReceiptCannotPass()", true);
    run("clockPilotTests.stoppedPulseDoesNotEarnPassingCoverage()", true);
}

#[test]
fn a_restore_cannot_predate_the_end_of_the_measured_pulse() {
    run("clockPilotTests.backdatedClosingCannotQualify()", true);
}

#[test]
fn a_nonfinite_observation_header_cannot_qualify_a_restored_pulse() {
    run("clockPilotTests.nonfiniteRestoreHeaderCannotQualify()", true);
    run("clockPilotTests.signedFiniteHeadersStillEmitExactlyOnce()", true);
}

#[test]
fn losing_the_day_length_getter_cannot_prevent_a_restore_attempt_or_earn_a_pass() {
    run("clockPilotTests.closingReadFailureStillRestores()", true);
    run("clockPilotTests.lostDayGetterStillAttemptsRestoreAndFailsClosed()", true);
}
