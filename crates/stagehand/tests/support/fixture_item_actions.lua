-- The simulated engine owns the queue and survivor state; the real fixtures own command dispatch and ACKs.
local callbacks, acknowledgements = {}, {}
local wall, game = 0, 0
local player = {}

Events = setmetatable({}, { __index = function(_, event)
    return { Add = function(callback)
        callbacks[event] = callbacks[event] or {}
        table.insert(callbacks[event], callback)
    end }
end })

function isServer() return false end
function getFileReader() return nil end
function getTimestampMs() return game end
function getAverageFPS() return 60 end

local gameTime = {
    getTimeOfDay = function() return 9 end,
    getTrueMultiplier = function() return 1 end,
}
function getGameTime() return gameTime end

StagehandClock = {
    fixed = function() return true end,
    frames = function() return 0 end,
    rate = function() return 1 end,
    wallSeconds = function() return wall / 1000 end,
    gameSeconds = function() return game / 1000 end,
}

function print(line)
    local seq, status, verb, detail = line:match("^%[STAGEHAND%] ACK (%d+) (%S+) (%S+) (.*)$")
    if not seq then return end
    seq = tonumber(seq)
    acknowledgements[seq] = acknowledgements[seq] or {}
    table.insert(acknowledgements[seq], { status = status, verb = verb, detail = detail, seated = player.sitting == true })
end

local function tick(wallMs, gameMs)
    wall = wall + wallMs
    game = game + (gameMs or wallMs)
    for _, event in ipairs({ "OnTick", "OnTickEvenPaused" }) do
        for _, callback in ipairs(callbacks[event] or {}) do callback() end
    end
end

local function pending(seq)
    assert(not acknowledgements[seq], "command " .. seq .. " answered before it was done")
end

