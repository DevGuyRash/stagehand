-- Narrow command contract tests; doubles have no chunks, characters, renderer, or engine timing.
local role, world = "server", nil
local acquired, forbiddenCalls, registered, seq = 0, 0, 0, 0
local lookups, replies, observations = {}, {}, {}

local function forbidden()
    forbiddenCalls = forbiddenCalls + 1
    error("unexpected read outside the two size accessors or world coordinate getter")
end

Events = { OnTick = { Add = function() registered = registered + 1 end } }
function isServer() return role == "server" end
function isClient() return role == "mp-client" end
function getCell() acquired = acquired + 1; return world end
getPlayer, getSpecificPlayer, getNumActivePlayers, getOnlinePlayers = forbidden, forbidden, forbidden, forbidden
getWorld, getWorldStreamer, getCamera = forbidden, forbidden, forbidden
function print(line)
    if seq == 0 and (line == "[STAGEHAND] LOADED server" or line == "[STAGEHAND] LOADED client"
        or line == "[STAGEHAND] SERVER-VERBS") then return end
    local observed = line:match("^%[STAGEHAND%] OBS (%d+) ")
    if observed then
        local id = tonumber(observed)
        assert(not replies[id] and not observations[id], "duplicate or late observation")
        observations[id] = line
        return
    end
    local id, status, verb, detail = line:match("^%[STAGEHAND%] ACK (%d+) (%S+) (%S+) (.*)$")
    assert(id, "only an ACK is expected, not an event or a background update")
    assert(replies[tonumber(id)] == nil, "duplicate ACK")
    replies[tonumber(id)] = { status = status, verb = verb, detail = detail }
end

