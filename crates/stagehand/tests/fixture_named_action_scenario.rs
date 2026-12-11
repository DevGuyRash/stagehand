//! The documented two-client scenario uses the real parser and stock fixture's current Lua command syntax.

use std::path::Path;

#[test]
fn named_action_example_requires_two_distinct_clients_and_valid_lua() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/scenarios/named-action-mp.toml");
    let scenario = stagehand::scenario::Scenario::read(&path).unwrap();
    scenario.check_clients(2).unwrap();
    assert!(scenario.check_clients(1).is_err());

    let roster = scenario.session.unwrap();
    roster.validate(2).unwrap();
    assert_eq!(roster.clients[0].username(0), "Lab_[50%]_Friend");
    assert_eq!(roster.clients[1].username(1), "Lab [50%]  Friend");
    assert!(roster.clients.iter().all(|client| client.role == "user"));

    let mut lua = stagehand::lua::state(None).unwrap();
    let mut setups = 0;
    for step in scenario.steps {
        let send = step.send.expect("the example uses only fixture commands");
        let (_, line) = send.split_once(' ').unwrap();
        if let Some(script) = line.strip_prefix("lua\n").or_else(|| line.strip_prefix("lua\r\n")) {
            lua.load(script, &send[..send.find('\n').unwrap()]).unwrap();
            setups += 1;
        }
    }
    assert_eq!(setups, 2);
}
