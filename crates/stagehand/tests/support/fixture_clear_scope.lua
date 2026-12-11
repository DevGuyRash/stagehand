-- Only the native boundaries are controlled; command dispatch and the clear verb are Stagehand's real fixtures.
local role, online = "server", {}
local localPlayer
local worldReads, playerReads, distances, worldRemovals, squareRemovals = 0, 0, 0, 0, 0
local live, replies = {}, {}
local sequence = 0
Events = { OnTick = { Add = function() end } }
function isServer() return role == "server" end
function isClient() return role == "mp-client" end

local function list(entries)
    return { size = function() return #entries end, get = function(_, i) return entries[i + 1] end }
end
function getOnlinePlayers()
    assert(role == "server", "non-server queried the roster")
    playerReads = playerReads + 1
    return list(online)
end
function getSpecificPlayer(i)
    assert(role == "single-player" and i == 0, "queried the wrong local player")
    playerReads = playerReads + 1
    return localPlayer
end
function getCell()
    worldReads = worldReads + 1
    return { getZombieList = function() return list(live) end }
end
IsoUtils = { DistanceTo = function(x1, y1, x2, y2)
    distances = distances + 1
    return math.sqrt((x1 - x2)^2 + (y1 - y2)^2)
end }
function print(line)
    local id, status, verb, detail = line:match("^%[STAGEHAND%] ACK (%d+) (%S+) (%S+) (.*)$")
    if id then replies[tonumber(id)] = { status = status, verb = verb, detail = detail } end
end

local function survivor(x, y, dead)
    return {
        getX = function() return x end,
        getY = function() return y end,
        isDead = function() return dead or false end,
        getZ = function() error("legacy clear measures horizontal distance only") end,
    }
end

local function zombie(name, x, y, z)
    local o = {
        name = name,
        getX = function() return x end,
        getY = function() return y end,
        getZ = function() return z end,
    }
    function o:removeFromWorld()
        assert(not o.worldRemoved, name .. " removed from world twice")
        worldRemovals = worldRemovals + 1
        o.worldRemoved = true
        for i, item in ipairs(live) do
            if item == o then table.remove(live, i); return end
        end
        error(name .. " was not resident")
    end
    function o:removeFromSquare()
        assert(o.worldRemoved and not o.squareRemoved, "wrong removal order for " .. name)
        squareRemovals = squareRemovals + 1
        o.squareRemoved = true
    end
    table.insert(live, o)
    return o
end

local function run(args)
    sequence = sequence + 1
    Stagehand.execute(sequence .. " clear" .. (args and (" " .. args) or ""))
    local ack = assert(replies[sequence], "no clear acknowledgement")
    assert(ack.verb == "clear", "wrong acknowledged verb")
    return ack
end
local function expectAck(ack, status, detail)
    local matches = (status == "ok" and ack.detail == detail) or (status == "fail" and ack.detail:find(detail, 1, true))
    assert(ack.status == status and matches, ("expected %s %s; got %s %s (world removed=%d, from square=%d)")
        :format(status, detail, ack.status, ack.detail, worldRemovals, squareRemovals))
end
local function removed(...)
    for _, o in ipairs({ ... }) do assert(o.worldRemoved and o.squareRemoved, o.name .. " should be removed") end
end
local function kept(...)
    for _, o in ipairs({ ... }) do assert(not o.worldRemoved and not o.squareRemoved, o.name .. " should remain") end
end

clearScope = {}

function clearScope.noPlayer()
    local a, b = zombie("far west", 101, 202, 0), zombie("far east", 4000, 5300, 1)
    expectAck(run("1"), "fail", "needs a living player")
    kept(a, b)
    assert(worldReads == 0 and distances == 0 and worldRemovals == 0 and squareRemovals == 0)
end

function clearScope.deadOnly()
    online = { survivor(100, 100, true) }
    local a, b = zombie("near dead player", 101, 100, 0), zombie("far", 501, 500, 0)
    expectAck(run(), "fail", "needs a living player")
    kept(a, b)
    assert(worldReads == 0 and distances == 0 and worldRemovals == 0 and squareRemovals == 0)
end

function clearScope.radius()
    online = { survivor(500, 500, true), survivor(100, 100), survivor(400, 400) }
    local edge = zombie("exact Euclidean boundary, different floor", 103, 104, -1)
    local inside = zombie("inside", 100, 103, 0)
    local diagonal = zombie("outside the circle, inside the bounding box", 104, 104, 0)
    local other = zombie("next to the second living player", 401, 400, 2)
    expectAck(run("5"), "ok", "2")
    removed(edge, inside)
    kept(diagonal, other)
    assert(#live == 2 and distances == 4)
end

function clearScope.defaultRadius()
    online = { survivor(100, 100) }
    local a, b = zombie("exactly 200 away", 220, 260, 0), zombie("outside the default", 221, 260, 0)
    expectAck(run(), "ok", "1")
    removed(a)
    kept(b)
end

function clearScope.fractionalAndZero()
    role = "single-player"
    localPlayer = survivor(100, 100)
    local a = zombie("inside the quarter-tile boundary", 100.125, 100, 0)
    local b = zombie("outside the quarter-tile boundary", 100.5, 100, 0)
    expectAck(run("0.25"), "ok", "1")
    removed(a)
    kept(b)
    local c = zombie("exact anchor position", 100, 100, -1)
    expectAck(run("0"), "ok", "1")
    removed(c)
    kept(b)
    assert(playerReads == 2)
end

function clearScope.explicitAll()
    local a, b = zombie("far west", 101, 202, -1), zombie("far east", 4000, 5300, 2)
    expectAck(run("all"), "ok", "2")
    removed(a, b)
    assert(#live == 0 and playerReads == 0 and distances == 0, "all did not act directly on the resident list")
end

function clearScope.malformed()
    online = { survivor(100, 100) }
    local a = zombie("near", 100, 100, 0)
    for _, args in ipairs({ "3 extra", "all 1", "-1", "1e309", "NaN", "not-a-number" }) do
        expectAck(run(args), "fail", "clear")
    end
    kept(a)
    assert(worldReads == 0 and playerReads == 0 and distances == 0 and worldRemovals == 0 and squareRemovals == 0)
end

function clearScope.deadSolo()
    role = "single-player"
    localPlayer = survivor(100, 100, true)
    local a = zombie("next to the dead solo character", 101, 100, 0)
    expectAck(run("2"), "fail", "needs a living player")
    kept(a)
    assert(worldReads == 0 and distances == 0 and worldRemovals == 0 and squareRemovals == 0)
end