local function installCell(lookup)
    world = {
        getGridSquare = function(_, x, y, z)
            lookups[#lookups + 1] = {x, y, z}
            return lookup(x, y, z)
        end,
        getChunk = forbidden,
        getOrCreateGridSquare = forbidden,
        createNewGridSquare = forbidden,
        loadChunk = forbidden,
    }
end

local function square(x, y, z, objects, moving)
    return {
        getX = function() return x end,
        getY = function() return y end,
        getZ = function() return z end,
        getObjects = function() return {size = function() return objects end, get = forbidden} end,
        getMovingObjects = function() return {size = function() return moving end, get = forbidden} end,
        getID = forbidden,
        addObject = forbidden,
    }
end

local function ack(args, status, detail, structured)
    seq = seq + 1
    Stagehand.execute(seq .. " observe-region " .. args)
    local r = assert(replies[seq], "no acknowledgement")
    assert(r.verb == "observe-region" and r.status == status, r.status .. ": " .. r.detail)
    assert(r.detail == detail, r.detail)
    assert((observations[seq] ~= nil) == (structured == true), "unexpected observation presence")
    assert(#r.detail <= 2048 and not r.detail:find("[^ -~]"), "bad wire bound")
    assert(forbiddenCalls == 0, "nonresident lookup, actor read, or mutation")
    assert(registered == 2, "region command must not add a background hook")
    return r
end

local function expectGrid(authority, coords, coverage, observed, unknown, values)
    return "v=1 authority=" .. authority .. " " .. coords .. " coverage=" .. coverage
        .. " observed=" .. observed .. " unknown=" .. unknown .. " grid=" .. values
end

local function lookupAt(i, x, y, z)
    local p = assert(lookups[i], "missing lookup")
    assert(p[1] == x and p[2] == y and p[3] == z, "wrong coordinate or order")
end

region = {}
function region.mode(value) role = value end

function region.mixed()
    installCell(function(x, y, z)
        if x == 101 and y == 203 then return square(x, y, z, 0, 0) end
        if x == 101 and y == 204 then return square(x, y, z, 4, 1) end
    end)
    local got = expectGrid("server", "x=101 y=203 z=-1 w=2 h=2", "partial", 2, 2, "0:0,?,4:1,?")
    ack("101 203 -1 2 2", "ok", got)
    assert(acquired == 1 and #lookups == 4)
    lookupAt(1, 101, 203, -1)
    lookupAt(2, 102, 203, -1)
    lookupAt(3, 101, 204, -1)
    lookupAt(4, 102, 204, -1)
end

function region.unknown()
    installCell(function() return nil end)
    ack("0 0 0 1 2", "ok", expectGrid("server", "x=0 y=0 z=0 w=1 h=2", "no-resident-tiles", 0, 2, "?,?"))
    world = nil
    ack("0 0 0 1 2", "fail", "world-cell-unavailable")
    assert(acquired == 2 and #lookups == 2, "nil cell must not reach square lookup")
end

function region.maximum()
    installCell(function(x, y, z) return square(x, y, z, 2147483647, 2147483647) end)
    local all = {}
    for i = 1, 64 do all[i] = "2147483647:2147483647" end
    local got = expectGrid("server", "x=2147483640 y=2147483640 z=-2147483648 w=8 h=8", "complete", 64, 0,
        table.concat(all, ","))
    ack("2147483640 2147483640 -2147483648 8 8", "ok", got)
    assert(acquired == 1 and #lookups == 64)
    lookupAt(1, 2147483640, 2147483640, -2147483648)
    lookupAt(64, 2147483647, 2147483647, -2147483648)
    ack("-2147483648 -2147483648 2147483647 1 1", "ok",
        expectGrid("server", "x=-2147483648 y=-2147483648 z=2147483647 w=1 h=1",
            "complete", 1, 0, "2147483647:2147483647"))
    lookupAt(65, -2147483648, -2147483648, 2147483647)
    assert(acquired == 2 and #lookups == 65)
end

function region.invalid()
    installCell(forbidden)
    for _, args in ipairs({
        "", "1 2 3 4", "1 2 3 4 5 extra", "1 2 3 0 1", "1 2 3 1 -1", "1 2 3 9 1", "1 2 3 1 9",
        "1 2 3 0.5 1", "1.0 2 3 1 1", "1e309 2 3 1 1", "0x10 2 3 1 1",
        "-2147483649 0 0 1 1", "2147483648 0 0 1 1", "0 2147483648 0 1 1", "0 0 2147483648 1 1",
        "2147483647 0 0 2 1", "0 2147483647 0 1 2", "000000000001 0 0 1 1",
    }) do
        ack(args, "fail", "observe-region <x> <y> <z> <w> <h>")
    end
    assert(acquired == 0 and #lookups == 0, "invalid input touched engine")
end

function region.malformed()
    local function failureLookup(fn, expected)
        installCell(function(x,y,z)
            if x == 0 then return square(x,y,z,1,2) end
            if x == 1 then return fn(x,y,z) end
            return forbidden()
        end)
        ack("0 0 0 3 1", "fail", expected)
    end
    failureLookup(function(x,y,z) return square(x+1,y,z,0,0) end, "square-coordinate-mismatch")
    failureLookup(function(x,y,z) return square(x,y,z+1,0,0) end, "square-coordinate-mismatch")
    failureLookup(function() error("opaque details must not escape") end, "square-read-unavailable")
    failureLookup(function(x,y,z)
        local s = square(x,y,z,0,0)
        s.getObjects = function() return nil end
        return s
    end, "square-read-unavailable")
    for _, count in ipairs({false, -1, 0.5, 2147483648, math.huge, "1"}) do
        failureLookup(function(x,y,z) return square(x,y,z,count,0) end, "square-count-unavailable")
        failureLookup(function(x,y,z) return square(x,y,z,0,count) end, "square-count-unavailable")
    end
    failureLookup(function(x,y,z) return square(x,y,z,nil,0) end, "square-count-unavailable")
    -- 17 bad requests with exactly one readable square before the bad reply. No third lookup or grid leak.
    assert(acquired == 17 and #lookups == 34)
end

function region.replay()
    local current = 0
    installCell(function(x,y,z) return square(x,y,z,current,0) end)
    seq = 1
    ack("1 2 3 1 1", "ok", expectGrid("server", "x=1 y=2 z=3 w=1 h=1", "complete", 1, 0, "0:0"))
    current = 2
    Stagehand.execute("2 observe-region 1 2 3 1 1")
    Stagehand.execute("1 observe-region 1 2 3 1 1")
    assert(acquired == 1 and #lookups == 1 and replies[1] == nil)
    ack("1 2 3 1 1", "ok", expectGrid("server", "x=1 y=2 z=3 w=1 h=1", "complete", 1, 0, "2:0"))
    assert(acquired == 2 and #lookups == 2)
end

function region.solo()
    installCell(function(x,y,z) return square(x,y,z,0,3) end)
    ack("1 2 3 1 1", "ok", expectGrid("single-player", "x=1 y=2 z=3 w=1 h=1", "complete", 1, 0, "0:3"))
    assert(acquired == 1 and #lookups == 1)
end

function region.mpClient()
    assert(Stagehand.verbs["observe-region"] == nil, "multiplayer clients are not the world authority")
    assert(acquired == 0 and #lookups == 0)
end

function region.changedAuthority()
    installCell(forbidden)
    role = "mp-client"
    ack("1 2 3 1 1", "fail", "not-world-authority")
    assert(acquired == 0 and #lookups == 0)
end

function region.unprovedAuthority()
    installCell(forbidden)
    local client, server = isClient, isServer
    local function refuses()
        ack("1 2 3 1 1", "fail", "not-world-authority")
    end
    local bad = {
        function() return nil end,
        function() return 0 end,
        function() return "false" end,
        function() error("opaque role lookup detail") end,
    }
    for _, roleCheck in ipairs(bad) do
        isClient, isServer = roleCheck, server
        refuses()
        isClient, isServer = client, roleCheck
        refuses()
    end
    isClient, isServer = nil, server
    refuses()
    isClient, isServer = client, nil
    refuses()
    isClient, isServer = client, server
    assert(acquired == 0 and #lookups == 0)
end


function region.structured()
    local clocks, ages = 0, 0
    function getGameTime()
        clocks = clocks + 1
        return { getWorldAgeHours = function() ages = ages + 1; return 12.25 end }
    end
    local mode = "partial"
    installCell(function(x, y, z)
        if mode == "unknown" then return nil end
        if mode == "partial" then
            if x == 101 and y == 203 then return square(x, y, z, 0, 0) end
            if x == 101 and y == 204 then return square(x, y, z, 4, 1) end
            return nil
        end
        return square(x, y, z, 0, (mode == "occupied" and x == 102 and y == 204) and 1 or 0)
    end)
    local coords, args = "x=101 y=203 z=-1 w=2 h=2", "101 203 -1 2 2"
    local mixed = expectGrid("server", coords, "partial", 2, 2, "0:0,?,4:1,?")
    ack(args, "ok", mixed)
    assert(clocks == 0 and ages == 0, "legacy mode must not require the world header")
    ack(args .. " --structured", "ok", mixed, true)
    local partial = observations[seq]
    mode = "complete"
    local zeroes = expectGrid("server", coords, "complete", 4, 0, "0:0,0:0,0:0,0:0")
    ack(args .. " --structured", "ok", zeroes, true)
    local complete = observations[seq]
    mode = "occupied"
    ack(args .. " --structured", "ok", expectGrid("server", coords, "complete", 4, 0, "0:0,0:0,0:0,0:1"), true)
    local nonzero = observations[seq]
    mode = "unknown"
    ack(args .. " --structured", "ok", expectGrid("server", coords, "no-resident-tiles", 0, 4, "?,?,?,?"), true)
    local unknown = observations[seq]
    assert(clocks == 4 and ages == 4, "one world-age read per structured observation")
    assert(acquired == 5 and #lookups == 20, "no second region pass or extra world access")
    lookupAt(5, 101, 203, -1)
    lookupAt(6, 102, 203, -1)
    lookupAt(7, 101, 204, -1)
    lookupAt(8, 102, 204, -1)
    return partial, complete, nonzero, unknown
end

function region.structuredNoHeader()
    installCell(function(x, y, z) return square(x, y, z, 0, 0) end)
    local missing = {
        function() return nil end,
        function() error("opaque clock failure") end,
        function() return {} end,
        function() return { getWorldAgeHours = function() return nil end } end,
        function() return { getWorldAgeHours = function() return "12.25" end } end,
        function() return { getWorldAgeHours = function() return 0 / 0 end } end,
        function() return { getWorldAgeHours = function() return math.huge end } end,
        function() return { getWorldAgeHours = function() return -math.huge end } end,
    }
    for _, clock in ipairs(missing) do
        getGameTime = clock
        ack("101 203 -1 1 1 --structured", "fail", "region-observation-unavailable")
    end
    getGameTime = nil
    ack("101 203 -1 1 1 --structured", "fail", "region-observation-unavailable")
    ack("101 203 -1 1 1", "ok",
        expectGrid("server", "x=101 y=203 z=-1 w=1 h=1", "complete", 1, 0, "0:0"))
end
