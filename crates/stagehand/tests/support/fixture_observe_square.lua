-- Contract tests only. No real chunks, characters or engine timing are simulated here.
local role = "server"
local reads, asksForPlayer, replies = 0, 0, {}
local selected, world = nil, nil
local sequence = 0
Events = { OnTick = { Add = function() end } }
function isClient() return role == "mp-client" end
function isServer() return role == "server" end
function getOnlinePlayers() asksForPlayer = asksForPlayer + 1; error("unexpected roster lookup") end
function getSpecificPlayer() asksForPlayer = asksForPlayer + 1; error("unexpected survivor lookup") end
function getCell() return world end
function instanceof(o, name) return o == name end
function print(line)
    local id, status, verb, detail = line:match("^%[STAGEHAND%] ACK (%d+) (%S+) (%S+) (.*)$")
    if id then replies[tonumber(id)] = { status = status, verb = verb, detail = detail } end
end
local function list(entries)
    return { size = function() return #entries end, get = function(_, i) return entries[i + 1] end }
end
local function square(x, y, z, objects, movers)
    return {
        getX = function() return x end, getY = function() return y end, getZ = function() return z end,
        getObjects = function() return list(objects) end, getMovingObjects = function() return list(movers) end,
    }
end
local function installCell()
    world = { getGridSquare = function(_, x, y, z)
        reads = reads + 1
        assert(x == 101 and y == 203 and z == -1, "the requested square was not the one read")
        return selected
    end }
end
local function run(args, status, detail, exact)
    sequence = sequence + 1
    Stagehand.execute(sequence .. " observe-square " .. args)
    local ack = assert(replies[sequence], "no acknowledgement")
    assert(ack.status == status and ack.verb == "observe-square", ack.status .. ": " .. ack.detail)
    assert(exact and ack.detail == detail or not exact and ack.detail:find(detail, 1, true), ack.detail)
    assert(asksForPlayer == 0, "the observation asked for a player")
end
local function expected(side, objects, total, zombies, animals, players)
    return ("side=%s x=101 y=203 z=-1 objects=%d moving=%d zombies=%d animals=%d players=%d")
        :format(side, objects, total, zombies, animals, players)
end
sceneObserver = {}
function sceneObserver.mode(value) role = value end
function sceneObserver.loaded()
    installCell()
    selected = square(101,203,-1,{"floor","sink"},{"IsoZombie","IsoAnimal","IsoPlayer","IsoZombie","other"})
    run("101 203 -1","ok",expected("server",2,5,2,1,1),true)
    selected = square(101,203,-1,{},{})
    run("101 203 -1","ok",expected("server",0,0,0,0,0),true)
    assert(reads == 2, "one native square lookup per call, never a cached count")
end
function sceneObserver.missing()
    installCell()
    run("101 203 -1","fail","square unavailable",false)
    assert(reads == 1)
    world = nil
    run("101 203 -1","fail","world cell unavailable",false)
end
function sceneObserver.wrongSquare()
    installCell()
    selected = square(102,203,-1,{},{})
    run("101 203 -1","fail","returned a different square",false)
    assert(reads == 1)
end
function sceneObserver.invalid()
    installCell()
    for _,args in ipairs({"", "101 203", "1.5 2 0", "0 1 0 extra", "1e309 42 0", "-2147483649 1 0",
        "42 2147483648 0", "42 1 2147483648"}) do
        run(args,"fail","observe-square",false)
    end
    assert(reads == 0, "malformed requests must not query the engine")
end
function sceneObserver.mpClient()
    assert(Stagehand.verbs["observe-square"] == nil, "MP clients do not own authoritative squares")
end
function sceneObserver.singlePlayer()
    installCell()
    selected = square(101,203,-1,{},{"IsoAnimal"})
    run("101 203 -1","ok",expected("single-player",0,1,0,1,0),true)
end
