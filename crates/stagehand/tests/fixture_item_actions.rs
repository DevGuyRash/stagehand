//! The client fixture, driven through the real command dispatcher with a controlled survivor and timed-action queue.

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
