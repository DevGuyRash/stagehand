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

local worldPaused, pauseReading = false, "normal"
function isGamePaused()
    if pauseReading == "untyped" then return 0 end
    return worldPaused
end

local function pausedWall(ms, setPaused)
    wall = wall + ms
    worldPaused = setPaused
    event("OnTickEvenPaused")
    worldPaused = false
end

function clockPilotTests.intervalCannotMaskOverspeed()
    start(100)
    ticks(20)
    assert(math.abs(day - 6) < 0.00001, "unexpected synthetic baseline")
    ticks(10, 40)
    pausedWall(200, true)
    ticks(10, 40)
    local answer = assert(answers[1], "no answer after the compressed window")
    assert(answer.status == "fail", "phase=false-pass " .. answer.result)
    assert(answer.result:find("interrupted by a pause", 1, true), answer.result)
    assert(#answers == 1 and #events == 0 and #writes == 3 and day == 60)
end

function clockPilotTests.baselineCannotIncludeShortPause()
    start(100)
    ticks(7)
    pausedWall(150, true)
    reply(1, "fail", "interrupted by a pause")
    ticks(25)
    assert(#answers == 1 and #events == 0 and #writes == 0 and day == 60)
end

function clockPilotTests.cannotStartPaused()
    worldPaused = true
    Stagehand.execute("10 clock-pilot 100 1000")
    reply(1, "fail", "unpaused world")
    assert(#events == 0 and #writes == 0 and day == 60)
end

function clockPilotTests.pauseObservationMustBeTyped()
    pauseReading = "untyped"
    Stagehand.execute("10 clock-pilot 100 1000")
    reply(1, "fail", "cannot verify pause state")
    pauseReading = "normal"
    isGamePaused = nil
    Stagehand.execute("11 clock-pilot 100 1000")
    reply(2, "fail", "cannot verify pause state")
    assert(#events == 0 and #writes == 0 and day == 60)
end

function clockPilotTests.pauseStateLossWhileCompressedRestores()
    start(100)
    ticks(20)
    assert(day < 60)
    pauseReading = "untyped"
    pausedWall(45, false)
    reply(1, "fail", "cannot verify pause state")
    assert(#answers == 1 and #events == 0 and #writes == 3 and day == 60)
end

function clockPilotTests.pauseDuringOrdinaryTickVetoes()
    start(100)
    ticks(20)
    assert(day < 60)
    worldPaused = true
    update(25)
    reply(1, "fail", "unpaused world")
    assert(#answers == 1 and #events == 0 and #writes == 3 and day == 60)
end

function clockPilotTests.bothHookOrdersStillWorkWhileUnpaused()
    start(100)
    for _ = 1, 40 do
        wall, frames = wall + 50, frames + 1
        age = age + 30 * multiplier / day / 3600
        event("OnTickEvenPaused")
        event("OnTick")
    end
    reply(1, "ok", "target_met=true")
    assert(#answers == 1 and #events == 1 and #writes == 3 and day == 60)
end

-- Ages near 365 days lie in [2^13, 2^14) hours. Feed exact 1/1024-hour f32 units
-- of that bin, with true elapsed seconds specified separately from the wire values.
local function roundedOldAge(pulseStartSeconds, baselineSeconds)
    age = 365 * 24 + (pulseStartSeconds - baselineSeconds) / 3600
    t.getWorldAgeHours = function()
        assert(age > 8192 and age < 16384)
        return math.floor(age * 1024 + 0.5) / 1024 -- these test inputs are never midpoint ties
    end
end

local function knownWorldStep(ms, seconds)
    wall, frames, age = wall + ms, frames + 1, age + seconds / 3600
    event("OnTick")
    event("OnTickEvenPaused")
end

local function startOldPulse(pulseStartSeconds, target, duration, seq)
    roundedOldAge(pulseStartSeconds, 10)
    Stagehand.execute(tostring(seq or 10) .. " clock-pilot " .. tostring(target) .. " " .. tostring(duration))
    ticks(20, 50)
    assert(day < 60 and #answers == 0 and #writes == 2)
end

local function precisionBoundary(phase, elapsed)
    startOldPulse(phase, 100, 250)
    multiplier = elapsed * day / (5 * 30) -- matches the supplied update size and the applied day length
    for _ = 1, 5 do knownWorldStep(50, elapsed / 5) end
    local a = assert(answers[1], "no precision verdict")
    assert(a.status == "fail", "rounded-clock false PASS: " .. a.result)
    local text = reply(1, "fail", "target indeterminate at world-age resolution")
    assert(num(text, "world_s") == 24.609375 and num(text, "world_s_per_wall_s") == 98.4375)
    assert(num(text, "world_s_per_wall_s_resolution_min") < 90 and num(text, "world_s_per_wall_s_resolution_max") > 110)
    assert(day == 60 and #writes == 3 and #events == 1 and events[1]:find("target_met=false", 1, true))
end

function clockPilotTests.precisionCannotRoundALowRateIntoPassing()
    precisionBoundary(1.25, 22.375) -- 89.5 world seconds per wall second; just below 90
end

function clockPilotTests.precisionCannotRoundAHighRateIntoPassing()
    precisionBoundary(2, 27.75) -- 111 world seconds per wall second; just above 110
end

function clockPilotTests.aResolvedOldWindowCanStillPass()
    startOldPulse(2, 100, 1000)
    multiplier = 5 * day / 30
    for _ = 1, 20 do knownWorldStep(50, 5) end
    local text = reply(1, "ok", "target_met=true")
    assert(num(text, "world_s_per_wall_s_resolution_min") >= 90 and num(text, "world_s_per_wall_s_resolution_max") <= 110)
    assert(day == 60 and #writes == 3 and #events == 1)
end

function clockPilotTests.theBaselineMustClearlyBeSlowerBeforeAnySetter()
    roundedOldAge(2, 10)
    Stagehand.execute("10 clock-pilot 11 250")
    ticks(20, 50)
    reply(1, "fail", "baseline rate is indeterminate at world-age resolution")
    assert(#writes == 0 and #events == 0 and day == 60)
end

function clockPilotTests.precisionCannotHideThe59SecondVeto()
    startOldPulse(2, 100, 250)
    knownWorldStep(50, 59.25) -- reports 56.25; predicted step remains under 59
    local a = assert(answers[1], "rounded step hid the 59-second veto")
    assert(a.status == "fail", a.result)
    reply(1, "fail", "world-age resolution cannot verify the 59-second update limit")
    assert(#writes == 3 and #events == 0 and day == 60)
end

function clockPilotTests.theRawAndPredictedOversizeVetoesStillApply()
    startOldPulse(0, 100, 250)
    knownWorldStep(50, 59.25) -- phase chosen so this reading is 59.765625
    reply(1, "fail", "observed an oversized world update")
    assert(#events == 0 and day == 60)
    answers, writes = {}, {}
    startOldPulse(2, 100, 250, 11)
    multiplier = 1000
    knownWorldStep(50, 0.5) -- measured step stays small, predicted step is well above 59
    reply(1, "fail", "observed an oversized world update")
    assert(#events == 0 and day == 60)
end

function clockPilotTests.ordinaryClockSampleRemainsDiagnostic()
    roundedOldAge(1.25, 0)
    Stagehand.execute("10 clock-sample 250")
    for _ = 1, 5 do knownWorldStep(50, 22.375 / 5) end
    local a = assert(answers[1])
    assert(a.status == "ok" and a.verb == "clock-sample")
    assert(num(a.result, "world_s") == 24.609375 and num(a.result, "world_s_per_wall_s") == 98.4375)
    assert(num(a.result, "world_s_per_wall_s_resolution_min") == nil and not a.result:find("target_met", 1, true))
    assert(#events == 0 and #writes == 0 and day == 60)
end

function clockPilotTests.relativeUsesMeasuredBaselineAndKeepsTick()
    start("10x")
    ticks(10, 100) -- 5 W/s on this deliberately slower baseline, not the usual synthetic 10 W/s
    assert(math.abs(day - 6) < 0.000001 and #answers == 0 and #writes == 2)
    ticks(10, 100)
    local text = reply(1, "ok", "target_met=true")
    assert(num(text, "baseline_world_s_per_wall_s") == 5 and num(text, "target_world_s_per_wall_s") == 50)
    assert(num(text, "target_baseline_multiplier") == 10 and num(text, "achieved_baseline_multiplier") == 10)
    assert(num(text, "achieved_baseline_multiplier_resolution_min") >= 9)
    assert(num(text, "achieved_baseline_multiplier_resolution_max") <= 11)
    assert(num(text, "baseline_world_s_per_wall_s_resolution_min") < 5)
    assert(num(text, "baseline_world_s_per_wall_s_resolution_max") > 5)
    assert(day == 60 and #writes == 3 and #events == 1 and events[1] == "seq=10 " .. text)
end

function clockPilotTests.relativeRejectsAUnitFactorAndKeepsTheExplicitOptIn()
    Stagehand.execute("10 clock-pilot 1x")
    reply(1, "fail", "Nx over baseline")
    Stagehand.execute("11 clock-pilot 1000.01x")
    reply(2, "fail", "Nx over baseline")
    permit = false
    Stagehand.execute("12 clock-pilot 10x")
    reply(3, "fail", "start the lab with --clock-pilot")
    assert(day == 60 and #writes == 0 and #events == 0)
end

local function measuredOldBaseline(target)
    roundedOldAge(2, 52.734375) -- fifteen binary32 gaps of 3.515625 s across one wall second
    multiplier = 5.2734375
    start(target)
    for _ = 1, 20 do knownWorldStep(50, 52.734375 / 20) end
end

function clockPilotTests.relativeCannotPassOnRoundedPointsOrOnlyPulseUncertainty()
    measuredOldBaseline("10x")
    assert(day < 60 and #writes == 2 and #answers == 0)
    multiplier = (484 / 20) * day / 30
    for _ = 1, 20 do knownWorldStep(50, 484 / 20) end
    local text = reply(1, "fail", "target indeterminate at world-age resolution")
    local target = num(text, "target_world_s_per_wall_s")
    assert(num(text, "world_s_per_wall_s_resolution_min") >= target * 0.90)
    assert(num(text, "world_s_per_wall_s_resolution_max") <= target * 1.10)
    assert(num(text, "achieved_baseline_multiplier") >= 9)
    assert(num(text, "achieved_baseline_multiplier_resolution_min") < 9)
    assert(#events == 1 and events[1]:find("target_met=false", 1, true) and day == 60 and #writes == 3)
end

function clockPilotTests.relativeCannotUseAnUnresolvablyWideBaseline()
    roundedOldAge(2, 10)
    start("10x")
    ticks(20)
    reply(1, "fail", "baseline resolution cannot qualify this relative target")
    assert(day == 60 and #writes == 0 and #events == 0)
end

function clockPilotTests.relativeTargetCeilingUsesUnroundedBaselineBounds()
    measuredOldBaseline("18.5x") -- rounded center 975.5859375 W/s, but baseline-derived upper > 1000
    reply(1, "fail", "1000 world seconds/wall second request ceiling")
    assert(day == 60 and #writes == 0 and #events == 0)
end

function clockPilotTests.relativeCannotPassViaAClampedDayLength()
    start("115x")
    ticks(10, 100) -- 575 W/s would need 57.5 seconds/update; silently clamping to 55 would be in tolerance
    reply(1, "fail", "55-second planning margin")
    assert(day == 60 and #writes == 0 and #events == 0)
end

function clockPilotTests.relativeMeasuredCeilingDoesNotTurnAClampIntoSuccess()
    start("99x")
    ticks(20, 50) -- absolute request 990 W/s
    ticks(21, 48) -- measured W/s ~1031.25, ratio within 10% but outside the relative lane's absolute ceiling
    local text = reply(1, "fail", "1000 world seconds/wall second measured ceiling")
    local ratio = num(text, "achieved_baseline_multiplier")
    assert(ratio > 100 and ratio < 108.9 and #events == 1 and day == 60 and #writes == 3)
end

function clockPilotTests.relativeStillUsesThe59SecondVeto()
    start("10x")
    ticks(20)
    multiplier = 12
    update(50)
    reply(1, "fail", "observed an oversized world update")
    assert(day == 60 and #writes == 3 and #events == 0)
end

function clockPilotTests.absoluteRequestRemainsAnAbsoluteRequestCeiling()
    start(1000)
    ticks(20, 50)
    ticks(21, 48) -- the legacy absolute request tolerance is intentionally unchanged
    local text = reply(1, "ok", "target_met=true")
    assert(num(text, "world_s_per_wall_s") > 1041 and num(text, "world_s_per_wall_s") < 1042)
    assert(num(text, "target_baseline_multiplier") == nil and day == 60 and #writes == 3)
end


-- Additional controlled Stagehand pilot boundary cases. The fake wall, frames and world are not native results.
local function edgeOutput(failPhase)
    local edges,wire = {},{}
    local originalPrint=print
    print=function(line)
        local seq,update,hours,text=line:match("^%[STAGEHAND%] OBS (%d+) (%d+) (%S+) clock%-pilot%-boundary%-v1 (.*)$")
        if seq then
            local phase=text:match(" phase=s:(%l+)")
            assert(phase,"missing typed phase")
            if phase==failPhase then error("controlled boundary output problem",0) end
            edges[#edges+1]={seq=tonumber(seq),update=tonumber(update),hours=tonumber(hours),phase=phase,text=text}
            wire[#wire+1]=phase
        elseif line:find("[STAGEHAND] EV clock-pilot ",1,true) then
            wire[#wire+1]="ev"
        elseif line:match("^%[STAGEHAND%] ACK") then
            wire[#wire+1]="ack"
        end
        originalPrint(line)
    end
    return edges,wire
end

function clockPilotTests.inactiveSetterTimeCannotMaskOverspeed()
    local real=t.setMinutesPerDay
    t.setMinutesPerDay=function(self,value)
        if #writes==0 then wall=wall+200 end -- stock same-value setter, never an accelerated frame
        return real(self,value)
    end
    start(100)
    ticks(20,50)
    assert(wall==1200 and #writes==2 and day<60)
    ticks(25,40) -- 125 W/s in the actual active interval; old 200ms false PASS at 100 W/s.
    local a=assert(answers[1],"no final pilot ACK")
    assert(a.status=="fail","inactive setter false PASS: " .. a.result)
    local detail=reply(1,"fail","target not achieved")
    assert(num(detail,"world_s_per_wall_s")==125 and num(detail,"wall_s")==1 and day==60)
end

function clockPilotTests.boundedExactReadbacksBracketSetters()
    local edges,wire=edgeOutput()
    local real=t.setMinutesPerDay
    t.setMinutesPerDay=function(self,value)
        if #writes>0 then wall=wall+125 end -- known elapsed setter time, not game ticks
        return real(self,value)
    end
    start(100)
    ticks(20,50)
    assert(#edges==1 and #answers==0)
    local applied=edges[1]
    assert(applied.seq==10 and applied.phase=="applied" and applied.hours>0 and applied.update==20)
    assert(num(applied.text,"fixed_frame_entry")==20 and num(applied.text,"fixed_monotonic_before_ms")==1000)
    assert(num(applied.text,"fixed_monotonic_after_ms")==1125)
    assert(num(applied.text,"before_day_minutes")==60 and math.abs(num(applied.text,"after_day_minutes")-6)<0.00001)
    ticks(20,50)
    local replyText=reply(1,"ok","target_met=true")
    assert(num(replyText,"wall_s")==1 and num(replyText,"world_s_per_wall_s")==100)
    local restored=assert(edges[2])
    assert(#edges==2 and restored.seq==10 and restored.phase=="restored" and restored.update==40)
    assert(num(restored.text,"fixed_frame_entry")==40
        and num(restored.text,"fixed_monotonic_before_ms")==2125 and num(restored.text,"fixed_monotonic_after_ms")==2250)
    assert(restored.text:find("closed_from_applied=true",1,true) and num(restored.text,"after_day_minutes")==60)
    assert(table.concat(wire,"/")=="applied/restored/ev/ack" and #writes==3)
end

function clockPilotTests.alreadyOriginalCannotProveHeldRestore()
    local edges=edgeOutput()
    start(100)
    ticks(39,50)
    local real=t.getMinutesPerDay
    local reads=0
    t.getMinutesPerDay=function(self)
        reads=reads+1
        if reads==2 then day=60 end -- after last check sampled the applied value, before cleanup's read
        return real(self)
    end
    update(50)
    reply(1,"fail","day length changed before restoration")
    assert(day==60 and #writes==2 and #faults==0 and #events==0 and #edges==2)
    assert(edges[2].text:find("closed_from_applied=false",1,true))
end

function clockPilotTests.unavailableClosingClockStillRestores()
    local edges=edgeOutput()
    local real=t.setMinutesPerDay
    t.setMinutesPerDay=function(self,value)
        real(self,value)
        if #writes==3 then
            local fromClock=StagehandClock.wallSeconds
            StagehandClock.wallSeconds=function()
                StagehandClock.wallSeconds=fromClock
                return 0/0 -- one invalid closing clock read; unrelated periodic poll remains supported
            end
        end
    end
    start(100)
    ticks(40,50)
    reply(1,"fail","restoration receipt unavailable")
    assert(day==60 and #writes==3 and #faults==0 and #events==0 and #edges==1)
end

function clockPilotTests.failedApplyReceiptAlwaysRestores()
    local edges=edgeOutput("applied")
    start(100)
    ticks(20,50)
    reply(1,"fail","controlled boundary output problem")
    assert(day==60 and #writes==3 and #faults==0 and #events==0 and #edges==0)
end

function clockPilotTests.failedRestoreReceiptCannotPass()
    local edges=edgeOutput("restored")
    start(100)
    ticks(40,50)
    reply(1,"fail","restoration receipt unavailable")
    assert(day==60 and #writes==3 and #faults==0 and #events==0 and #edges==1)
end

function clockPilotTests.stoppedPulseDoesNotEarnPassingCoverage()
    local edges=edgeOutput()
    start(100)
    ticks(20,50)
    pausedWall(45,true)
    reply(1,"fail","interrupted by a pause")
    assert(day==60 and #writes==3 and #faults==0 and #events==0 and #edges==1)
    -- Same frame would not prove a nonempty pulse, so no closing qualification observed.
end

function clockPilotTests.nonfiniteRestoreHeaderCannotQualify()
    local observed,wire = edgeOutput()
    local read = t.getWorldAgeHours
    local setter = t.setMinutesPerDay
    local poison = false
    local seen = 0
    t.setMinutesPerDay = function(self, value)
        setter(self,value)
        if #writes == 3 then poison = true end
    end
    t.getWorldAgeHours = function(self)
        if poison then
            poison = false
            seen = seen + 1
            return 0/0
        end
        return read(self)
    end
    start(100)
    ticks(40,50)
    reply(1,"fail","restoration receipt unavailable")
    assert(seen == 1 and day == 60 and #writes == 3 and #faults == 0)
    assert(#observed == 1 and observed[1].phase == "applied" and #events == 0)
    assert(table.concat(wire,"/") == "applied/ack")
end

function clockPilotTests.signedFiniteHeadersStillEmitExactlyOnce()
    local passed,reads,supplied = {},0,0
    local originalPrint = print
    print = function(line)
        local value = line:match("^%[STAGEHAND%] OBS 127 0 (%S+) signed%-age%-guard amount=42$")
        if value then passed[#passed+1] = value end
        originalPrint(line)
    end
    t.getWorldAgeHours = function()
        reads = reads + 1
        return supplied
    end
    for _,ageValue in ipairs({-0.125,0,18.5}) do
        supplied = ageValue
        Stagehand.observation("signed-age-guard",nil,{amount=42},127)
        assert(passed[#passed] == tostring(ageValue))
    end
    for _,bad in ipairs({0/0,math.huge,-math.huge}) do
        supplied = bad
        local ok, err = pcall(Stagehand.observation,"signed-age-guard",nil,{amount=42},127)
        assert(not ok and tostring(err):find("needs a finite world age",1,true))
    end
    assert(reads == 6 and #passed == 3)
end

function clockPilotTests.backdatedClosingCannotQualify()
    local observed,wire = edgeOutput()
    start(100)
    ticks(39,50)
    local realClock = StagehandClock.wallSeconds
    local reads = 0
    StagehandClock.wallSeconds = function()
        reads = reads + 1
        if reads == 3 then return 1.25 end -- the final sampled clock has already reached 2.0
        return realClock()
    end
    update(50)
    reply(1,"fail","restoration receipt unavailable")
    assert(reads >= 3 and day == 60 and #writes == 3 and #faults == 0)
    assert(#observed == 1 and #events == 0 and table.concat(wire,"/") == "applied/ack")
end

-- The pre-restore read is evidence, not permission to try the saved day length.
function clockPilotTests.closingReadFailureStillRestores()
    local edges, wire = edgeOutput()
    start(100)
    ticks(39)
    local reads = 0
    t.getMinutesPerDay = function()
        reads = reads + 1
        if reads == 2 then error("lost pre-restore reading", 0) end
        return day
    end
    update(50)
    assert(day == 60 and #writes == 3, "lost pre-restore reading left a shortened day: " .. day)
    reply(1, "fail", "restoration receipt unavailable")
    assert(reads == 3 and #edges == 1 and #events == 0 and #faults == 0)
    assert(table.concat(wire, "/") == "applied/ack")
end

function clockPilotTests.lostDayGetterStillAttemptsRestoreAndFailsClosed()
    local edges, wire = edgeOutput()
    start(100)
    ticks(20)
    t.getMinutesPerDay = function() error("day clock unavailable", 0) end
    pausedWall(10, true)
    assert(day == 60 and #writes == 3, "lost getter prevented the restore attempt: " .. day)
    reply(1, "fail", "day-length restore failed")
    assert(#edges == 1 and #events == 0 and #faults == 1)
    assert(table.concat(wire, "/") == "applied/ack")
    event("OnTickEvenPaused")
    assert(#writes == 3 and #answers == 1 and #faults == 1)
end
