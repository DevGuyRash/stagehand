-- The Lua fixture owns dispatch and ACKs; the toy engine owns seating, action lifecycle, and the clocks.
local callbacks, acknowledgements = {}, {}
local wall, game = 0, 0
Events = setmetatable({}, { __index = function(_, event)
    return { Add = function(fn)
        callbacks[event] = callbacks[event] or {}
        table.insert(callbacks[event], fn)
    end }
end })
function isServer() return false end
function getFileReader() return nil end
function getTimestampMs() return game end
function getAverageFPS() return 60 end
local time = { getTimeOfDay = function() return 9 end, getTrueMultiplier = function() return 1 end }
function getGameTime() return time end
StagehandClock = {
    fixed = function() return true end,
    rate = function() return 1 end,
    wallSeconds = function() return wall / 1000 end,
    gameSeconds = function() return game / 1000 end,
}

function print(line)
    local seq, status, verb, detail = line:match("^%[STAGEHAND%] ACK (%d+) (%S+) (%S+) (.*)$")
    if not seq then return end
    seq = tonumber(seq)
    acknowledgements[seq] = acknowledgements[seq] or {}
    table.insert(acknowledgements[seq], { status = status, verb = verb, detail = detail })
end

local function frame(wallMs, gameMs, paused)
    wall, game = wall + wallMs, game + (gameMs or wallMs)
    if not paused then
        for _, fn in ipairs(callbacks.OnTick or {}) do fn() end
    end
    for _, fn in ipairs(callbacks.OnTickEvenPaused or {}) do fn() end
end

local function pending(seq)
    assert(not acknowledgements[seq], "command " .. seq .. " answered before entry was confirmed")
end

