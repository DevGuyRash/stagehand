-- stagehand's lab fixture, server side: the verbs that only the server can carry out in multiplayer, where it owns
-- body damage, stats, inventories, the world's objects, zombies and the clock. A single-player game owns all of that
-- itself, so they load there too (on its one client, as client0's verbs). Development only: never shipped.

if isClient() then return end

local S = Stagehand

-- The first living online player (after a death and respawn the list can still hold the dead one), player N, or one
-- exact living account. In single-player the unnamed lookup keeps using the local player N.
local function player(n, name)
    if not isServer() then
        local p = getSpecificPlayer(n or 0)
        if name and (not p or p:isDead() or p:getUsername() ~= name) then return nil end
        return p
    end
    local players = getOnlinePlayers()
    if not players then return nil end
    local alive, match = 0, nil
    for i = 0, players:size() - 1 do
        local p = players:get(i)
        if p and not p:isDead() then
            if name then
                if p:getUsername() == name then
                    if match then error("ambiguous live player") end
                    match = p
                end
            else
                if alive == (n or 0) then return p end
                alive = alive + 1
            end
        end
    end
    return match
end
S.player = player

local function need(p)
    if not p then error("no player") end
    return p
end

local function selectedPlayer(name)
    if name then return S.livePlayer(name) end
    return need(player())
end

S.register("check-account", function(_, rest)
    local role, username = rest:match("^(%S+) (.+)$")
    if not username or not isValidUserName(username) then error("invalid username") end
    if not getServerOptions():getBoolean("AllowNonAsciiUsername") and username:find("[^%z\1-\127]") then
        error("non-ASCII usernames are disabled on this server")
    end
    local roles = getRoles()
    for i = 0, roles:size() - 1 do
        local r = roles:get(i)
        if r:getName() == role and r:hasCapability(Capability.LoginOnServer) then return "ok" end
    end
    error("no login role named " .. role)
end, "check a login role and account name against this server")

S.register("players", function()
    local out = {}
    local function add(p)
        out[#out + 1] = string.format("%s@%.0f,%.0f,%d", p:getUsername(), p:getX(), p:getY(), math.floor(p:getZ()))
    end
    if isServer() then
        local players = getOnlinePlayers()
        for i = 0, (players and players:size() or 0) - 1 do add(players:get(i)) end
    else
        -- A single-player game's own players.
        for i = 0, getNumActivePlayers() - 1 do
            local p = getSpecificPlayer(i)
            if p then add(p) end
        end
    end
    return #out .. " " .. table.concat(out, " ")
end, "who is online and where")

-- Zombies ---------------------------------------------------------------------------------------

local speedSetters = {
    sprinter = function(z) z:doSprinter() end,
    fast = function(z) z:doFastShambler() end,
    shambler = function(z) z:doFakeShambler(3) end,
}

-- The health the engine gives a new zombie under the sandbox's toughness (IsoZombie.resetForReuse):
-- addZombiesInOutfit sets the health it is given, whatever the zombie came with.
local function zombieHealth()
    local toughness = SandboxVars.ZombieLore and SandboxVars.ZombieLore.Toughness or 2
    if toughness == 1 then return 3.5 + ZombRandFloat(0, 0.3) end
    if toughness == 3 then return 0.5 + ZombRandFloat(0, 0.3) end
    if toughness == 4 then return ZombRandFloat(0.5, 3.5) + ZombRandFloat(0, 0.3) end
    return 1.8 + ZombRandFloat(0, 0.3)
end

-- An open square at (x, y) or the nearest to it in the same room (outdoors: outdoors): a zombie made in a tree's or a
-- wall's square stands in it, and one meant for the far side of a wall must not be made on the near one.
local function openSquare(x, y, z)
    local target = getCell():getGridSquare(x, y, z)
    local room = target and target:getRoom()
    for r = 0, 4 do
        for dy = -r, r do
            for dx = -r, r do
                if math.max(math.abs(dx), math.abs(dy)) == r then
                    local sq = getCell():getGridSquare(x + dx, y + dy, z)
                    if sq and sq:isFree(false) and not sq:HasTree() and sq:getRoom() == room then return x + dx, y + dy end
                end
            end
        end
    end
    return x, y
end

-- spawn <dx> <dy> <count> [shambler|fast|sprinter|crawler] [spread] [dz]: zombies at an offset from the first player.
S.register("spawn", function(a)
    local p = need(player())
    local usage = "spawn <dx> <dy> <count> [kind] [spread] [dz]"
    local dx, dy, count = S.number(a, 1, nil, usage), S.number(a, 2, nil, usage), S.number(a, 3, 1, usage, true)
    local kind, spread, dz = a[4] or "shambler", S.number(a, 5, 0, usage), S.number(a, 6, 0, usage, true)
    local crawler = kind == "crawler"
    local floor = math.floor(p:getZ()) + dz
    local placed = 0
    for _ = 1, count do
        local x = math.floor(p:getX() + dx + (spread > 0 and ZombRandFloat(-spread, spread) or 0))
        local y = math.floor(p:getY() + dy + (spread > 0 and ZombRandFloat(-spread, spread) or 0))
        x, y = openSquare(x, y, floor)
        local list = addZombiesInOutfit(x, y, floor, 1, nil, 50, crawler, false, false, false, false, false, zombieHealth())
        for i = 0, (list and list:size() or 0) - 1 do
            local setter = speedSetters[kind]
            if setter then setter(list:get(i)) end
            placed = placed + 1
        end
    end
    S.event("spawn", { zombie = kind, placed = placed })
    return placed
end, "zombies at an offset from the first player")

-- clear [radius]: zombies within horizontal radius of the first living player; clear all: the resident list.
S.register("clear", function(a)
    local usage = "clear [radius|all]"
    if #a > 1 then error(usage) end
    local all = a[1] == "all"
    local p, radius
    if not all then
        radius = S.number(a, 1, 200, usage)
        -- Non-finite numbers do not subtract to zero; even an infinite radius is not an explicit all.
        if not (radius >= 0 and radius - radius == 0) then error(usage .. " (radius must be finite and nonnegative)") end
        p = player()
        if not p or p:isDead() then error("clear [radius] needs a living player; use clear all for every resident zombie") end
    end
    local list = getCell():getZombieList()
    local removed = 0
    for i = list:size() - 1, 0, -1 do
        local z = list:get(i)
        if all or IsoUtils.DistanceTo(z:getX(), z:getY(), p:getX(), p:getY()) <= radius then
            z:removeFromWorld()
            z:removeFromSquare()
            removed = removed + 1
        end
    end
    return removed
end, "remove zombies within a radius of the first living player, or all resident zombies with all")

-- The survivor's body and stats -------------------------------------------------------------------

S.register("heal", function()
    local p = need(player())
    local body = p:getBodyDamage()
    local parts = body:getBodyParts()
    for i = 0, parts:size() - 1 do parts:get(i):RestoreToFullHealth() end
    body:RestoreToFullHealth()
    p:getStats():set(CharacterStat.ENDURANCE, 1.0)
    return string.format("hp=%.1f", body:getOverallBodyHealth())
end, "heal the first player fully")

-- stat <NAME> [value] [--to account]: a server-owned character stat (HUNGER, THIRST, FATIGUE, ENDURANCE, ...).
S.register("stat", function(args, rest)
    local a, account = S.playerArgs(args, rest)
    local p = selectedPlayer(account)
    local name = tostring(a[1] or ""):upper()
    local stat = CharacterStat[name]
    if not stat then error("no CharacterStat " .. name) end
    local usage = "stat <NAME> [value]" .. (account and " [--to account]" or "")
    if account and a[3] then error(usage) end
    if a[2] then p:getStats():set(stat, S.number(a, 2, nil, usage)) end
    return name .. "=" .. tostring(p:getStats():get(stat))
end, "read or set a character stat")

-- injure <BodyPartType> <fracture|splint|deep|cut|scratch|glass|bandage> [value]: hurt the first player with the
-- game's own body-part setters (a deep wound comes bandaged and a cut stemmed, so neither bleeds the survivor out).
S.register("injure", function(a)
    local p = need(player())
    local part = p:getBodyDamage():getBodyPart(BodyPartType[a[1]])
    if not part then error("no BodyPartType " .. tostring(a[1])) end
    local k, v = a[2], a[3] and S.number(a, 3, nil, "injure <BodyPartType> <injury> [value]")
    if k == "fracture" then part:setFractureTime(v or 25)
    elseif k == "splint" then
        if part:getFractureTime() <= 0 then part:setFractureTime(25) end
        part:setSplintFactor(v or 3)
    elseif k == "deep" then part:setDeepWounded(true); part:setDeepWoundTime(v or 15); part:setBandaged(true, 5)
    elseif k == "cut" then part:setCut(true); part:setCutTime(v or 15); part:setBleeding(false)
    elseif k == "scratch" then part:setScratched(true, true); part:setScratchTime(v or 10); part:setBleeding(false)
    elseif k == "glass" then part:setHaveGlass(true)
    elseif k == "bandage" then part:setBandaged(true, v or 5)
    else error("no injury " .. tostring(k)) end
    return a[1] .. ":" .. k
end, "hurt a body part")

-- Items --------------------------------------------------------------------------------------------

-- give <fullType> [count] [condition] [--to account]: make items on the authority and send them to the client.
S.register("give", function(args, rest)
    local a, account = S.playerArgs(args, rest)
    local p = selectedPlayer(account)
    local usage = "give <fullType> [count] [condition]" .. (account and " [--to account]" or "")
    local count = S.number(a, 2, 1, usage, true)
    local condition = a[3] and S.number(a, 3, nil, usage, true)
    if account and (not a[1] or a[4] or count < 1) then error(usage) end
    local inv, itemId = p:getInventory(), nil
    for _ = 1, count do
        local item = instanceItem(a[1])
        if not item then error("no item " .. tostring(a[1])) end
        if condition then item:setCondition(condition) end
        inv:AddItem(item)
        if account and not inv:contains(item) then error("named player's inventory refused " .. a[1]) end
        sendAddItemToContainer(inv, item)
        if account and count == 1 then itemId = item:getID() end
    end
    if account then
        local fields = S.itemState(p, a[1])
        fields.item_id = itemId
        S.observation("given", p, fields)
    end
    return string.format("%s x%d weight=%.1f", a[1], count, p:getInventoryWeight())
end, "give items to the first player or an exact live account")

-- drop <fullType>: an item laid on the floor at the first player's feet, as the game lays one down.
S.register("drop", function(a)
    local p = need(player())
    local item = instanceItem(a[1])
    if not item then error("no item " .. tostring(a[1])) end
    p:getCurrentSquare():AddWorldInventoryItem(item, 0.5, 0.5, 0)
    return a[1] .. " dropped"
end, "lay an item at the first player's feet")

-- The world's objects --------------------------------------------------------------------------------

local function objectAt(x, y, z, test)
    local sq = getCell():getGridSquare(x, y, z)
    if not sq then return nil, nil end
    for i = 0, sq:getObjects():size() - 1 do
        local o = sq:getObjects():get(i)
        if test(o) then return o, sq end
    end
    return nil, sq
end

-- The square <x> <y> <z> a verb was given, as three whole numbers.
local function square(a, usage)
    return S.number(a, 1, nil, usage, true), S.number(a, 2, nil, usage, true), S.number(a, 3, nil, usage, true)
end

-- A read of one resident square on the authority. Never substitute a nearby square, stream chunks or move a survivor.
S.register("observe-square", function(a)
    local usage = "observe-square <x> <y> <z>"
    if #a ~= 3 then error(usage) end
    local x, y, z = square(a, usage)
    for _, coord in ipairs({ x, y, z }) do
        if coord < -2147483648 or coord > 2147483647 then error(usage .. " (expected Java int coordinates)") end
    end
    local cell = getCell()
    if not cell then error("world cell unavailable") end
    local sq = cell:getGridSquare(x, y, z)
    if not sq then error(string.format("square unavailable at %d,%d,%d", x, y, z)) end
    if sq:getX() ~= x or sq:getY() ~= y or sq:getZ() ~= z then error("engine returned a different square") end

    local movers = sq:getMovingObjects()
    local moving, zombies, animals, players = movers:size(), 0, 0, 0
    for i = 0, moving - 1 do
        local o = movers:get(i)
        if instanceof(o, "IsoZombie") then zombies = zombies + 1
        elseif instanceof(o, "IsoAnimal") then animals = animals + 1
        elseif instanceof(o, "IsoPlayer") then players = players + 1 end
    end
    return string.format("side=%s x=%d y=%d z=%d objects=%d moving=%d zombies=%d animals=%d players=%d",
        isServer() and "server" or "single-player", x, y, z, sq:getObjects():size(), moving, zombies, animals, players)
end, "read one already-resident tile on the world authority; unproved residency returns no counts")

-- One bounded coordinate sample, not a camera or a terrain census. A nil from the lookup stays unknown.
local minJavaInt, maxJavaInt = -2147483648, 2147483647

local function regionInt(word)
    if #word > 11 or not word:match("^[+-]?%d+$") then return nil end
    local n = tonumber(word)
    if n and n >= minJavaInt and n <= maxJavaInt then return n end
end

local function regionCount(n)
    return type(n) == "number" and n >= 0 and n <= maxJavaInt and n == math.floor(n)
end

local function regionTile(cell, x, y, z)
    local sq = cell:getGridSquare(x, y, z)
    if sq == nil then return "?" end
    if sq:getX() ~= x or sq:getY() ~= y or sq:getZ() ~= z then
        return nil, "square-coordinate-mismatch"
    end
    local objects, moving = sq:getObjects():size(), sq:getMovingObjects():size()
    if not (regionCount(objects) and regionCount(moving)) then return nil, "square-count-unavailable" end
    return string.format("%d:%d", objects, moving)
end

S.register("observe-region", function(a)
    local usage = "observe-region <x> <y> <z> <w> <h>"
    local clientOk, client = pcall(function() return isClient() end)
    if not clientOk or client ~= false then error("not-world-authority", 0) end
    local structured = #a == 6 and a[6] == "--structured"
    if #a ~= 5 and not structured then error(usage, 0) end
    local x, y, z, w, h = regionInt(a[1]), regionInt(a[2]), regionInt(a[3]), regionInt(a[4]), regionInt(a[5])
    if not (x and y and z and w and h and w >= 1 and w <= 8 and h >= 1 and h <= 8
        and x + w - 1 <= maxJavaInt and y + h - 1 <= maxJavaInt) then
        error(usage, 0)
    end

    local serverOk, server = pcall(function() return isServer() end)
    if not serverOk or type(server) ~= "boolean" then error("not-world-authority", 0) end
    local authority = server and "server" or "single-player"
    local ok, cell = pcall(function() return getCell() end)
    if not ok or not cell then error("world-cell-unavailable", 0) end

    local grid, observed = {}, 0
    for dy = 0, h - 1 do
        for dx = 0, w - 1 do
            local read, value, why = pcall(regionTile, cell, x + dx, y + dy, z)
            if not read then error("square-read-unavailable", 0) end
            if not value then error(why, 0) end
            grid[#grid + 1] = value
            if value ~= "?" then observed = observed + 1 end
        end
    end
    local unknown = #grid - observed
    local coverage = unknown == 0 and "complete" or (observed == 0 and "no-resident-tiles" or "partial")
    local rowMajor = table.concat(grid, ",")
    local result = string.format("v=1 authority=%s x=%d y=%d z=%d w=%d h=%d coverage=%s observed=%d unknown=%d grid=%s",
        authority, x, y, z, w, h, coverage, observed, unknown, rowMajor)
    if #result > 2048 or result:find("[^ -~]") then error("region-reply-unavailable", 0) end
    if structured then
        local fields = {
            v = 1, authority = authority, x = x, y = y, z = z, w = w, h = h,
            coverage = coverage, observed = observed, unknown = unknown, total = #grid, grid = rowMajor,
            scope_coverage = string.format("%s %d,%d,%d %dx%d %s %d/%d observed %d unknown",
                authority, x, y, z, w, h, coverage, observed, #grid, unknown),
        }
        -- Lack of coverage says nothing about the unobserved tiles. No aggregate zero verdict goes on that wire.
        if unknown == 0 then
            fields.all_sampled_lists_zero = true
            for _, value in ipairs(grid) do
                if value ~= "0:0" then
                    fields.all_sampled_lists_zero = false
                    break
                end
            end
        end
        -- The shared emitter binds the active command and reads one finite world-age header. Do not substitute a
        -- timestamp, player or zero when there is no finite game-time value available from the authority.
        if not pcall(S.observation, "region-readback", nil, fields) then
            error("region-observation-unavailable", 0)
        end
    end
    return result
end, "read up to 8x8 resident authority tiles; a missing tile is unknown; --structured also records a command observation")

local function isDoor(o) return instanceof(o, "IsoDoor") or (instanceof(o, "IsoThumpable") and o:isDoor()) end
local function isWindow(o) return instanceof(o, "IsoWindow") end

-- door <x> <y> <z> <open|shut|lock>: the door there opened, shut or shut and locked, by its own toggle and lock.
S.register("door", function(a)
    local x, y, z = square(a, "door <x> <y> <z> <open|shut|lock>")
    local d = objectAt(x, y, z, isDoor)
    if not d then error("no door") end
    local want = a[4] or "shut"
    if (want == "open") ~= d:IsOpen() then d:ToggleDoor(player()) end
    d:setLockedByKey(want == "lock")
    return "open=" .. tostring(d:IsOpen()) .. " locked=" .. tostring(d:isLockedByKey()) .. " health=" .. tostring(d:getHealth())
end, "open, shut or lock a door")

-- window <x> <y> <z> <open|shut>: the window there opened or shut.
S.register("window", function(a)
    local x, y, z = square(a, "window <x> <y> <z> <open|shut>")
    local w = objectAt(x, y, z, isWindow)
    if not w then error("no window") end
    if ((a[4] or "shut") == "open") ~= w:IsOpen() then w:ToggleWindow(player()) end
    return "open=" .. tostring(w:IsOpen()) .. " smashed=" .. tostring(w:isSmashed())
end, "open or shut a window")

-- rope <x> <y> <z> [off]: a sheet rope hung from the window there (opened first), or taken down.
S.register("rope", function(a)
    local x, y, z = square(a, "rope <x> <y> <z> [off]")
    local w = objectAt(x, y, z, isWindow)
    if not w then error("no window") end
    if a[4] == "off" then return "removed=" .. tostring(w:haveSheetRope() and w:removeSheetRope(player())) end
    if w:haveSheetRope() then return "already" end
    if not w:IsOpen() and not w:isSmashed() then w:ToggleWindow(player()) end
    return "added=" .. tostring(w:addSheetRope(player(), "SheetRope"))
end, "hang or take down a sheet rope")

-- alarm <x> <y> <z>: the alarm of the building there goes off, as when an alarmed house is broken into.
S.register("alarm", function(a)
    local sq = getCell():getGridSquare(square(a, "alarm <x> <y> <z>"))
    local room = sq and sq:getRoom()
    if not room then error("no room") end
    local def = room:getRoomDef()
    def:getBuilding():setAlarmed(true)
    getAmbientStreamManager():doAlarm(def)
    return "rang in " .. tostring(def:getName())
end, "set off a building's alarm")

-- car <dx> <dy> [door|window] [seat] [script]: a vehicle (by default Base.CarNormal) the first player's offset away,
-- facing east, repaired, its engine off; with `door` the door of `seat` (0 the driver's, 1 the front passenger's: the
-- default) left open, with `window` that door's window broken. The vehicles the lab made before are taken away first.
S.cars = S.cars or {}
local function removeCars()
    for _, old in ipairs(S.cars) do pcall(function() old:permanentlyRemove() end) end
    S.cars = {}
end
S.register("car", function(a)
    local p = need(player())
    removeCars()
    local dx, dy = tonumber(a[1]), tonumber(a[2])
    if not (dx and dy) then error("car <dx> <dy> [door|window] [seat] [script]") end
    local sq = getCell():getGridSquare(math.floor(p:getX() + dx), math.floor(p:getY() + dy), 0)
    if not sq then error("no square") end
    local car = addVehicleDebug(a[5] or "Base.CarNormal", IsoDirections.E, nil, sq)
    if not car then error("no vehicle " .. tostring(a[5] or "Base.CarNormal")) end
    S.cars[1] = car
    car:repair()
    local door = car:getPassengerDoor(S.number(a, 4, 1, "car <dx> <dy> [door|window] [seat] [script]", true))
    if a[3] == "door" and door then
        door:getDoor():setOpen(true)
        car:transmitPartDoor(door)
    elseif a[3] == "window" and door and door:findWindow() then
        door:findWindow():damage(10000)
    end
    return "car " .. tostring(car:getId()) .. " at " .. sq:getX() .. "," .. sq:getY()
end, "a vehicle beside the first player")

S.register("uncar", function()
    removeCars()
    return "no cars"
end, "take the lab's vehicles away")

-- The clock and the world's rules ------------------------------------------------------------------

-- hour <0-24>: the time of day.
S.register("hour", function(a)
    local h = tonumber(a[1])
    if not h or h < 0 or h >= 24 then error("hour <0-24>") end
    getGameTime():setTimeOfDay(h)
    return string.format("hour=%.3f", getGameTime():getTimeOfDay())
end, "set the time of day")

-- sandbox <Option> [value]: read or set one of the sandbox's options (SandboxOptions, e.g. DayLength, Zombies).
S.register("sandbox", function(a)
    local option = SandboxOptions.instance:getOptionByName(a[1] or "")
    if not option then error("no sandbox option " .. tostring(a[1])) end
    if a[2] then
        local v
        if a[2] == "true" then
            v = true
        elseif a[2] == "false" then
            v = false
        else
            v = tonumber(a[2])
            if v == nil then v = a[2] end
        end
        option:setValue(v)
        SandboxOptions.instance:applySettings()
    end
    local ok, value = pcall(function() return option:asConfigOption():getValueAsString() end)
    return a[1] .. "=" .. (ok and tostring(value) or "?")
end, "read or set a sandbox option")

S.say("SERVER-VERBS")

-- A dedicated server normally streams only near connections. Renew one area on its own simulation thread.
if isServer() and StagehandDirector then
    local focus, pending
    local actors = {}

    local function empty()
        assert(getOnlinePlayers():size() == 0, "director requires an empty server")
        assert(not pending, "another director command is pending")
    end

    local function location(args, i)
        local function coord(index)
            local n = S.number(args, index, nil, "expected x y z", true)
            assert(math.abs(n) <= 2147483647, "invalid coordinate")
            return n
        end
        local x, y, z = coord(i), coord(i + 1), coord(i + 2)
        assert(z >= -32 and z <= 31, "invalid floor")
        return { x = x, y = y, z = z }
    end

    local function square(at)
        return getCell():getGridSquare(at.x, at.y, at.z)
    end

    local function waitFor(verb, at, name, old)
        pending = { seq = S.current, verb = verb, at = at, name = name, old = old, untilMs = S.wallMs() + 45000 }
        return S.LATER
    end

    S.register("focus", function(a)
        empty()
        assert(#a == 3, "focus x y z")
        local at = location(a, 1)
        StagehandDirector.reset()
        focus = at
        actors = {}
        return waitFor("focus", focus)
    end, "stream a server area and wait for the requested tile")

    local types = { zombie = "IsoZombie", animal = "IsoAnimal", survivor = "IsoPlayer" }

    local function place(actor, kind, sq)
        local x, y, z = sq:getX() + 0.5, sq:getY() + 0.5, sq:getZ()
        if kind == "survivor" then StagehandDirector.position(actor, x, y, z) end
        actor:setX(x)
        actor:setY(y)
        actor:setZ(z)
        actor:setLastX(x)
        actor:setLastY(y)
        actor:setLastZ(z)
        actor:setCurrent(sq)
        actor:setMovingSquareNow()
    end

    S.register("cast", function(a)
        empty()
        assert(focus, "focus an area first")
        local name, kind = a[1], a[2]
        assert(name and types[kind] and #a == (kind == "animal" and 7 or 5),
            "cast name zombie|survivor|animal x y z [species breed]")
        assert(not actors[name], "name already in use")
        local at = location(a, 3)
        local sq = assert(square(at), "square unavailable")
        assert(sq:isFree(false), "blocked destination")
        local actor
        if kind == "zombie" then
            local list = addZombiesInOutfit(at.x, at.y, at.z, 1, nil, 50)
            assert(list and list:size() == 1, "zombie not created")
            actor = list:get(0)
        elseif kind == "animal" then
            local def = assert(AnimalDefinitions.getDef(a[6]), "unknown species")
            local breed = assert(def:getBreedByName(a[7]), "unknown breed")
            actor = assert(addAnimal(getCell(), at.x, at.y, at.z, a[6], breed, false), "animal not created")
            actor:addToWorld()
        else
            local desc = SurvivorFactory.CreateSurvivor(SurvivorType.Neutral, false)
            actor = StagehandDirector.survivor(getCell(), desc, at.x, at.y, at.z)
            place(actor, kind, sq)
        end
        assert(instanceof(actor, types[kind]), "wrong actor type")
        actors[name] = { actor = actor, kind = kind }
        return waitFor("cast", at, name)
    end, "create a named native actor on a resident square")

    S.register("direct", function(a)
        empty()
        assert(#a == 4, "direct name x y z")
        local record = assert(actors[a[1]], "unknown actor")
        local actor = record.actor
        local at = location(a, 2)
        local sq = assert(square(at), "square unavailable")
        local old = assert(actor:getCurrentSquare(), "actor unavailable")
        assert(old ~= sq and old:getMovingObjects():contains(actor) and not actor:isDead(), "no live move")
        assert(sq:isFree(false), "blocked destination")
        place(actor, record.kind, sq)
        return waitFor("direct", at, a[1], old)
    end, "relocate a named actor and verify both squares")

    local function verify(r)
        local sq = square(r.at)
        if not sq then return end
        local fields = { x = sq:getX(), y = sq:getY(), z = sq:getZ(), objects = sq:getObjects():size() }
        assert(fields.x == r.at.x and fields.y == r.at.y and fields.z == r.at.z, "wrong square")
        if r.name then
            local record = actors[r.name]
            local actor = record.actor
            if record.kind == "survivor" then
                assert(not instanceof(actor, "IsoAnimal") and actor:isNpc() and actor:getOnlineID() == -1,
                    "expected an unconnected human NPC")
                if not StagehandDirector.resident(getCell(), actor) then return end
            end
            if actor:isDead() or actor:getCurrentSquare() ~= sq or not sq:getMovingObjects():contains(actor)
                or math.floor(actor:getX()) ~= fields.x or math.floor(actor:getY()) ~= fields.y
                or math.floor(actor:getZ()) ~= fields.z or (r.old and r.old:getMovingObjects():contains(actor)) then
                return
            end
            fields.name, fields.species = r.name, record.kind
        end
        S.observation("director-state", nil, fields, r.seq)
        return string.format("%s %d,%d,%d", r.name or "focus", fields.x, fields.y, fields.z)
    end

    Events.OnTick.Add(function()
        if not focus then return end
        local r = pending
        local ok, result = pcall(function()
            assert(getOnlinePlayers():size() == 0, "server no longer empty")
            StagehandDirector.focus(focus.x, focus.y)
            if not r then return end
            if S.wallMs() >= r.untilMs then error("director state unconfirmed") end
            r.ticks = (r.ticks or 0) + 1
            if r.ticks < 2 or (r.ticks == 2 and r.name and actors[r.name].kind == "survivor") then return end
            return verify(r)
        end)
        if not ok then
            focus, actors = nil, {}
            StagehandDirector.reset()
        end
        if r and (not ok or result) then
            pending = nil
            S.answer(r.seq, ok, r.verb, result)
        elseif not ok then
            S.event("director-error", { reason = result })
        end
    end)
end