local function answered(seq, status, verb, detail)
    local seen = acknowledgements[seq] or {}
    assert(#seen == 1, "command " .. seq .. ": expected one ACK, got " .. #seen)
    local ack = seen[1]
    assert(ack.status == status and ack.verb == verb and ack.detail ~= "",
        ("command %d: expected %s %s, got %s %s %s"):format(seq, status, verb, ack.status, ack.verb, ack.detail))
    if detail then assert(ack.detail == detail, "unexpected answer: " .. ack.detail) end
    return ack.detail, ack.seated
end

local carried, queue = {}, {}
local queueState = { queue = queue }
local inventory = {}
function inventory:getFirstTypeRecurse(fullType)
    for _, item in ipairs(carried) do
        if item:getFullType() == fullType then return item end
    end
end
function inventory:contains(wanted)
    for _, item in ipairs(carried) do
        if item == wanted then return true end
    end
    return false
end

local wornItems = {}
function wornItems:getItemById(id)
    if player.worn and player.worn:getID() == id then return player.worn end
end
function player:getInventory() return inventory end
function player:getPrimaryHandItem() return self.primary end
function player:getSecondaryHandItem() return self.secondary end
function player:getWornItems() return wornItems end
function player:isDead() return self.dead == true end
function player:isSitOnGround() return self.sitting == true end
function player:getVariableBoolean(name)
    assert(name == "SitGroundStarted", "unexpected animation variable")
    return self.sitReady == true
end
function getSpecificPlayer() return player end

local function itemOf(fullType, twoHanded)
    local id = #carried + 1
    local item = {
        getID = function() return id end,
        getFullType = function() return fullType end,
        isTwoHandWeapon = function() return twoHanded == true end,
    }
    table.insert(carried, item)
    return item
end

local function retire(action)
    for i, queued in ipairs(queue) do
        if action == queued then
            table.remove(queue, i)
            queueState.current = queue[1]
            return
        end
    end
end

local function newAction(_, character, item, _duration, _primary, twoHands)
    return {
        character = character, item = item, twoHands = twoHands,
        perform = retire, forceCancel = retire,
        stop = function(self) return self:forceCancel() end,
    }
end

ISBaseTimedAction = { derive = function() return {} end }
ISEquipWeaponAction = { new = newAction }
ISWearClothing = { new = newAction }
ISEatFoodAction = { new = function(self, character, item, portion)
    local action = newAction(self, character, item)
    action.portion = portion
    return action
end }
ISSitOnGround = { new = function(_, character)
    local action = newAction(nil, character)
    function action:start() self.started = true end -- requests the transition; does not change posture
    function action:perform()
        self.performed = true
        retire(self)
    end
    return action
end }
local refuseAction = false
ISTimedActionQueue = {
    add = function(action)
        if refuseAction then return nil end
        table.insert(queue, action)
        queueState.current = queue[1]
        return queueState
    end,
    clear = function()
        for i = #queue, 1, -1 do queue[i] = nil end
        queueState.current = nil
    end,
    hasAction = function(action)
        for _, queued in ipairs(queue) do if action == queued then return true end end
        return false
    end,
    getTimedActionQueue = function() return queueState end,
}

itemActions = {}

function itemActions.equip()
    local exact = itemOf("Base.Plank", true)
    player.primary = itemOf("Base.Plank", true)
    Stagehand.execute("41 equip Base.Plank")
    pending(41)
    tick(100)
    pending(41)
    Stagehand.execute("42 ping")
    answered(42, "ok", "ping", "pong client")
    player.primary = exact
    tick(100)
    pending(41) -- only one of the two hands is ready
    player.secondary = exact
    queue[1]:perform()
    tick(100)
    answered(41, "ok", "equip", "Base.Plank")
    tick(100)
    answered(41, "ok", "equip", "Base.Plank")
end

function itemActions.wear()
    local exact = itemOf("Base.Bag_Schoolbag")
    player.worn = itemOf("Base.Bag_Schoolbag")
    Stagehand.execute("41 wear Base.Bag_Schoolbag")
    pending(41)
    tick(100)
    pending(41)
    queue[1]:perform()
    tick(100)
    pending(41) -- the queue can retire before the worn state appears
    player.worn = exact
    tick(100)
    answered(41, "ok", "wear", "Base.Bag_Schoolbag")
end

function itemActions.missing()
    Stagehand.execute("41 equip Base.WaterBottle")
    local detail = answered(41, "fail", "equip")
    assert(detail:find("not carried", 1, true), "the answer did not explain why: " .. detail)
    assert(#queue == 0, "an action queued without a carried item")
end

function itemActions.refused()
    itemOf("Base.WaterBottle")
    refuseAction = true
    Stagehand.execute("41 equip Base.WaterBottle")
    answered(41, "fail", "equip")
    assert(#queue == 0, "a refused action entered the queue")
end

function itemActions.cancel()
    itemOf("Base.WaterBottle")
    Stagehand.execute("41 equip Base.WaterBottle")
    pending(41)
    local unrelated = {}
    table.insert(queue, unrelated)
    queue[1]:stop()
    tick(100)
    answered(41, "fail", "equip")
    assert(#queue == 1 and queue[1] == unrelated, "failed equip changed a different action")
    tick(100)
    answered(41, "fail", "equip")
end

function itemActions.dead()
    itemOf("Base.Bag_Schoolbag")
    Stagehand.execute("41 wear Base.Bag_Schoolbag")
    pending(41)
    player.dead = true
    tick(100)
    answered(41, "fail", "wear")
end

function itemActions.timeout()
    local exact = itemOf("Base.WaterBottle")
    Stagehand.execute("41 equip Base.WaterBottle")
    pending(41)
    tick(250, 600000) -- the fixed simulation clock jumps ten minutes; the wall barely moves
    pending(41)
    tick(59500, 0) -- the fixture must explain failure before the default 60s scenario timeout
    answered(41, "fail", "equip")
    player.primary = exact -- a late update cannot turn the failure into a second answer
    tick(500, 0)
    answered(41, "fail", "equip")
end

function itemActions.delayedReadback(verb, delay, expected)
    local name = verb == "equip" and "Base.WaterBottle" or "Base.Bag_Schoolbag"
    local exact = itemOf(name)
    Stagehand.execute("41 " .. verb .. " " .. name)
    pending(41)
    queue[1]:perform()
    -- Neither callback ran while the client stalled. The first readback is the evidence.
    if verb == "equip" then player.primary = exact else player.worn = exact end
    tick(delay, 0)
    local detail = expected == "ok" and name or "timed out waiting to confirm " .. name
    answered(41, expected, verb, detail)
    tick(500, 0)
    answered(41, expected, verb, detail)
end

function itemActions.explicitEatMissing()
    itemOf("Base.TinnedBeans_Open")
    itemOf("Base.Apple")
    local unrelated = {}
    table.insert(queue, unrelated)
    Stagehand.execute("41 act eat Base.Orange")
    local detail = answered(41, "fail", "act")
    assert(detail:find("Base.Orange", 1, true), "the answer did not name the missing item: " .. detail)
    assert(#queue == 1 and queue[1] == unrelated, "missing food changed unrelated work")
end

function itemActions.defaultEatMissing()
    local unrelated = {}
    table.insert(queue, unrelated)
    Stagehand.execute("41 act eat")
    answered(41, "fail", "act")
    assert(#queue == 1 and queue[1] == unrelated, "missing default food changed unrelated work")
end

function itemActions.explicitEat()
    itemOf("Base.TinnedBeans_Open")
    local exact = itemOf("Base.Apple")
    table.insert(queue, {})
    Stagehand.execute("41 act eat Base.Apple")
    answered(41, "ok", "act", "acting eat")
    assert(#queue == 1 and queue[1].item == exact and queue[1].portion == 1,
        "eat did not start a full portion of the requested item")
end

function itemActions.defaultEat()
    local apple = itemOf("Base.Apple")
    Stagehand.execute("41 act eat")
    answered(41, "ok", "act", "acting eat")
    assert(#queue == 1 and queue[1].item == apple, "eat did not fall back to an apple")
    local beans = itemOf("Base.TinnedBeans_Open")
    Stagehand.execute("42 act eat")
    answered(42, "ok", "act", "acting eat")
    assert(#queue == 1 and queue[1].item == beans, "eat did not prefer open beans after they became available")
end

sitActions = {}

local function requestSit()
    Stagehand.execute("41 sit")
    pending(41)
    return assert(queue[1], "no sit action queued")
end

local function sitFailure(why)
    local detail = answered(41, "fail", "sit")
    assert(detail:find(why, 1, true), "unexpected sit failure: " .. detail)
end

function sitActions.confirmed()
    local action = requestSit()
    action:start()
    assert(action.started, "the fixture did not forward vanilla start")
    tick(100)
    pending(41)
    player.sitting = true
    tick(100)
    pending(41)
    player.sitReady = true
    tick(100)
    pending(41) -- even the finished posture cannot replace this action's own completion
    action:perform()
    assert(action.performed and #queue == 0, "the fixture did not forward vanilla perform")
    tick(100)
    local _, seated = answered(41, "ok", "sit", "sitting")
    assert(seated, "successful reply was emitted while standing")
    tick(100)
    answered(41, "ok", "sit", "sitting")
end

function sitActions.unowned(poseBeforeStart)
    local action = requestSit()
    if poseBeforeStart then
        player.sitting, player.sitReady = true, true
        action:start()
    else
        action:start()
        queueState.current = {} -- a stale completion from a no-longer-owned action
        player.sitting, player.sitReady = true, true
    end
    tick(100)
    pending(41)
    action:perform()
    tick(100)
    sitFailure("finished without seating")
end

function sitActions.notSeated(completedAnimation)
    local action = requestSit()
    action:start()
    player.sitting, player.sitReady = true, completedAnimation
    action:perform()
    if completedAnimation then player.sitting = false end
    tick(100)
    sitFailure("finished without seating")
end

function sitActions.refused()
    refuseAction = true
    Stagehand.execute("41 sit")
    sitFailure("queue refused")
    assert(#queue == 0)
end

function sitActions.cancelled(method)
    local action = requestSit()
    if method == "stop" then action:start() end
    local other = {}
    table.insert(queue, other)
    action[method](action)
    player.sitting, player.sitReady = true, true
    tick(100)
    sitFailure("interrupted")
    assert(#queue == 1 and queue[1] == other, "sit failure touched another action")
    tick(100)
    sitFailure("interrupted")
end

function sitActions.alreadySeated()
    player.sitting = true
    local other = {}
    ISTimedActionQueue.add(other)
    Stagehand.execute("41 sit")
    local _, seated = answered(41, "ok", "sit", "sitting")
    assert(seated and #queue == 1 and queue[1] == other, "sit disturbed the already seated actor")
end

function sitActions.timeout()
    local action = requestSit()
    tick(29999, 3600000)
    pending(41)
    tick(1, 0)
    sitFailure("timed out")
    action:start()
    player.sitting, player.sitReady = true, true
    action:perform()
    tick(100)
    sitFailure("timed out") -- completion after expiry cannot answer the old sequence again
end