local function answered(seq, status, verb, detail)
    local seen = acknowledgements[seq] or {}
    assert(#seen == 1, "command " .. seq .. ": expected one ACK, got " .. #seen)
    local ack = seen[1]
    assert(ack.status == status and ack.verb == verb and ack.detail:find(detail, 1, true),
        ("command %d: expected %s %s %s, got %s %s %s"):format(seq, status, verb, detail, ack.status, ack.verb, ack.detail))
    return ack.detail
end

local actor = { x = 100.5, y = 200.5, z = 0 }
local actualPlayer = actor
function actor:getX() return self.x end
function actor:getY() return self.y end
function actor:getZ() return self.z end
function actor:setX(x) self.x = x end
function actor:setY(y) self.y = y end
function actor:setLastX() end
function actor:setLastY() end
function actor:isDead() return self.dead == true end
function actor:getVehicle() return self.car end
function getSpecificPlayer() return actualPlayer end

Vector3f = { new = function() return {} end }
local offset = { x = function() return 103.5 end, y = function() return 200.5 end }
local outside = { getOffset = function() return offset end }
local function newCar(id)
    local car = {}
    function car:getId() return id end
    function car:DistTo() return 3 end
    function car:getPassengerPosition(seat, pose)
        return (seat == 0 or seat == 1) and pose == "outside" and outside or nil
    end
    function car:getWorldPos() return offset end
    function car:getMaxPassengers() return 2 end
    function car:isSeatInstalled(seat) return self.missingSeat ~= seat end
    function car:isSeatOccupied(seat) return self.occupiedSeat == seat or self.blockedSeat == seat end
    function car:getSeat(p) return p.car == self and p.seat or -1 end
    function car:getCharacter(seat) return self.occupiedSeat == seat and self.occupant or nil end
    return car
end
local lab = newCar(476)
local carVisible = false
local square = { getVehicleContainer = function() if carVisible then return lab end end }
local cell = {
    getGridSquare = function(_, x, y, z)
        if x == 103 and y == 200 and z == 0 then return square end
    end,
}
function getCell() return cell end

local function occupy(p, car, seat)
    if p.car and p.car.occupant == p then
        p.car.occupant, p.car.occupiedSeat = nil, nil
    end
    p.car, p.seat = car, seat
    if car then car.occupant, car.occupiedSeat = p, seat end
end
local queue, refusal = {}, false
local function remove(action)
    for i, queued in ipairs(queue) do
        if queued == action then table.remove(queue, i); return end
    end
end
ISBaseTimedAction = { derive = function() return {} end }
ISEnterVehicle = {}
function ISEnterVehicle:new(character, vehicle, seat)
    return setmetatable({ character = character, vehicle = vehicle, seat = seat }, { __index = self })
end
function ISEnterVehicle:start()
    self.started = true
    occupy(self.character, self.vehicle, self.seat)
end
function ISEnterVehicle:perform()
    if self.refusePerform then return false end
    self.performedCount = (self.performedCount or 0) + 1
    remove(self)
    return "vanilla perform", self.seat
end
function ISEnterVehicle:stop()
    occupy(self.character, nil, nil)
    remove(self)
    return "vanilla stop"
end
function ISEnterVehicle:forceCancel()
    remove(self)
    return "vanilla cancel"
end
local vanillaPerform, vanillaStop = ISEnterVehicle.perform, ISEnterVehicle.stop
ISTimedActionQueue = {
    add = function(action)
        if refusal then return nil end
        table.insert(queue, action)
        return queue
    end,
    clear = function()
        for i = #queue, 1, -1 do
            local action = queue[i]
            if action.started then action:stop()
            elseif action.forceCancel then action:forceCancel()
            else table.remove(queue, i)
            end
        end
    end,
}

local function request(line)
    carVisible = true
    Stagehand.execute("41 enter-wait " .. (line or "0"))
    frame(1)
    return queue[1]
end

vehicleEntry = {}

function vehicleEntry.legacy()
    Stagehand.execute("41 enter")
    pending(41)
    carVisible = true
    frame(1)
    assert(answered(41, "ok", "enter", "entering seat 1") == "entering seat 1")
    assert(#queue == 1 and queue[1].seat == 1 and actor:getVehicle() == nil)
end

function vehicleEntry.observed()
    Stagehand.execute("41 enter-wait 0")
    frame(10)
    pending(41)
    assert(#queue == 0)
    carVisible = true
    frame(1)
    local action = assert(queue[1], "no vanilla action queued")
    assert(ISEnterVehicle.perform == vanillaPerform and ISEnterVehicle.stop == vanillaStop,
        "the fixture changed handlers for every action")
    action:start()
    assert(actor:getVehicle() == lab and lab:getCharacter(0) == actor)
    frame(1)
    pending(41)
    local result, seat = action:perform()
    assert(result == "vanilla perform" and seat == 0 and action.performedCount == 1 and #queue == 0)
    occupy(actor, newCar(lab:getId()), 0)
    frame(1)
    pending(41) -- same network ID is not enough if a different object now occupies it
    occupy(actor, lab, 1)
    frame(1)
    pending(41)
    occupy(actor, lab, 0)
    lab.occupant = {}
    frame(1)
    pending(41)
    occupy(actor, lab, 0)
    frame(1)
    assert(answered(41, "ok", "enter-wait", "car=476 seat=0") == "car=476 seat=0")
    frame(1)
    answered(41, "ok", "enter-wait", "car=476 seat=0")
end

function vehicleEntry.default()
    carVisible = true
    Stagehand.execute("41 enter-wait")
    frame(1, 0, true)
    pending(41)
    assert(#queue == 0, "a paused frame started the action")
    frame(1)
    local action = assert(queue[1])
    assert(action.seat == 1)
    pending(41)
    action:start()
    action:perform()
    frame(1)
    answered(41, "ok", "enter-wait", "car=476 seat=1")
end

function vehicleEntry.interrupted()
    local action = assert(request())
    action:start()
    local other = {}
    table.insert(queue, other)
    assert(action:stop() == "vanilla stop" and actor:getVehicle() == nil)
    frame(1)
    answered(41, "fail", "enter-wait", "interrupted")
    assert(#queue == 1 and queue[1] == other, "observing interruption touched unrelated queued work")
end

function vehicleEntry.cancelledBeforeStart()
    local action = assert(request())
    assert(action:forceCancel() == "vanilla cancel")
    frame(1)
    answered(41, "fail", "enter-wait", "interrupted")
end

function vehicleEntry.rejection()
    refusal = true
    assert(request() == nil)
    answered(41, "fail", "enter-wait", "queue refused")
end

function vehicleEntry.performedFalse()
    local action = assert(request())
    action:start()
    action.refusePerform = true
    assert(action:perform() == false)
    frame(1)
    answered(41, "fail", "enter-wait", "vanilla action rejected")
end

function vehicleEntry.invalidSeats()
    local other = {}
    table.insert(queue, other)
    assert(request("2") == other)
    answered(41, "fail", "enter-wait", "no installed seat")
    assert(#queue == 1 and queue[1] == other and actor:getX() == 100.5)
    lab.blockedSeat = 0
    Stagehand.execute("42 enter-wait 0")
    frame(1)
    answered(42, "fail", "enter-wait", "occupied")
    assert(#queue == 1 and queue[1] == other and actor:getX() == 100.5)
end

function vehicleEntry.discoveryTimeout()
    Stagehand.execute("41 enter-wait 0")
    frame(14999, 600000)
    pending(41)
    frame(1, 0, true)
    answered(41, "fail", "enter-wait", "no vehicle")
    carVisible = true
    frame(1)
    assert(#queue == 0)
    answered(41, "fail", "enter-wait", "no vehicle")
end

function vehicleEntry.confirmationTimeout()
    local action = assert(request())
    action:start()
    frame(29999, 600000, true)
    pending(41)
    frame(1, 0, true)
    answered(41, "fail", "enter-wait", "timed out waiting to confirm")
    action:perform()
    frame(1)
    answered(41, "fail", "enter-wait", "timed out waiting to confirm")
end

function vehicleEntry.changedPlayer()
    local action = assert(request())
    actualPlayer = nil
    frame(1)
    answered(41, "fail", "enter-wait", "survivor changed or died")
    assert(queue[1] == action)
end

function vehicleEntry.doesNotDisplaceAnEntry()
    local first = assert(request("0"))
    Stagehand.execute("42 enter-wait 1")
    answered(42, "fail", "enter-wait", "entry is already awaiting confirmation")
    frame(1)
    pending(41)
    assert(#queue == 1 and queue[1] == first, "the later waiter changed the first action")
    first:start()
    first:perform()
    frame(1)
    answered(41, "ok", "enter-wait", "car=476 seat=0")
    answered(42, "fail", "enter-wait", "entry is already awaiting confirmation")
end

function vehicleEntry.doesNotDisplaceDiscovery()
    Stagehand.execute("41 enter-wait 0")
    Stagehand.execute("42 enter-wait 1")
    answered(42, "fail", "enter-wait", "entry is already awaiting confirmation")
    frame(14999, 0, true)
    pending(41)
    frame(1, 0, true)
    answered(41, "fail", "enter-wait", "no vehicle within 8 tiles")
    carVisible = true
    Stagehand.execute("43 enter-wait 1")
    frame(1)
    local nextAction = assert(queue[1])
    nextAction:start()
    nextAction:perform()
    frame(1)
    answered(43, "ok", "enter-wait", "car=476 seat=1")
    answered(41, "fail", "enter-wait", "no vehicle within 8 tiles")
end
