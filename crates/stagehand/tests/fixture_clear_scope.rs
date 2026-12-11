//! The real Stagehand clear verb through its command dispatcher, with controlled world and roster calls.
const SHARED: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const SERVER: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/server/StagehandServer.lua");
const WORLD: &str = include_str!("support/fixture_clear_scope.lua");

fn run(case: &str) {
    let mut lua = stagehand::lua::state(None).unwrap();
    for (name, source) in
        [("test world", WORLD), ("Stagehand.lua", SHARED), ("StagehandServer.lua", SERVER), ("case", case)]
    {
        let chunk = lua.load(source, name).unwrap_or_else(|err| panic!("{name}: {err}"));
        lua.call(chunk, &[]).unwrap_or_else(|err| panic!("{name}: {}", stagehand::lua::error_text(&err)));
    }
}

#[test]
fn a_local_clear_refuses_no_players_before_accessing_the_world() {
    run("clearScope.noPlayer()");
}

#[test]
fn a_default_radius_clear_does_not_use_a_dead_player_or_expand_to_all() {
    run("clearScope.deadOnly()");
}

#[test]
fn the_first_living_players_horizontal_radius_preserves_the_exact_boundary_across_floors() {
    run("clearScope.radius()");
}

#[test]
fn the_default_with_a_player_remains_two_hundred_tiles() {
    run("clearScope.defaultRadius()");
}

#[test]
fn single_player_keeps_fractional_and_zero_radii() {
    run("clearScope.fractionalAndZero()");
}

#[test]
fn explicit_all_removes_only_the_resident_list_and_needs_no_player() {
    run("clearScope.explicitAll()");
}

#[test]
fn malformed_negative_and_nonfinite_radii_do_not_touch_the_world() {
    run("clearScope.malformed()");
}

#[test]
fn a_dead_single_player_character_is_not_a_living_anchor() {
    run("clearScope.deadSolo()");
}
