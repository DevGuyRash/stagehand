//! Playerless region reply: test the real fixture and command dispatcher at controlled native boundaries.
const SHARED: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const SERVER: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/server/StagehandServer.lua");
const WORLD: &str = include_str!("support/fixture_observe_region.lua");

fn run(role: &str, case: &str) -> Vec<String> {
    let mut lua = stagehand::lua::state(None).unwrap();
    let mut out = Vec::new();
    for (name, src) in [
        ("test world", WORLD),
        ("role", role),
        ("Stagehand.lua", SHARED),
        ("StagehandServer.lua", SERVER),
        ("case", case),
    ] {
        let f = lua.load(src, name).unwrap_or_else(|e| panic!("{name}: {e}"));
        out = lua.call(f, &[]).unwrap_or_else(|e| panic!("{name}: {}", stagehand::lua::error_text(&e)));
    }
    out.into_iter()
        .map(|value| {
            let kahlua::Value::Str(wire) = value else { panic!("expected a wire text string") };
            lua.heap().string(wire).to_utf8_lossy()
        })
        .collect()
}

#[test]
fn one_playerless_request_keeps_empty_and_unknown_tiles_distinct_in_row_major_order() {
    run("", "region.mixed()");
}

#[test]
fn all_unknown_is_not_an_empty_grid_and_a_nil_cell_returns_no_grid() {
    run("", "region.unknown()");
}

#[test]
fn max_coordinates_and_counts_stay_exact_and_reply_is_bounded() {
    run("", "region.maximum()");
}

#[test]
fn invalid_extents_or_coordinates_never_access_the_world() {
    run("", "region.invalid()");
}

#[test]
fn inconsistent_or_unreadable_native_square_never_returns_partial_counts() {
    run("", "region.malformed()");
}

#[test]
fn an_old_or_repeated_sequence_cannot_repeat_a_read() {
    run("", "region.replay()");
}

#[test]
fn a_single_player_authority_needs_no_player_and_mp_client_cannot_observe() {
    run("region.mode('solo')", "region.solo()");
    run("region.mode('mp-client')", "region.mpClient()");
    run("", "region.changedAuthority()");
}

#[test]
fn unproved_authority_refuses_without_any_world_read_or_native_error_text() {
    run("", "region.unprovedAuthority()");
}

#[test]
fn opt_in_region_observations_keep_coverage_geometry_and_grid_separate() {
    use stagehand::session::events::{Said, parse};

    let values = run("", "return region.structured()");
    assert_eq!(values.len(), 4);
    let cases = [
        ("partial", "0:0,?,4:1,?", 2, 2, None),
        ("complete", "0:0,0:0,0:0,0:0", 4, 0, Some(true)),
        ("complete", "0:0,0:0,0:0,0:1", 4, 0, Some(false)),
        ("no-resident-tiles", "?,?,?,?", 0, 4, None),
    ];
    let mut previous_complete_scope = None;
    for (i, (line, (coverage, grid, observed, unknown, all_zero))) in values.iter().zip(cases).enumerate() {
        assert!(line.is_ascii());
        let line = line.as_str();
        let Some(Said::Observation { kind, fields }) = parse(line) else { panic!("untyped region response: {line}") };
        assert_eq!(kind, "region-readback");
        assert_eq!(fields["command_observation"], true);
        assert_eq!(fields["seq"], i + 2);
        assert_eq!(fields["world_age_hours"], 12.25);
        assert_eq!(fields["update"], 0);
        assert!(fields.get("actor").is_none());
        assert_eq!(fields["authority"], "server");
        assert_eq!(
            (fields["x"].as_i64(), fields["y"].as_i64(), fields["z"].as_i64()),
            (Some(101), Some(203), Some(-1))
        );
        assert_eq!((fields["w"].as_u64(), fields["h"].as_u64(), fields["total"].as_u64()), (Some(2), Some(2), Some(4)));
        assert_eq!(fields["coverage"], coverage);
        assert_eq!(fields["grid"], grid);
        assert_eq!(fields["observed"], observed);
        assert_eq!(fields["unknown"], unknown);
        assert_eq!(fields.get("all_sampled_lists_zero").and_then(|v| v.as_bool()), all_zero);
        if all_zero.is_none() {
            assert!(!fields.contains_key("all_sampled_lists_zero"), "partial or unknown does not make a zero claim");
        }
        let scope = fields["scope_coverage"].as_str().unwrap();
        assert_eq!(scope, format!("server 101,203,-1 2x2 {coverage} {observed}/4 observed {unknown} unknown"));
        if coverage == "complete" {
            if let Some(prior) = &previous_complete_scope {
                assert_eq!(scope, prior, "equal coverage and identity cannot assert the values in the grid");
            }
            previous_complete_scope = Some(scope.to_owned());
        }
    }
}

#[test]
fn structured_region_without_a_finite_world_header_fails_without_evidence() {
    run("", "region.structuredNoHeader()");
}
