//! Game-master tile observation: the real server fixture and dispatcher against small, controlled native boundaries.
const SHARED: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const SERVER: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/server/StagehandServer.lua");
const WORLD: &str = include_str!("support/fixture_observe_square.lua");

fn run(role: &str, case: &str) {
    let mut lua = stagehand::lua::state(None).unwrap();
    for (name, src) in [
        ("test world", WORLD),
        ("role", role),
        ("Stagehand.lua", SHARED),
        ("StagehandServer.lua", SERVER),
        ("case", case),
    ] {
        let f = lua.load(src, name).unwrap_or_else(|e| panic!("{name}: {e}"));
        lua.call(f, &[]).unwrap_or_else(|e| panic!("{name}: {}", stagehand::lua::error_text(&e)));
    }
}

#[test]
fn reads_a_resident_square_without_a_survivor_and_observes_changes() {
    run("", "sceneObserver.loaded()");
}

#[test]
fn an_unavailable_square_or_cell_is_not_an_empty_one() {
    run("", "sceneObserver.missing()");
}

#[test]
fn a_different_returned_square_is_not_accepted() {
    run("", "sceneObserver.wrongSquare()");
}

#[test]
fn invalid_or_out_of_java_integer_range_coordinates_never_reach_the_engine() {
    run("", "sceneObserver.invalid()");
}

#[test]
fn a_multiplayer_client_cannot_register_the_server_observer() {
    run("sceneObserver.mode('mp-client')", "sceneObserver.mpClient()");
}

#[test]
fn a_single_player_session_observes_as_the_authority_without_a_player_lookup() {
    run("sceneObserver.mode('single-player')", "sceneObserver.singlePlayer()");
}
