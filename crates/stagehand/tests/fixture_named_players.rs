//! Exact named fixture selection in Kahlua, with two mock survivors and an observable authority boundary.

const SHARED: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const CLIENT: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/client/StagehandClient.lua");
const SERVER: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/server/StagehandServer.lua");
const MOCK: &str = include_str!("support/fixture_named_players.lua");

fn run(side: &str, case: &str) {
    let mut lua = stagehand::lua::state(None).unwrap();
    let mode = format!("namedPlayers.side = {side:?}");
    for (label, source) in [
        ("survivors", MOCK),
        ("side", mode.as_str()),
        ("shared", SHARED),
        ("client", if side == "server" { "" } else { CLIENT }),
        ("server", SERVER),
        ("case", case),
    ] {
        let chunk = lua.load(source, label).unwrap_or_else(|err| panic!("{label}: {err}"));
        lua.call(chunk, &[]).unwrap_or_else(|err| panic!("{label}: {}", stagehand::lua::error_text(&err)));
    }
}

#[test]
fn named_server_commands_select_only_the_exact_account_and_observe_typed_state() {
    run("server", "namedPlayers.exact()");
}

#[test]
fn explicit_offline_dead_and_ambiguous_accounts_are_not_substituted() {
    run("server", "namedPlayers.absent()");
    run("server", "namedPlayers.dead()");
    run("server", "namedPlayers.ambiguous()");
}

#[test]
fn the_named_selector_rejects_malformed_syntax_without_mutation() {
    run("server", "namedPlayers.badSelector()");
}

#[test]
fn unqualified_commands_keep_the_first_living_player_and_ack_contract() {
    run("server", "namedPlayers.default()");
}

#[test]
fn client_observe_reads_its_own_survivor_only() {
    run("client", "namedPlayers.clientOnly()");
}

#[test]
fn the_single_player_authority_can_observe_and_target_its_local_survivor() {
    run("solo", "namedPlayers.solo()");
}
