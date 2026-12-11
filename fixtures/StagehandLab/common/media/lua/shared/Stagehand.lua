-- stagehand's lab fixture: the command channel and the verb registry, on the server and on every client.
-- Development only: loaded into the lab's disposable sessions, never shipped with any mod.
--
-- The lab writes one command at a time to Lua/stagehand-cmd.txt in this side's cache ("<seq> <verb> <rest>", where
-- the rest may run over several lines, such as a chunk for `lua`); the fixture runs each one once, in order of its
-- sequence number, and answers on the console:
--   [STAGEHAND] ACK <seq> ok|fail <verb> <result>
--   [STAGEHAND] EV <kind> key=value ...        (an event for the lab's log)
-- A mod adds verbs of its own from a fixture of its own: Stagehand.register("verb", function(args, rest) ... end).

Stagehand = Stagehand or { verbs = {}, lastSeq = 0, nextPoll = 0, pending = {} }
local S = Stagehand
S.side = isServer() and "server" or "client"
-- What a verb returns to answer later (when what it started is done): see S.answer.
S.LATER = S.LATER or {}

local function clean(v)
    return (tostring(v):gsub("[\r\n]+", " "))
end

-- Milliseconds of the wall, for the fixture's own deadlines and polling: on a fixed tick getTimestampMs is game time,
-- so the tick's wall clock instead (a deadline set and read through this keeps to one clock).
function S.wallMs()
    local c = StagehandClock
    if c and c.fixed() then return c.wallSeconds() * 1000 end
    return getTimestampMs()
end

function S.say(...)
    local parts = {}
    for i = 1, select("#", ...) do parts[#parts + 1] = clean(select(i, ...)) end
    print("[STAGEHAND] " .. table.concat(parts, " "))
end

-- A typed string keeps its Unicode, while escaping the ASCII wire separators and literal percent.
local function observedValue(value)
    if type(value) == "string" then
        return "s:" .. (value:gsub("%%", "%%25"):gsub(" ", "%%20"):gsub("\t", "%%09"):gsub("\r", "%%0D")
            :gsub("\n", "%%0A"):gsub(string.char(11), "%%0B"):gsub(string.char(12), "%%0C"))
    end
    if type(value) == "boolean" then return tostring(value) end
    if type(value) == "number" and value == value and value ~= math.huge and value ~= -math.huge then
        if math.abs(value) <= 9007199254740991 and value == math.floor(value) then
            return string.format("%.0f", value)
        end
        return string.format("%.17g", value)
    end
    error("observations accept strings, booleans and finite numbers")
end

-- A kind's fields (each value written without spaces), in stable order.
local function fieldText(fields, typed)
    local parts, keys = {}, {}
    for k in pairs(fields or {}) do keys[#keys + 1] = k end
    table.sort(keys)
    for _, k in ipairs(keys) do
        if typed and (type(k) ~= "string" or not k:match("^[%w_.-]+$")) then
            error("an observation field needs a simple name")
        end
        parts[#parts + 1] = k .. "=" .. (typed and observedValue(fields[k]) or (clean(fields[k]):gsub("%s", "_")))
    end
    return table.concat(parts, " ")
end

function S.event(kind, fields)
    local text = fieldText(fields)
    S.say(text == "" and ("EV " .. kind) or ("EV " .. kind .. " " .. text))
end

-- A correlated observation measures this side's own real game clock, not a replacement simulation clock.
local update = 0

function S.observation(kind, p, fields, seq)
    local id = seq or S.current
    if type(id) ~= "number" or id < 1 or id > 9007199254740991 or id ~= math.floor(id) then
        error("a command observation needs an exact sequence number")
    end
    if type(kind) ~= "string" or not kind:match("^%S+$") then error("a command observation needs one event kind") end
    local text = fieldText(fields, true)
    if p then text = text .. "\t" .. p:getUsername() end
    local hours = getGameTime():getWorldAgeHours()
    if type(hours) ~= "number" or hours ~= hours or math.abs(hours) == math.huge then
        error("a command observation needs a finite world age")
    end
    S.say("OBS", string.format("%.0f", id), update, hours, kind, text)
end

-- The number a verb was given at args[i], or `default` where it was given none (none and no default: refused). A word
-- that is not a number (whole, with `whole`) is refused with the verb's usage, rather than read as nil.
function S.number(args, i, default, usage, whole)
    local word = args[i]
    if word == nil then
        if default == nil then error(usage) end
        return default
    end
    local n = tonumber(word)
    if not n or (whole and n ~= math.floor(n)) then
        error(usage .. " (" .. word .. " is not a " .. (whole and "whole number" or "number") .. ")")
    end
    return n
end

local function words(rest)
    local args = {}
    for word in rest:gmatch("%S+") do args[#args + 1] = word end
    return args
end

-- An explicit --to takes the rest of the command literally, including interior whitespace.
function S.playerArgs(args, rest)
    local padded = " " .. rest
    local spec, name = padded:match("^(.-)%s+%-%-to%s(.*)$")
    if not spec then
        if padded:match("%s%-%-to$") then error("missing account after --to") end
        return args
    end
    if name == "" or name:match("^%s") or name:match("%s$") or name:find("[\r\n]") then
        error("missing or invalid account after --to")
    end
    return words(spec), name
end

function S.livePlayer(name)
    local p = S.player and S.player(nil, name)
    if not p or p:isDead() or (name and p:getUsername() ~= name) then error("no matching live player") end
    return p
end

function S.itemState(p, fullType)
    return { item = fullType, count = p:getInventory():getItemCountRecurse(fullType),
        hunger = p:getStats():get(CharacterStat.HUNGER) }
end

function S.register(verb, fn, help)
    S.verbs[verb] = { fn = fn, help = help or "" }
end

-- Answer a command a verb answered with S.LATER (S.current, read while the verb runs, says which).
function S.answer(seq, ok, verb, result)
    S.pending[seq] = nil
    S.say("ACK", seq, ok and "ok" or "fail", verb, result)
end

function S.execute(line)
    local seq, verb, rest = line:match("^(%d+)%s+(%S+)%s*(.*)$")
    seq = tonumber(seq)
    if not seq or seq <= S.lastSeq then return end
    S.lastSeq = seq
    local args = words(rest)
    local entry = S.verbs[verb]
    local ok, result
    S.current = seq
    if entry then ok, result = pcall(entry.fn, args, rest) else ok, result = false, "unknown verb" end
    S.current = nil
    if ok and result == S.LATER then
        S.pending[seq] = verb
        return
    end
    S.answer(seq, ok, verb, result)
end

local function readLines(name)
    local reader = getFileReader(name, false)
    if not reader then return nil end
    local lines = {}
    while true do
        local line = reader:readLine()
        if not line then break end
        lines[#lines + 1] = line
    end
    reader:close()
    return lines
end
S.readLines = readLines

-- The frame rate, where this side has one.
function S.fps()
    local ok, v = pcall(getAverageFPS)
    return ok and v or "?"
end

-- Polled every frame, so commands still run while a client's survivor is dead, and also while the world is paused
-- (an empty server can pause, and a roster's accounts are made before any client joins). The throttle keeps a frame
-- that fires both events from polling twice.
local function poll()
    local now = S.wallMs()
    if now < S.nextPoll then return end
    S.nextPoll = now + 100
    -- The file holds one command, which may run over several lines.
    local lines = readLines("stagehand-cmd.txt")
    if lines and #lines > 0 then S.execute(table.concat(lines, "\n")) end
end
Events.OnTick.Add(function()
    update = update + 1
    poll()
end)
if Events.OnTickEvenPaused then Events.OnTickEvenPaused.Add(poll) end

-- Verbs on both sides --------------------------------------------------------------------------

S.register("ping", function() return "pong " .. S.side end, "answers pong")

S.register("observe", function(args, rest)
    local a, name = S.playerArgs(args, rest)
    if not a[1] or a[2] then error("observe <fullType> [--to account]") end
    local p = S.livePlayer(name)
    local fields = S.itemState(p, a[1])
    S.observation("player-state", p, fields)
    return fieldText(fields)
end, "observe a live survivor's inventory count and hunger")

S.register("verbs", function()
    local names = {}
    for name in pairs(S.verbs) do names[#names + 1] = name end
    table.sort(names)
    return table.concat(names, ",")
end, "every verb this side knows")

-- lua <chunk>: run a chunk of Lua here and answer what it returned.
S.register("lua", function(_, rest)
    local chunk, err = loadstring(rest)
    if not chunk then error("compile error: " .. tostring(err)) end
    return tostring(chunk())
end, "run a chunk of Lua")

-- run <file>: run a Lua file the lab wrote into this side's Lua folder.
S.register("run", function(args)
    local lines = readLines(args[1])
    if not lines then error("no file " .. tostring(args[1])) end
    local chunk, err = loadstring(table.concat(lines, "\n"))
    if not chunk then error("compile error: " .. tostring(err)) end
    return tostring(chunk())
end, "run a Lua file from this side's Lua folder")

-- dice [seed]: the seed of the game's chance (the lab's agent puts StagehandDice in the game's Lua); with a seed, the
-- game's chance starts again from it, so what follows plays out the same each time from the same moment.
S.register("dice", function(a)
    local d = StagehandDice
    if not d then error("no dice here: the lab's agent is not in this game") end
    if a[1] then d.reseed(S.number(a, 1, nil, "dice [seed]", true)) end
    return "dice=" .. tostring(d.on()) .. " seed=" .. d.seed()
end, "the seed of the game's chance; with a seed, start it again from there")

-- clock: the game's clock and how fast it runs.
-- The lab's fixed tick (the lab's agent puts StagehandClock in the game's Lua): nil on the wall clock.
local function fixedClock()
    local c = StagehandClock
    if c and c.fixed() then return c end
end
S.fixedClock = fixedClock

local function rateName(r) return r == 0 and "max" or string.format("%g", r) end

S.register("clock", function()
    local t = getGameTime()
    local text = string.format("hour=%.3f multiplier=%.3f true=%.3f fps=%s", t:getTimeOfDay(), t:getMultiplier(),
        t:getTrueMultiplier(), tostring(S.fps()))
    local c = fixedClock()
    if c then text = text .. string.format(" tick=%s frames=%d game_s=%.2f", rateName(c.rate()), c.frames(), c.gameSeconds()) end
    return text
end, "the game's clock and speed")

-- tick [max|N]: the fixed tick (each frame one step of game time): ask for N game seconds per wall second (0.05 to
-- 10000), or as fast as the machine allows, and say what it achieved since the last tick asked (or its first frame).
local lastTick
S.register("tick", function(a)
    local c = fixedClock()
    if not c then error("this game is on the wall clock: start the session with a fixed tick") end
    local rate
    if a[1] then
        if a[2] then error("tick [max|N]: one rate at most") end
        rate = a[1] == "max" and 0 or tonumber(a[1])
        -- (NaN fails every comparison, so it is named.)
        if not rate or rate ~= rate or (a[1] ~= "max" and not (rate >= 0.05 and rate <= 10000)) then
            error("tick [max|N]: N game seconds per wall second, from 0.05 to 10000")
        end
    end
    local frames, game, wall = c.frames(), c.gameSeconds(), c.wallSeconds()
    local since = lastTick or { frames = 0, game = 0, wall = 0 }
    lastTick = { frames = frames, game = game, wall = wall }
    if rate then c.setRate(rate) end
    local spent = wall - since.wall
    -- The rate asked for (taken up at the next frame), and what the frames since the last tick achieved.
    return string.format("rate=%s step=%.6f frames=%d game_s=%.2f wall_s=%.2f achieved=%.2f", rateName(c.rate()), c.step(),
        frames - since.frames, game - since.game, spent, spent > 0 and (game - since.game) / spent or 0)
end, "the fixed tick: ask for a rate (max or N) and see what it achieved")

-- Opt-in measurement. A multiplier setting is not elapsed world time, and the world's step is not the physics step.
local clockSample
local function clockValue(value, label, nonnegative)
    if type(value) ~= "number" or value ~= value or math.abs(value) == math.huge or (nonnegative and value < 0) then
        error("invalid " .. label .. " in the game's clock")
    end
    return value
end

local function newClockSample(seq, ms, t, c)
    local now = clockValue(S.wallMs(), "wall time", false)
    local hours = clockValue(t:getWorldAgeHours(), "world age", false)
    return { seq = seq, time = t, fixed = c ~= nil, initialFrames = c and c.frames(),
        begin = now, last = now, duration = ms, initialAge = hours, age = hours,
        worldMax = 0, physicsMax = 0, multipliedMax = 0, updates = 0 }
end

S.register("clock-sample", function(args)
    if clockSample then error("a clock sample is already running") end
    local ms = S.number(args, 1, 1000, "clock-sample [milliseconds]", true)
    if args[2] or ms < 250 or ms > 10000 then error("clock-sample needs 250 to 10000 wall milliseconds") end
    clockSample = newClockSample(S.current, ms, getGameTime(), fixedClock())
    return S.LATER
end, "measure actual world time and the largest world and physics steps over a short wall window")

-- Build 42.22.2 returns a widened binary32 world age. Reserve half a representable gap
-- per endpoint, using the larger bin for both (and rounding up at small ages). This guards
-- the getter's output resolution only, not rounding inside the engine or unobserved steps.
local function pilotAgeDeltaPadding(first, last)
    local hours, bin = math.max(math.abs(first), math.abs(last)), 1
    while hours >= 2 * bin do bin = 2 * bin end
    return bin * (3600 / 8388608) + 0.000000001 -- one binary32 gap in seconds, plus Lua arithmetic padding
end

-- The opt-in pilot is only an awake, idle, stock-world test of a day-length setter on a pinned game.
-- A Lua callback can refuse/restore after observing an oversized update, not act as the native pre-update cap.
local pilotPausedHook = Events.OnTickEvenPaused
local checkPausedPilot, pilotPauseRegistered
local PILOT_ABSOLUTE_REQUEST_MAX = 1000
local PILOT_RELATIVE_REQUEST_MAX = 1000

local function pilotPauseState()
    if type(isGamePaused) ~= "function" then return nil end
    local paused = isGamePaused()
    if type(paused) == "boolean" then return paused end
end

local function checkPilotContext(t, c)
    if not c or c.rate() ~= 1 or isClient() or isServer() then
        error("clock-pilot needs the lab's single-player --tick 1")
    end
    local paused = pilotPauseState()
    if paused == nil then error("clock-pilot cannot verify pause state") end
    if paused then error("clock-pilot needs an unpaused world") end
    local p = getSpecificPlayer(0)
    if not p or p:isDead() or p:isAsleep() or p:isMoving() or #ISTimedActionQueue.getTimedActionQueue(p).queue > 0 then
        error("clock-pilot needs an awake, idle survivor with no queued actions")
    end
    if math.abs(clockValue(t:getTrueMultiplier(), "stock multiplier", true) - 1) > 0.0001 then
        error("clock-pilot needs the stock multiplier 1; turn off other speed changes")
    end
end

S.register("clock-pilot", function(args)
    if clockSample then error("a clock sample is already running") end
    local permit = S.readLines("stagehand-clock-pilot.txt")
    if not permit or permit[1] ~= "enabled" then error("start the lab with --clock-pilot") end
    if not pilotPausedHook then error("this game lacks the paused tick hook needed to restore a clock pilot") end
    local usage = "clock-pilot <world seconds/wall second, 1..1000, or Nx over baseline (1 < N <= 1000)> [wall milliseconds, 250..5000]"
    local relative = args[1] and args[1]:match("^([%d.]+)x$")
    local target = relative and tonumber(relative) or S.number(args, 1, nil, usage)
    local duration = S.number(args, 2, 1000, usage, true)
    local valid = relative and target > 1 and target <= PILOT_RELATIVE_REQUEST_MAX
        or not relative and target >= 1 and target <= PILOT_ABSOLUTE_REQUEST_MAX
    if args[3] or not valid or duration < 250 or duration > 5000 then error(usage) end
    local t, c = getGameTime(), fixedClock()
    checkPilotContext(t, c)
    local minutes = clockValue(t:getMinutesPerDay(), "day length", true)
    if minutes <= 0 then error("the original day length is zero") end
    local w = newClockSample(S.current, 1000, t, c)
    if not pilotPauseRegistered then
        pilotPausedHook.Add(checkPausedPilot)
        pilotPauseRegistered = true
    end
    w.pilot = { target = not relative and target or nil, factor = relative and target or nil,
        duration = duration, original = minutes, multiplierMax = 0, clock = c }
    clockSample = w
    return S.LATER
end, "measure and restore a bounded experimental world-clock speed for an idle private solo lab")

local function checkedDayLength(t, minutes)
    t:setMinutesPerDay(minutes)
    local read = clockValue(t:getMinutesPerDay(), "day length readback", true)
    if math.abs(read - minutes) > math.max(0.000001, minutes * 0.000001) then
        error("the game's day-length setter did not take")
    end
    return read
end

-- The existing fixed agent's System.nanoTime and frame-entry counter, not
-- an extra tick source. Receipts bracket readback, not GameTime.update bodies.
local function pilotEdge(t, c)
    if not c or c ~= fixedClock() or c.rate() ~= 1 or getGameTime() ~= t then
        error("clock-pilot clock identity changed during a boundary")
    end
    local wall = clockValue(c.wallSeconds() * 1000, "boundary wall time", true)
    local frame = clockValue(c.frames(), "boundary fixed frame", true)
    if frame < 1 or frame > 9007199254740991 or frame ~= math.floor(frame) then
        error("clock-pilot boundary frame is not exact")
    end
    return { wall = wall, frame = frame }
end

local function pilotBoundary(w, phase, before, after, beforeDay, afterDay, closedFromApplied)
    local p = w.pilot
    if after.wall < before.wall or before.frame ~= after.frame then
        error("clock-pilot boundary is not a single ordered frame")
    end
    S.observation("clock-pilot-boundary-v1", nil, {
        phase = phase, fixed_monotonic_before_ms = before.wall, fixed_monotonic_after_ms = after.wall,
        fixed_frame_entry = before.frame, original_day_minutes = p.original,
        applied_day_minutes = p.applied, before_day_minutes = beforeDay, after_day_minutes = afterDay,
        closed_from_applied = closedFromApplied,
    }, w.seq)
end

local function pilotBand(target)
    return target * 0.90, target * 1.10
end

local function startCompressedWindow(w, c)
    local p = w.pilot
    if w.rate <= 0 or w.physicsMax <= 0 or w.multipliedMax <= 0 or p.multiplierMax <= 0 then
        error("the baseline clock did not advance")
    end
    if p.factor then
        if w.rateMin <= 0 then error("clock-pilot baseline rate is indeterminate at world-age resolution") end
        if p.factor * w.rateMax > PILOT_ABSOLUTE_REQUEST_MAX then
            error("the relative target cannot fit the 1000 world seconds/wall second request ceiling at baseline resolution")
        end
        local low, high = pilotBand(p.factor)
        -- A passing pulse needs an interval with room left after accounting for the baseline endpoints.
        if math.max(1, low) * w.rateMax >= math.min(PILOT_ABSOLUTE_REQUEST_MAX, high * w.rateMin) then
            error("clock-pilot baseline resolution cannot qualify this relative target")
        end
        p.target = p.factor * w.rate -- the nominal absolute planning rate, not the qualification interval
        p.baselineMin, p.baselineMax = w.rateMin, w.rateMax
    end
    if p.target <= w.rate then error("the requested world rate is not faster than the measured baseline") end
    if w.rateMin <= 0 or p.target <= w.rateMax then
        error("clock-pilot baseline rate is indeterminate at world-age resolution")
    end
    -- This Build 42 clock adds 30 * getMultiplier() / minutesPerDay world seconds per update. Use
    -- the observed stable multiplier with a margin below 59, not a larger physics or catch-up step.
    local safeDay = p.multiplierMax * 30 / 55
    local wanted = p.factor and p.original / p.factor or math.max(p.original * w.rate / p.target, safeDay)
    if p.factor and wanted < safeDay then error("the relative target needs updates above the 55-second planning margin") end
    if wanted >= p.original then error("the measured baseline leaves no room for this compression") end
    p.baselineRate, p.baselinePhysics, p.baselineMultiplied = w.rate, w.physicsMax, w.multipliedMax
    p.attempted = true
    -- Test that the Lua setter is actually exposed, without first accelerating.
    local supported, same = pcall(checkedDayLength, w.time, p.original)
    if not supported then error("the Lua day-length setter preflight failed: " .. tostring(same)) end
    if same ~= p.original then error("the same-value day-length preflight changed it") end
    local before = pilotEdge(w.time, p.clock)
    p.applied = checkedDayLength(w.time, wanted)
    if p.applied <= 0 or p.applied >= p.original then error("clock-pilot day length did not shorten") end
    local after = pilotEdge(w.time, p.clock)
    -- Stock preflight and unfinished setter time cannot dilute the achieved rate.
    local compressed = newClockSample(w.seq, p.duration, w.time, c)
    if compressed.begin < after.wall or compressed.initialFrames ~= after.frame then
        error("clock-pilot measurement did not start after application")
    end
    pilotBoundary(w, "applied", before, after, p.original, p.applied, false)
    p.openBoundary = after
    compressed.pilot = p
    clockSample = compressed
end

local function checkPilotUpdate(w, c, now, hours, step, physics, multiplied)
    local p, t = w.pilot, w.time
    if c ~= p.clock or getGameTime() ~= t then error("clock-pilot sampled another clock") end
    checkPilotContext(t, c)
    if now > w.begin + w.duration + 500 then error("the clock-pilot missed its wall deadline") end
    if t:getMinutesPerDay() ~= (p.applied or p.original) then error("another action changed the day length") end
    local m = clockValue(t:getMultiplier(), "game multiplier", true)
    if not p.applied then
        p.multiplierMax = math.max(p.multiplierMax, m)
        return
    end
    if step > 59 or m * 30 / p.applied > 59 then error("clock-pilot observed an oversized world update") end
    if math.abs(physics - p.baselinePhysics) > math.max(0.0002, p.baselinePhysics * 0.10)
        or math.abs(multiplied - p.baselineMultiplied) > math.max(0.0002, p.baselineMultiplied * 0.10) then
        error("clock-pilot observed a changed physics or multiplied step")
    end
    if step + pilotAgeDeltaPadding(w.age, hours) > 59 then
        error("clock-pilot world-age resolution cannot verify the 59-second update limit")
    end
end

local function recordClockSample(w, c, now)
    if w.fixed ~= (c ~= nil) then error("the clock source changed during the sample") end
    if clockValue(now, "wall time", false) < w.last then error("wall time went backward during the sample") end
    local hours = clockValue(w.time:getWorldAgeHours(), "world age", false)
    if hours < w.age then error("world age went backward during the sample") end
    local step = clockValue((hours - w.age) * 3600, "elapsed world step", true)
    local physics = clockValue(w.time:getPhysicsSecondsSinceLastUpdate(), "physics step", true)
    local multiplied = clockValue(w.time:getMultipliedSecondsSinceLastUpdate(), "multiplied step", true)
    if w.pilot then checkPilotUpdate(w, c, now, hours, step, physics, multiplied) end
    w.worldMax, w.physicsMax, w.multipliedMax = math.max(w.worldMax, step), math.max(w.physicsMax, physics),
        math.max(w.multipliedMax, multiplied)
    w.age, w.last, w.updates = hours, now, w.updates + 1
    if now - w.begin < w.duration then return end

    local wall = (now - w.begin) / 1000
    local world = clockValue((hours - w.initialAge) * 3600, "elapsed world time", true)
    local rate = clockValue(world / wall, "observed world rate", true)
    w.rate = rate
    local result = string.format(
        "wall_clock=%s wall_s=%.6f world_s=%.6f world_s_per_wall_s=%.6f world_step_max_s=%.6f"
        .. " physics_step_max_s=%.6f multiplied_step_max_s=%.6f updates=%d",
        c and "fixed-monotonic" or "engine-timestamp", wall, world, rate, w.worldMax, w.physicsMax, w.multipliedMax,
        w.updates)
    if c then result = result .. string.format(" fixed_frames=%d fixed_step_s=%.9f", c.frames() - w.initialFrames, c.step()) end
    if w.pilot then
        local padding = pilotAgeDeltaPadding(w.initialAge, hours)
        w.rateMin = clockValue(math.max(0, world - padding) / wall, "world rate lower resolution bound", true)
        w.rateMax = clockValue((world + padding) / wall, "world rate upper resolution bound", true)
        result = result .. string.format(" world_s_per_wall_s_resolution_min=%.9f world_s_per_wall_s_resolution_max=%.9f", w.rateMin, w.rateMax)
    end
    return result
end

local function finishClockPilot(w, ok, result)
    clockSample = nil
    local p = w.pilot
    if p.attempted then
        -- Cleanup never depends on telemetry or a still-qualified clock.
        local boundary, before = false, nil
        if p.openBoundary then boundary, before = pcall(pilotEdge, w.time, p.clock) end
        -- Even if the closing read fails, try the saved value and check it independently.
        local observed, was = pcall(function()
            return clockValue(w.time:getMinutesPerDay(), "before restoration", true)
        end)
        local exact
        local restored, why = pcall(function()
            exact = observed and was == p.original and was or checkedDayLength(w.time, p.original)
            if exact ~= p.original then error("the previous day length did not restore exactly") end
        end)
        if not restored then
            result = "day-length restore failed: " .. tostring(why) .. "; original result: " .. tostring(result)
            S.say("CLOCK-PILOT-RESTORE-FAILED", result)
            ok = false
        elseif p.openBoundary then
            local fromApplied = observed and was == p.applied
            local closed = boundary and observed and pcall(function()
                local after = pilotEdge(w.time, p.clock)
                if before.wall < w.last or before.wall <= p.openBoundary.wall
                    or before.frame <= p.openBoundary.frame then
                    error("clock-pilot restoration did not follow application")
                end
                pilotBoundary(w, "restored", before, after, was, exact, fromApplied)
            end)
            if ok and (not closed or not fromApplied) then
                ok = false
                result = observed and not fromApplied and "clock-pilot day length changed before restoration"
                    or "clock-pilot restoration receipt unavailable"
            end
        end
    end
    if ok then
        result = result .. string.format(
            " target_world_s_per_wall_s=%.6f baseline_world_s_per_wall_s=%.6f"
            .. " minutes_per_day_before=%.6f minutes_per_day_during=%.6f restored=true",
            p.target, p.baselineRate, p.original, p.applied)
        local observedMin, observedMax = w.rateMin, w.rateMax
        local targetMin, targetMax = pilotBand(p.factor or p.target)
        local capFailure
        if p.factor then
            observedMin, observedMax = w.rateMin / p.baselineMax, w.rateMax / p.baselineMin
            result = result .. string.format(" target_baseline_multiplier=%.6f achieved_baseline_multiplier=%.6f"
                .. " baseline_world_s_per_wall_s_resolution_min=%.9f baseline_world_s_per_wall_s_resolution_max=%.9f"
                .. " achieved_baseline_multiplier_resolution_min=%.9f achieved_baseline_multiplier_resolution_max=%.9f",
                p.factor, w.rate / p.baselineRate, p.baselineMin, p.baselineMax, observedMin, observedMax)
            if w.rateMax > PILOT_ABSOLUTE_REQUEST_MAX then
                capFailure = (w.rateMin > PILOT_ABSOLUTE_REQUEST_MAX and "target exceeded the " or "target indeterminate at the ")
                    .. "1000 world seconds/wall second measured ceiling: "
            end
        end
        -- Neither the rounded point nor overlap alone qualifies; the relative sample must also prove acceleration.
        ok = not capFailure and observedMin >= targetMin and observedMax <= targetMax and (not p.factor or observedMin > 1)
        result = result .. " target_met=" .. tostring(ok)
        S.say("EV", "clock-pilot", "seq=" .. w.seq, result)
        if not ok then
            local ambiguous = observedMax >= targetMin and observedMin <= targetMax and (not p.factor or observedMax > 1)
            result = (capFailure or (ambiguous and "target indeterminate at world-age resolution: " or "target not achieved: ")) .. result
        end
    end
    S.answer(w.seq, ok, "clock-pilot", result)
end

local function finishClockSample(c, now)
    local w = clockSample
    local ok, result = pcall(recordClockSample, w, c, now)
    if ok and not result then return end
    if w.pilot then
        if ok and not w.pilot.applied then
            ok, result = pcall(startCompressedWindow, w, c)
            if ok then return end
        end
        finishClockPilot(w, ok, result)
        return
    end
    clockSample = nil
    if ok then S.say("EV", "clock-sample", "seq=" .. w.seq, result) end
    S.answer(w.seq, ok, "clock-sample", result)
end

-- Normal OnTick completes the pilot; a stopped/paused world still gets its day length back if the paused hook runs.
checkPausedPilot = function()
    local w = clockSample
    if not w or not w.pilot then return end
    local ok, reason = pcall(function()
        local c = fixedClock()
        if not c or c.rate() ~= 1 or c.wallSeconds() * 1000 >= w.begin + w.duration + 500 then
            return "clock-pilot ended without a complete window"
        end
        -- This hook also runs on ordinary frames. Read pause state explicitly;
        -- a short pause must not be counted in a completed benchmark window.
        local paused = pilotPauseState()
        if paused == nil then return "clock-pilot cannot verify pause state" end
        if paused then return "clock-pilot interrupted by a pause" end
    end)
    if not ok then reason = "clock-pilot cannot verify pause state" end
    if reason then finishClockPilot(w, false, reason) end
end

-- A heartbeat for the lab's log: the clock and frame rate every five seconds of real time, and on a fixed tick the
-- game seconds it ran per wall second since the last beat.
local nextBeat, beatGame, beatWall = 0, nil, nil
Events.OnTick.Add(function()
    -- Every five seconds of the wall: on a fixed tick getTimestampMs is game time, so the tick's own wall clock.
    local c = fixedClock()
    local now = c and c.wallSeconds() * 1000 or getTimestampMs()
    if clockSample then finishClockSample(c, now) end
    if now < nextBeat then return end
    nextBeat = now + 5000
    local t = getGameTime()
    local fields = { side = S.side, hour = string.format("%.3f", t:getTimeOfDay()), fps = S.fps(),
        multiplier = string.format("%.3f", t:getTrueMultiplier()) }
    local c = fixedClock()
    if c then
        local game, wall = c.gameSeconds(), c.wallSeconds()
        fields.tick = rateName(c.rate())
        if beatWall and wall > beatWall then
            local achieved = (game - beatGame) / (wall - beatWall)
            fields.achieved = string.format("%.2f", achieved)
        end
        beatGame, beatWall = game, wall
    end
    S.event("beat", fields)
end)

S.say("LOADED", S.side)
