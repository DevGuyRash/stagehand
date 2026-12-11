//! Run the actual clock fixture with independently controlled world, wall and physics time in Kahlua.

const FIXTURE: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const ENGINE: &str = include_str!("support/fixture_clock_sample.lua");

fn run(case: &str) {
    let mut lua = stagehand::lua::state(None).unwrap();
    for (label, code) in [("engine double", ENGINE), ("Stagehand.lua", FIXTURE), ("case", case)] {
        let chunk = lua.load(code, label).unwrap_or_else(|error| panic!("{label}: {error}"));
        lua.call(chunk, &[]).unwrap_or_else(|error| panic!("{label}: {}", stagehand::lua::error_text(&error)));
    }
}

#[test]
fn clock_sample_reports_distinct_native_world_and_physics_updates() {
    run("clockSampleTests.fixedWindow()");
}

#[test]
fn a_high_multiplier_does_not_invent_elapsed_world_time() {
    run("clockSampleTests.noWorldProgress()");
}

#[test]
fn clock_samples_are_bounded_and_do_not_replace_an_active_sample() {
    run("clockSampleTests.invalidAndBusy()");
}

#[test]
fn clock_samples_cannot_accept_a_missing_or_invalid_engine_reading() {
    run("clockSampleTests.invalidEngineStep()");
}

#[test]
fn a_world_or_wall_rewind_invalidates_the_whole_sample() {
    run("clockSampleTests.rewound()");
}

#[test]
fn ordinary_clock_polling_does_not_measure_extra_game_steps() {
    run("clockSampleTests.inactive()");
}
