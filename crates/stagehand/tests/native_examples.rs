//! Keep the examples usable on checkouts without the game. Actual gameplay needs the native runs.
use stagehand::scenario::Scenario;
use std::path::Path;

#[test]
fn documented_native_examples_parse_for_their_roles_and_compile_in_kahlua() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let mut lua = stagehand::lua::state(None).unwrap();
    let journal = docs.join("examples/MealJournal");
    assert_eq!(stagehand::game::mod_id(&journal).unwrap(), "MealJournal");
    let code = std::fs::read_to_string(journal.join("common/media/lua/client/MealJournal.lua")).unwrap();
    lua.load(&code, "MealJournal.lua").unwrap();
    for (name, clients) in [
        ("normal-solo", 1),
        ("meal-reset", 1),
        ("meal", 1),
        ("rates", 1),
        ("calendar", 1),
        ("hour-1", 1),
        ("hour-200", 1),
        ("hour-1000", 1),
        ("sleep", 1),
        ("contact", 1),
        ("director", 0),
    ] {
        let scenario = Scenario::read(&docs.join(format!("scenarios/{name}.toml"))).unwrap();
        scenario.check_clients(clients).unwrap();
        assert!(!scenario.steps.is_empty(), "{name}");
        for send in scenario.steps.iter().filter_map(|step| step.send.as_deref()) {
            let (target, command) = send.split_once(' ').unwrap();
            assert_eq!(target, if clients == 0 { "server" } else { "client0" });
            if let Some(code) = command.strip_prefix("lua").filter(|s| s.starts_with(char::is_whitespace)) {
                lua.load(code, name).unwrap();
            }
        }
    }
}
