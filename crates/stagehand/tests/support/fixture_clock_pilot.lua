-- Synthetic engine-side split-clock model: real fixture owns the request, probes, guard and restore.
local hooks, answers, events, faults, writes = {}, {}, {}, {}, {}
local wall, age, frames, day = 0, 23.98, 0, 60
local permit, fixedRate, multiplier, actualSpeed = true, 1, 1, 1
local physiology, multiplied = 1 / 60, 1 / 60
local mode, networked, pausedHookAvailable = "ok", false, ARGS[1] ~= "without-paused-hook"
local actor, queue = {}, {}

function actor:isAsleep() return self.asleep == true end
function actor:isDead() return false end
function actor:isMoving() return false end
ISTimedActionQueue = { getTimedActionQueue = function(p)
    assert(p == actor)
    return { queue = queue }
end }

Events = setmetatable({}, { __index = function(_, event)
    if event == "OnTickEvenPaused" and not pausedHookAvailable then return nil end
    return { Add = function(fn)
        hooks[event] = hooks[event] or {}
        table.insert(hooks[event], fn)
    end }
end })
function isClient() return networked end
function isServer() return false end
function getSpecificPlayer() return actor end
function getTimestampMs() error("the pilot used the game timestamp instead of the fixed monotonic wall clock") end
function getFileReader(name)
    if name ~= "stagehand-clock-pilot.txt" or not permit then return nil end
    local calls = 0
    return {
        readLine = function() calls = calls + 1; if calls == 1 then return "enabled" end end,
        close = function() end,
    }
end

StagehandClock = {
    fixed = function() return true end, frames = function() return frames end,
    wallSeconds = function() return wall / 1000 end, gameSeconds = function() return frames / 60 end,
    rate = function() return fixedRate end, step = function() return 1 / 60 end,
    setRate = function() error("the pilot tried to accelerate the simulation tick") end,
}

