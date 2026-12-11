//! Exercise the production Lua helper through Kahlua without pretending to run an engine.

const SHARED: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");

#[test]
fn command_observations_stamp_the_sequence_and_actual_game_readback() {
    let mut lua = stagehand::lua::state(None).unwrap();
    for (name, source) in [
        (
            "game boundary",
            r#"
            outputs, ticks = {}, {}
            Events = { OnTick = { Add = function(cb) table.insert(ticks, cb) end } }
            function print(line) table.insert(outputs, line) end
            function isServer() return true end
            function getGameTime()
                return { getWorldAgeHours = function() return 12.25 end }
            end
            function getTimestampMs() return 0 end
            function getFileReader() return nil end
        "#,
        ),
        ("stagehand fixture", SHARED),
        (
            "observation",
            r#"
            ticks[1]()
            local player = { getUsername = function() return "Lab Friend" .. string.char(194, 160) end }
            Stagehand.register("probe", function()
                Stagehand.observation("state", player, { count = 2 })
                Stagehand.observation("types", nil, { literal = "true", numeric = "42", sentence = "a b%20\t" .. player:getUsername() })
                return "done"
            end)
            Stagehand.execute("51 probe")
            assert(outputs[#outputs-2] == "[STAGEHAND] OBS 51 1 12.25 state count=2\t" .. player:getUsername())
            assert(outputs[#outputs-1] ==
                "[STAGEHAND] OBS 51 1 12.25 types literal=s:true numeric=s:42 sentence=s:a%20b%2520%09Lab%20Friend" ..
                string.char(194, 160), "strings must not collapse into truthy/numeric/unquoted tokens")
            assert(outputs[#outputs] == "[STAGEHAND] ACK 51 ok probe done")
            assert(not pcall(Stagehand.observation, "state"), "outside a command the sequence must be explicit")
            Stagehand.observation("later", nil, { marker = true }, 51)
            assert(outputs[#outputs] == "[STAGEHAND] OBS 51 1 12.25 later marker=true")
        "#,
        ),
    ] {
        let chunk = lua.load(source, name).unwrap_or_else(|err| panic!("{name}: {err}"));
        lua.call(chunk, &[]).unwrap_or_else(|err| panic!("{name}: {}", stagehand::lua::error_text(&err)));
    }
}
