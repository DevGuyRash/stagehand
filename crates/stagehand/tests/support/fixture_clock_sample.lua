-- Only these doubles supply native clocks. The actual fixture owns dispatch, measurement, event and ACK.
local callbacks, acks, samples = {}, {}, {}
local fixed, wallMs, frames, worldAge = true, 0, 0, 23.98
local physics, multiplied, timestepReads = 0, 0, 0
StagehandClock = {
    fixed = function() return fixed end, frames = function() return frames end,
    wallSeconds = function() return wallMs / 1000 end, gameSeconds = function() return frames / 60 end,
    rate = function() return 1 end, step = function() return 1 / 60 end,
    setRate = function() error("a sample changed the engine's fixed rate") end,
}
local gameTime = {
    getWorldAgeHours = function() return worldAge end,
    getTimeOfDay = function() return worldAge % 24 end,
    getTrueMultiplier = function() return 999 end,
    getMultiplier = function() return 999 end,
    getPhysicsSecondsSinceLastUpdate = function() timestepReads = timestepReads + 1; return physics end,
    getMultipliedSecondsSinceLastUpdate = function() timestepReads = timestepReads + 1; return multiplied end,
}

Events = setmetatable({}, {
    __index = function(_, event)
        return { Add = function(fn)
            callbacks[event] = callbacks[event] or {}
            table.insert(callbacks[event], fn)
        end }
    end,
})
function isServer() return false end
function getFileReader() return nil end
function getGameTime() return gameTime end
function getAverageFPS() return 60 end
-- When fixed, this is an arbitrarily sped-up gameplay timestamp, not the wall denominator.
function getTimestampMs() return fixed and wallMs * 777 or wallMs end

function print(line)
    local seq, status, verb, answer = line:match("^%[STAGEHAND%] ACK (%d+) (%S+) (%S+) (.*)$")
    if seq then acks[#acks + 1] = { seq = tonumber(seq), status = status, verb = verb, answer = answer } end
    local event = line:match("^%[STAGEHAND%] EV clock%-sample (.*)$")
    if event then samples[#samples + 1] = event end
end

local function tick(ms, worldSeconds, physicsStep, multipliedStep)
    wallMs, frames = wallMs + ms, frames + 1
    worldAge = worldAge + worldSeconds / 3600
    physics, multiplied = physicsStep or 1 / 60, multipliedStep or 1 / 60
    for _, cb in ipairs(callbacks.OnTick) do cb() end
end

local function replied(index, seq, status, contains)
    local ack = assert(acks[index], "missing ACK " .. index)
    assert(ack.seq == seq and ack.status == status, "unexpected ACK " .. ack.verb .. ": " .. ack.answer)
    assert(ack.answer:find(contains, 1, true), ack.answer)
    return ack.answer
end

local function num(text, key)
    return tonumber((" " .. text .. " "):match(" " .. key .. "=([^ ]+) "))
end

clockSampleTests = {}

function clockSampleTests.fixedWindow()
    Stagehand.execute("10 clock-sample 1000")
    -- 1,000 elapsed world seconds observed across the 24h edge, over exactly one real-wall second.
    for i = 1, 19 do tick(50, 50, i == 5 and 0.05 or 1 / 60, i == 7 and 0.5 or 1 / 60) end
    assert(#acks == 0 and #samples == 0, "clock sample answered before its wall window")
    tick(50, 50)
    local text = replied(1, 10, "ok", "wall_clock=fixed-monotonic")
    assert(num(text, "wall_s") == 1 and num(text, "world_s") == 1000 and num(text, "world_s_per_wall_s") == 1000)
    assert(num(text, "world_step_max_s") == 50 and num(text, "physics_step_max_s") == 0.05)
    assert(num(text, "multiplied_step_max_s") == 0.5 and num(text, "updates") == 20 and num(text, "fixed_frames") == 20)
    assert(#samples == 1 and samples[1] == "seq=10 " .. text and timestepReads == 40)
    tick(50, 100)
    assert(#acks == 1 and #samples == 1 and timestepReads == 40, "sampling did not turn itself off")
end

function clockSampleTests.noWorldProgress()
    fixed = false
    Stagehand.execute("10 clock-sample 250")
    tick(125, 0)
    tick(125, 0)
    local text = replied(1, 10, "ok", "wall_clock=engine-timestamp")
    assert(num(text, "wall_s") == 0.25 and num(text, "world_s") == 0 and num(text, "world_s_per_wall_s") == 0)
    assert(not num(text, "fixed_frames") and #samples == 1)
end

function clockSampleTests.invalidAndBusy()
    Stagehand.execute("1 clock-sample 0")
    Stagehand.execute("2 clock-sample 10001")
    replied(1, 1, "fail", "250 to 10000")
    replied(2, 2, "fail", "250 to 10000")
    Stagehand.execute("3 clock-sample 250")
    Stagehand.execute("4 clock-sample 500")
    replied(3, 4, "fail", "already running")
    tick(250, 5)
    replied(4, 3, "ok", "world_s=5.000000")
    assert(#samples == 1)
end

function clockSampleTests.invalidEngineStep()
    Stagehand.execute("10 clock-sample 250")
    tick(100, 1, math.huge)
    replied(1, 10, "fail", "invalid physics step")
    tick(250, 1, 0.01)
    assert(#samples == 0 and #acks == 1)
end

function clockSampleTests.rewound()
    Stagehand.execute("10 clock-sample 250")
    tick(100, -1)
    replied(1, 10, "fail", "world age went backward")
    Stagehand.execute("11 clock-sample 250")
    tick(-50, 1)
    replied(2, 11, "fail", "wall time went backward")
    assert(#samples == 0)
end

function clockSampleTests.inactive()
    tick(100, 1)
    Stagehand.execute("1 clock")
    replied(1, 1, "ok", "multiplier=999.000 true=999.000 fps=60 tick=1")
    assert(timestepReads == 0 and #samples == 0)
end