local t = {
    getWorldAgeHours = function() return age end, getTimeOfDay = function() return age % 24 end,
    getMultiplier = function() return multiplier end, getTrueMultiplier = function() return actualSpeed end,
    getMinutesPerDay = function() return day end,
    getPhysicsSecondsSinceLastUpdate = function() return physiology end,
    getMultipliedSecondsSinceLastUpdate = function() return multiplied end,
    setMinutesPerDay = function(_, value)
        assert(value > 0)
        writes[#writes + 1] = value
        if mode == "restore-broken" and value == 60 and day ~= 60 then error("setter cannot restore") end
        day = mode == "clamped" and value < 60 and value * 1.05 or value
    end,
}
function getGameTime() return t end
function getAverageFPS() return 60 end

function print(line)
    local seq, status, verb, result = line:match("^%[STAGEHAND%] ACK (%d+) (%S+) (%S+) (.*)$")
    if seq then answers[#answers + 1] = { seq = tonumber(seq), status = status, verb = verb, result = result } end
    local event = line:match("^%[STAGEHAND%] EV clock%-pilot (.*)$")
    if event then events[#events + 1] = event end
    if line:find("[STAGEHAND] CLOCK-PILOT-RESTORE-FAILED", 1, true) then faults[#faults + 1] = line end
end

local function event(name)
    for _, cb in ipairs(hooks[name] or {}) do cb() end
end

local function update(ms)
    wall, frames = wall + ms, frames + 1
    age = age + 30 * multiplier / day / 3600
    event("OnTick")
    event("OnTickEvenPaused")
end

local function start(target)
    Stagehand.execute("10 clock-pilot " .. tostring(target or 1000) .. " 1000")
    assert(#answers == 0 and #writes == 0, "pilot did not wait for its untouched baseline")
end

local function ticks(n, ms)
    for _ = 1, n do update(ms or 50) end
end

local function reply(i, expected, contains)
    local a = assert(answers[i], "missing ACK " .. i)
    assert(a.verb == "clock-pilot" and a.status == expected and a.result:find(contains, 1, true), a.result)
    return a.result
end

local function num(text, key)
    return tonumber((" " .. text .. " "):match(" " .. key .. "=([^ ]+) "))
end

clockPilotTests = {}

function clockPilotTests.optInAndIdle()
    permit = false
    Stagehand.execute("10 clock-pilot 1000")
    reply(1, "fail", "start the lab with --clock-pilot")
    permit, actor.asleep = true, true
    Stagehand.execute("11 clock-pilot 1000")
    reply(2, "fail", "awake, idle survivor")
    actor.asleep, queue[1] = false, {}
    Stagehand.execute("12 clock-pilot 1000")
    reply(3, "fail", "no queued actions")
    queue[1], networked = nil, true
    Stagehand.execute("13 clock-pilot 1000")
    reply(4, "fail", "single-player --tick 1")
    networked, actualSpeed = false, 10
    Stagehand.execute("14 clock-pilot 1000")
    reply(5, "fail", "stock multiplier 1")
    assert(#events == 0 and #writes == 0 and day == 60 and #hooks.OnTickEvenPaused == 1)
end

function clockPilotTests.success()
    start()
    ticks(19)
    assert(#writes == 0 and day == 60)
    update(50)
    assert(#writes == 2 and writes[1] == 60 and math.abs(day - 0.6) < 0.00001 and #answers == 0)
    ticks(20)
    local text = reply(1, "ok", "target_met=true")
    assert(num(text, "baseline_world_s_per_wall_s") == 10 and num(text, "world_s_per_wall_s") == 1000)
    assert(num(text, "world_step_max_s") == 50 and num(text, "fixed_frames") == 20)
    assert(#writes == 3 and day == 60 and #faults == 0 and #events == 1 and events[1] == "seq=10 " .. text)
end

function clockPilotTests.tooSlow()
    start()
    ticks(10, 100)
    ticks(10, 100)
    local text = reply(1, "fail", "target not achieved")
    assert(num(text, "world_s_per_wall_s") == 550 and num(text, "world_step_max_s") == 55)
    assert(day == 60 and #events == 1 and events[1]:find("target_met=false", 1, true))
end

function clockPilotTests.paused()
    start(100)
    ticks(20)
    assert(day < 60)
    wall = wall + 1501
    event("OnTickEvenPaused")
    reply(1, "fail", "ended without a complete window")
    assert(day == 60 and #events == 0 and #writes == 3)
    event("OnTickEvenPaused")
    assert(#answers == 1 and #writes == 3)
end

function clockPilotTests.lacksPauseHook()
    Stagehand.execute("10 clock-pilot 1000")
    reply(1, "fail", "lacks the paused tick hook")
    assert(day == 60 and #writes == 0)
end

function clockPilotTests.otherRate()
    start(100)
    ticks(20)
    assert(day < 60)
    fixedRate = 3
    event("OnTickEvenPaused")
    reply(1, "fail", "ended without a complete window")
    assert(day == 60 and #events == 0)
end

function clockPilotTests.missingSetter()
    t.setMinutesPerDay = nil
    start()
    ticks(20)
    reply(1, "fail", "Lua day-length setter preflight failed")
    assert(day == 60 and #faults == 0 and #events == 0)
end

function clockPilotTests.clampedSetter()
    mode = "clamped"
    start()
    ticks(20)
    reply(1, "fail", "day-length setter did not take")
    assert(day == 60 and #writes == 3 and #faults == 0 and #events == 0)
end

function clockPilotTests.overshot()
    start()
    ticks(20)
    multiplier = 5 -- the observer catches the *already executed* oversized step
    update(50)
    reply(1, "fail", "oversized world update")
    assert(day == 60 and #events == 0)
end

function clockPilotTests.physicsChanged()
    start()
    ticks(20)
    physiology = 0.08
    update(50)
    reply(1, "fail", "changed physics or multiplied step")
    assert(day == 60 and #events == 0)
end

function clockPilotTests.restoreFailed()
    mode = "restore-broken"
    start()
    ticks(40)
    reply(1, "fail", "day-length restore failed")
    assert(#faults == 1 and #events == 0, "the session owner needs a fatal restore marker, not a success receipt")
end
