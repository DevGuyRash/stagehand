//! The client fixture's actions, driven through the real dispatcher with a controlled survivor and queue.

const SHARED: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const CLIENT: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/client/StagehandClient.lua");
const CLOCK_AND_SURVIVOR: &str = include_str!("support/fixture_item_actions.lua");

fn run(case: &str) {
    let mut lua = stagehand::lua::state(None).unwrap();
    for (name, source) in
        [("survivor", CLOCK_AND_SURVIVOR), ("Stagehand.lua", SHARED), ("StagehandClient.lua", CLIENT), ("case", case)]
    {
        let chunk = lua.load(source, name).unwrap_or_else(|err| panic!("{name}: {err}"));
        lua.call(chunk, &[]).unwrap_or_else(|err| panic!("{name}: {}", stagehand::lua::error_text(&err)));
    }
}

#[test]
fn equip_waits_for_the_requested_item_in_both_hands() {
    run("itemActions.equip()");
}

#[test]
fn wear_waits_for_the_requested_item_not_its_type() {
    run("itemActions.wear()");
}

#[test]
fn a_missing_item_fails_without_queuing_anything() {
    run("itemActions.missing()");
}

#[test]
fn a_refusal_from_the_vanilla_queue_is_not_success() {
    run("itemActions.refused()");
}

#[test]
fn a_cancelled_action_fails_without_touching_other_work() {
    run("itemActions.cancel()");
}

#[test]
fn losing_the_survivor_fails_without_waiting_for_timeout() {
    run("itemActions.dead()");
}

#[test]
fn a_stalled_action_times_out_on_the_wall_clock() {
    run("itemActions.timeout()");
}

#[test]
fn item_confirmation_requires_a_readback_before_the_wall_deadline() {
    run(r#"itemActions.delayedReadback("equip", 29999, "ok")"#);
    run(r#"itemActions.delayedReadback("equip", 30000, "fail")"#);
    run(r#"itemActions.delayedReadback("wear", 29999, "ok")"#);
    run(r#"itemActions.delayedReadback("wear", 30001, "fail")"#);
}

#[test]
fn eat_refuses_an_explicitly_missing_food_without_using_a_default() {
    run("itemActions.explicitEatMissing()");
}

#[test]
fn eat_without_any_default_food_does_not_cancel_the_current_action() {
    run("itemActions.defaultEatMissing()");
}

#[test]
fn eat_starts_with_the_explicit_item_even_when_a_default_exists() {
    run("itemActions.explicitEat()");
}

#[test]
fn eat_starts_with_the_default_only_when_no_item_is_requested() {
    run("itemActions.defaultEat()");
}

#[test]
fn sit_waits_for_its_own_completed_transition_and_observed_posture() {
    run("sitActions.confirmed()");
}

#[test]
fn sit_cannot_use_another_actions_posture_or_stale_completion() {
    run("sitActions.unowned(true)");
    run("sitActions.unowned(false)");
}

#[test]
fn sit_does_not_confirm_an_incomplete_animation_or_a_survivor_who_already_stood_up() {
    run("sitActions.notSeated(false)");
    run("sitActions.notSeated(true)");
}

#[test]
fn sit_reports_queue_refusal_without_waiting() {
    run("sitActions.refused()");
}

#[test]
fn sit_reports_cancellation_without_touching_the_other_action() {
    run(r#"sitActions.cancelled("stop")"#);
    run(r#"sitActions.cancelled("forceCancel")"#);
}

#[test]
fn sit_leaves_an_already_seated_survivor_and_their_current_action_alone() {
    run("sitActions.alreadySeated()");
}

#[test]
fn sit_times_out_on_wall_clock_and_does_not_confirm_late_completion() {
    run("sitActions.timeout()");
}
