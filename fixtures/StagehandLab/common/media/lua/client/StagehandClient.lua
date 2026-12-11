-- stagehand's lab fixture, client side: joins the lab's loopback server, makes a character through the screens' own
-- handlers, says READY, and adds the verbs only a client can carry out (its own survivor's actions).
-- Development only: never shipped.

local S = Stagehand

local function player() return getSpecificPlayer(0) end
S.player = player

-- Joining and making a character -------------------------------------------------------------

-- ChatManager.init caches the raw username after OnGameTimeLoaded and again during network setup.
local function setAccount(p)
    local account = getClientUsername()
    if p and account and account ~= "" then p:setUsername(account) end
end

Events.OnGameTimeLoaded.Add(function() setAccount(getPlayer()) end)
Events.OnCreatePlayer.Add(function(index, p)
    if index == 0 then setAccount(p) end
end)

local connecting = false
Events.OnMainMenuEnter.Add(function()
    if connecting then return end
    local lines = S.readLines("stagehand-connect.txt")
    if not lines or #lines < 4 then return end
    connecting = true
    S.say("CONNECTING", lines[1], lines[2])
    ConnectToServer.instance:connect(MainScreen.instance.bottomPanel, "", lines[3], lines[4], lines[1], lines[1],
        lines[2], "", false, true, 1)
end)

-- A single-player session: the lab's world, started from the main menu the way the menu's own quick start does, with
-- the mods this game was started with (the lab's "default" list, as the menu's own Solo path makes them the game's),
-- the session's sandbox read the way the game's own server reads its file (older versions migrated), the session's
-- seed, a new survivor with no traits, and the player put on the session's start square (the world reads
-- selectedDebugScenario.startLoc as it places the player). A start that fails says SOLO-FAILED, which ends the session.
local starting = false
local function startSolo(lines)
    local map, x, y, z, seed = lines[1], tonumber(lines[2]), tonumber(lines[3]), tonumber(lines[4]), lines[5]
    if not (x and y and z) then error("stagehand-solo.txt holds no start square") end
    local defaultMods = ActiveMods.getById("default")
    ActiveMods.getById("currentGame"):copyFrom(defaultMods)
    if ActiveMods.requiresResetLua(defaultMods) then
        -- The Lua loaded is not these mods': the game reloads it for them (after this event, through its own deferred
        -- reset) and the fixture starts again from the menu. Once only: a second mismatch is a failure, not a loop.
        if S.readLines("stagehand-solo-reloaded.txt") then error("the session's mods still differ from the loaded Lua after one reload") end
        local marker = getFileWriter("stagehand-solo-reloaded.txt", true, false)
        marker:write("reloaded\n")
        marker:close()
        S.say("SOLO reloading Lua for the session's mods")
        getCore():DelayResetLua("default", "modsChanged")
        return
    end
    local options = getSandboxOptions()
    options:resetToDefault()
    if not options:loadServerLuaFile("stagehand") then error("the session's sandbox file did not load") end
    options:toLua()
    if seed and seed ~= "" then WorldGenParams.INSTANCE:setSeedString(seed) end
    getWorld():setLuaPlayerDesc(SurvivorFactory.CreateSurvivor(SurvivorType.Neutral, false))
    getWorld():getLuaTraits():clear()
    selectedDebugScenario = { name = "stagehand", world = map, startLoc = { x = x, y = y, z = z } }
    local world = "stagehand" .. ZombRand(100000) .. ZombRand(100000)
    S.say("STARTING", map, x, y, z, "seed=" .. tostring(WorldGenParams.INSTANCE:getSeedString()))
    getWorld():setGameMode(GameMode.SANDBOX)
    getWorld():setMap(map)
    getWorld():setWorld(world)
    createWorld(world)
    GameWindow.doRenderEvent(false)
    forceChangeState(LoadingQueueState.new())
end

Events.OnMainMenuEnter.Add(function()
    if starting or connecting then return end
    local lines = S.readLines("stagehand-solo.txt")
    if not lines or #lines < 5 then return end
    starting = true
    local ok, err = pcall(startSolo, lines)
    if not ok then S.say("SOLO-FAILED", err) end
end)

local lastScreen
Events.OnFETick.Add(function()
    local main = MainScreen.instance
    if not main then return end
    local screen
    if MapSpawnSelect.instance and MapSpawnSelect.instance:isVisible() then
        screen = "spawn"
        MapSpawnSelect.instance:useDefaultSpawnRegion()
        MapSpawnSelect.instance:onOptionMouseDown({ internal = "NEXT" })
    elseif WorldSelect.instance and WorldSelect.instance:isVisible() then
        screen = "world"
        WorldSelect.instance:onOptionMouseDown({ internal = "NEXT" })
    elseif main.charCreationProfession and main.charCreationProfession:isVisible() then
        screen = "profession"
        main.charCreationProfession:onOptionMouseDown({ internal = "NEXT" })
    elseif main.charCreationMain and main.charCreationMain:isVisible() then
        screen = "character"
        main.charCreationMain:onOptionMouseDown({ internal = "RANDOM" })
        main.charCreationMain:onOptionMouseDown({ internal = "NEXT" })
    end
    if screen and screen ~= lastScreen then S.event("screen", { name = screen }) end
    lastScreen = screen or lastScreen
end)

function S.status()
    local p = player()
    if not p then return "no player" end
    return string.format("x=%.2f y=%.2f z=%d hp=%.1f dead=%s zombies=%d fps=%s", p:getX(), p:getY(), math.floor(p:getZ()),
        p:getBodyDamage():getOverallBodyHealth(), tostring(p:isDead()), getCell():getZombieList():size(), tostring(S.fps()))
end

local ready = false
Events.OnPlayerUpdate.Add(function(p)
    if ready or p ~= player() then return end
    ready = true
    -- The lab's click past the loading screen can open the character panel; keep the view clear.
    local info = getPlayerInfoPanel and getPlayerInfoPanel(0)
    if info and info:isVisible() then info:setVisible(false) end
    S.say("READY", S.status())
end)

-- After a death, a new random character, so that a run of scenarios can go on.
Events.OnPlayerDeath.Add(function(p)
    if p ~= player() then return end
    -- In a single-player game a death ends the game (there is no co-op screen to come back through): said, not mended.
    if not isClient() then S.event("death", { at = S.status(), respawn = "none" }); return end
    S.respawnAt = S.wallMs() + 3000
    S.event("death", { at = S.status() })
end)

Events.OnTick.Add(function()
    if not S.respawnAt or S.wallMs() < S.respawnAt then return end
    local post = ISPostDeathUI.instance[0]
    if post and post:isVisible() then post:onRespawn() end
    local creation = CoopCharacterCreation.instance
    if creation then
        if CoopMapSpawnSelect.instance and not CoopMapSpawnSelect.instance.selectedRegion
            and CoopMapSpawnSelect.instance.useDefaultSpawnRegion then
            CoopMapSpawnSelect.instance:useDefaultSpawnRegion()
        end
        creation:accept()
    end
    local p = player()
    if p and not p:isDead() then
        S.respawnAt = nil
        S.event("respawned", { at = S.status() })
    end
end)

-- Verbs ---------------------------------------------------------------------------------------

S.register("status", function() return S.status() end, "where the survivor is and how it is")

-- tp <x> <y> [z]: move the survivor there, and answer once the square it stands on is loaded.
local arriving = {}
S.register("tp", function(args)
    local usage = "tp <x> <y> [z]"
    local x, y, z = S.number(args, 1, nil, usage), S.number(args, 2, nil, usage), S.number(args, 3, 0, usage, true)
    player():teleportTo(x, y, z)
    arriving[#arriving + 1] = { seq = S.current, x = x, y = y, z = z, until_ = S.wallMs() + 60000 }
    return S.LATER
end, "move the survivor and wait for the ground to load")

Events.OnTick.Add(function()
    for i = #arriving, 1, -1 do
        local a = arriving[i]
        local sq = getCell():getGridSquare(math.floor(a.x), math.floor(a.y), a.z)
        if sq then
            table.remove(arriving, i)
            S.answer(a.seq, true, "tp", string.format("%.1f,%.1f,%d", a.x, a.y, a.z))
        elseif S.wallMs() > a.until_ then
            table.remove(arriving, i)
            S.answer(a.seq, false, "tp", "the square never loaded")
        end
    end
end)

-- equip <fullType> / wear <fullType>: inventory is the server's; give the item there first.
-- The queue can finish on the client before the resulting hand or worn slot is replicated.
local dressing = {}

local function matchesItem(item, request)
    return item ~= nil and item:getID() == request.id and item:getFullType() == request.fullType
end

local function inPlace(request)
    local p = request.player
    if request.verb == "wear" then
        return matchesItem(p:getWornItems():getItemById(request.id), request)
    end
    return matchesItem(p:getPrimaryHandItem(), request)
        and matchesItem(p:getSecondaryHandItem(), request) == request.twoHands
end

local function watchCancel(action, name, request)
    -- Only this action, and still call its vanilla handler (including its own queue cleanup).
    local original = action[name]
    action[name] = function(self, ...)
        request.cancelled = true
        return original(self, ...)
    end
end

local function dress(verb, args)
    if not args[1] or args[2] then error(verb .. " <fullType>") end
    local p = player()
    if not p or p:isDead() then error("no living survivor") end
    local item = p:getInventory():getFirstTypeRecurse(args[1])
    if not item then error("not carried: " .. args[1]) end
    local action
    if verb == "equip" then
        action = ISEquipWeaponAction:new(p, item, 20, true, item:isTwoHandWeapon())
    else
        action = ISWearClothing:new(p, item)
    end
    local request = { seq = S.current, verb = verb, player = p, id = item:getID(), fullType = item:getFullType(),
        twoHands = action.twoHands == true, deadline = S.wallMs() + 30000 }
    if inPlace(request) then return request.fullType end
    watchCancel(action, "stop", request)
    watchCancel(action, "forceCancel", request)
    if not ISTimedActionQueue.add(action) then error("queue refused " .. request.fullType) end
    dressing[#dressing + 1] = request
    return S.LATER
end

S.register("equip", function(args) return dress("equip", args) end, "equip a carried item and confirm it is in hand")
S.register("wear", function(args) return dress("wear", args) end, "wear a carried garment or bag and confirm it is worn")

local function dressingResult(r)
    if player() ~= r.player or r.player:isDead() then return false, "survivor changed or died" end
    if r.cancelled then return false, "action interrupted for " .. r.fullType end
    if inPlace(r) then return true, r.fullType end
    if S.wallMs() >= r.deadline then return false, "timed out waiting to confirm " .. r.fullType end
end

local function checkDressing()
    for i = #dressing, 1, -1 do
        local r = dressing[i]
        local ran, ok, result = pcall(dressingResult, r)
        if not ran or ok ~= nil then
            table.remove(dressing, i)
            if not ran then result, ok = ok, false end
            S.answer(r.seq, ok, r.verb, result)
        end
    end
end
Events.OnTick.Add(checkDressing)
if Events.OnTickEvenPaused then Events.OnTickEvenPaused.Add(checkDressing) end

S.register("unequip", function()
    local p = player()
    ISTimedActionQueue.clear(p)
    p:setPrimaryHandItem(nil)
    p:setSecondaryHandItem(nil)
    return "ok"
end, "empty both hands")

-- A generic stationary timed action that no mod knows (stands in for any long job).
StagehandBusyAction = ISBaseTimedAction:derive("StagehandBusyAction")
function StagehandBusyAction:isValid() return true end
function StagehandBusyAction:update() self.character:setMetabolicTarget(Metabolics.HeavyWork) end
function StagehandBusyAction:start() self:setActionAnim("Loot") end
function StagehandBusyAction:perform() ISBaseTimedAction.perform(self) end
function StagehandBusyAction:new(character, ticks)
    local o = ISBaseTimedAction.new(self, character)
    o.maxTime = ticks
    o.stopOnWalk = false
    o.stopOnRun = false
    return o
end

S.register("busy", function(args)
    local p = player()
    ISTimedActionQueue.clear(p)
    ISTimedActionQueue.add(StagehandBusyAction:new(p, S.number(args, 1, 100000, "busy [ticks]")))
    return "busy"
end, "start a long stationary action")

S.register("sit", function()
    local p = player()
    ISTimedActionQueue.clear(p)
    ISTimedActionQueue.add(ISSitOnGround:new(p))
    return "sitting"
end, "sit on the ground")

S.register("idle", function()
    local p = player()
    ISTimedActionQueue.clear(p)
    if p:isSitOnGround() or p:isSittingOnFurniture() then p:setVariable("forceGetUp", true) end
    return "idle"
end, "stop and stand")

S.register("activity", function()
    local p = player()
    local q = ISTimedActionQueue.getTimedActionQueue(p).queue
    return string.format("sit=%s action=%s queued=%d", tostring(p:isSitOnGround()), tostring(q[1] and q[1].Type), #q)
end, "what the survivor is doing")

S.register("aim", function(args)
    local on = args[1] ~= "off"
    player():setForceAim(on)
    return tostring(on)
end, "hold aim on or off")

-- act <read|eat> [fullType]: one of the game's own long actions with an item the survivor carries (a book read, food
-- eaten), started as a player starts it.
S.register("act", function(args)
    local p = player()
    local inv = p:getInventory()
    local action
    if args[1] == "read" then
        local book = inv:getFirstTypeRecurse(args[2] or "Base.Book")
        if not book then error("no book carried") end
        action = ISReadABook:new(p, book)
    elseif args[1] == "eat" then
        local food
        if args[2] then
            food = inv:getFirstTypeRecurse(args[2])
        else
            food = inv:getFirstTypeRecurse("Base.TinnedBeans_Open") or inv:getFirstTypeRecurse("Base.Apple")
        end
        if not food then error("no food carried" .. (args[2] and ": " .. args[2] or "")) end
        action = ISEatFoodAction:new(p, food, 1)
    else
        error("act <read|eat> [fullType]")
    end
    ISTimedActionQueue.clear(p)
    ISTimedActionQueue.add(action)
    return "acting " .. args[1]
end, "start one of the game's own long actions")

-- The nearest vehicle within eight tiles of `p`: the squares about it, each asked for the vehicle on it (IsoCell's own
-- list is a Java Set, which Lua cannot index), as the game's own debug menu finds one.
local function nearestVehicle(p)
    local best, bestD
    local px, py, pz = math.floor(p:getX()), math.floor(p:getY()), math.floor(p:getZ())
    for dy = -8, 8 do
        for dx = -8, 8 do
            local sq = getCell():getGridSquare(px + dx, py + dy, pz)
            local c = sq and sq:getVehicleContainer()
            if c then
                local d = c:DistTo(p)
                if d < 8 and (not bestD or d < bestD) then best, bestD = c, d end
            end
        end
    end
    return best
end

local function climbIn(p, car, seat, observe)
    local outside = car:getPassengerPosition(seat, "outside")
    if not outside then error("no seat " .. tostring(seat)) end
    local at = car:getWorldPos(outside:getOffset(), Vector3f.new())
    p:setX(at:x()); p:setY(at:y()); p:setLastX(at:x()); p:setLastY(at:y())
    ISTimedActionQueue.clear(p)
    local action = ISEnterVehicle:new(p, car, seat)
    if observe then observe(action) end
    local queue = ISTimedActionQueue.add(action)
    return "entering seat " .. seat, queue
end

-- enter [seat]: into the nearest vehicle within eight tiles by that seat's door (0 the driver's, 1 the front
-- passenger's: the default), the game's own way (ISEnterVehicle, from the seat's outside place). A vehicle the server
-- has only just made reaches the client a moment later: it is looked for each tick for up to fifteen seconds.
local boarding = {}
S.register("enter", function(args)
    local seat = S.number(args, 1, 1, "enter [seat]", true)
    local car = nearestVehicle(player())
    if car then return climbIn(player(), car, seat) end
    boarding[#boarding + 1] = { seq = S.current, seat = seat, until_ = S.wallMs() + 15000 }
    return S.LATER
end, "get into the nearest vehicle")

Events.OnTick.Add(function()
    for i = #boarding, 1, -1 do
        local b = boarding[i]
        local car = nearestVehicle(player())
        if car then
            table.remove(boarding, i)
            local ok, result = pcall(climbIn, player(), car, b.seat)
            S.answer(b.seq, ok, "enter", result)
        elseif S.wallMs() > b.until_ then
            table.remove(boarding, i)
            S.answer(b.seq, false, "enter", "no vehicle within 8 tiles in 15 s")
        end
    end
end)

-- The opt-in form confirms the same vanilla action rather than changing the queue-only answer of enter.
local awaitingEntry = {}

S.register("enter-wait", function(args)
    local usage = "enter-wait [seat]"
    local seat = S.number(args, 1, 1, usage, true)
    if seat < 0 or args[2] then error(usage) end
    local p = player()
    if not p or p:isDead() then error("no living survivor") end
    for _, entry in ipairs(awaitingEntry) do
        if entry.player == p then error("entry is already awaiting confirmation for this survivor") end
    end
    awaitingEntry[#awaitingEntry + 1] = { seq = S.current, player = p, seat = seat, deadline = S.wallMs() + 15000 }
    return S.LATER
end, "enter the nearest vehicle and confirm the survivor is seated")

local function startEntry(r, car)
    if r.player:getVehicle() then error("survivor is already in a vehicle") end
    if r.seat >= car:getMaxPassengers() or not car:isSeatInstalled(r.seat) then
        error("no installed seat " .. r.seat)
    end
    if car:isSeatOccupied(r.seat) then error("seat " .. r.seat .. " is occupied") end
    r.car, r.id = car, car:getId()
    r.target = string.format("car=%d seat=%d", r.id, r.seat)
    local _, queue = climbIn(r.player, car, r.seat, function(action)
        local original = action.perform
        local function performed(...)
            if (...) == false then r.rejected = true else r.performed = true end
            return ...
        end
        action.perform = function(self, ...)
            if self ~= action or self.vehicle ~= car or self.seat ~= r.seat then return original(self, ...) end
            return performed(original(self, ...))
        end
        watchCancel(action, "stop", r)
        watchCancel(action, "forceCancel", r)
    end)
    if not queue then error("queue refused entry to " .. r.target) end
    r.deadline = S.wallMs() + 30000
end

local function entryResult(r, canStart)
    local p = r.player
    if player() ~= p or p:isDead() then return false, "survivor changed or died" end
    if not r.car then
        if S.wallMs() >= r.deadline then return false, "no vehicle within 8 tiles in 15 s" end
        if canStart then
            local car = nearestVehicle(p)
            if car then startEntry(r, car) end
        end
        return
    end
    if r.cancelled then return false, "entry interrupted for " .. r.target end
    if r.rejected then return false, "vanilla action rejected entry to " .. r.target end
    -- The game can assign the seat in start() and take it back in stop(). That is not completed entry.
    if r.performed and p:getVehicle() == r.car and r.car:getId() == r.id
        and r.car:getSeat(p) == r.seat and r.car:getCharacter(r.seat) == p then
        return true, r.target
    end
    if S.wallMs() >= r.deadline then return false, "timed out waiting to confirm entry to " .. r.target end
end

local function checkEntry(canStart)
    for i = #awaitingEntry, 1, -1 do
        local r = awaitingEntry[i]
        local ran, ok, result = pcall(entryResult, r, canStart)
        if not ran or ok ~= nil then
            table.remove(awaitingEntry, i)
            if not ran then result, ok = ok, false end
            S.answer(r.seq, ok, "enter-wait", result)
        end
    end
end
Events.OnTick.Add(function() checkEntry(true) end)
-- Deadlines still run while paused, but only game ticks start the action.
if Events.OnTickEvenPaused then Events.OnTickEvenPaused.Add(function() checkEntry(false) end) end

-- terrain [radius]: what lies about the survivor (for finding places to stage).
S.register("terrain", function(args)
    local p = player()
    local r = S.number(args, 1, 10, "terrain [radius]", true)
    local cx, cy, cz = math.floor(p:getX()), math.floor(p:getY()), math.floor(p:getZ())
    local total, trees, bushes, inside, loaded = 0, 0, 0, 0, 0
    for dy = -r, r do
        for dx = -r, r do
            total = total + 1
            local sq = getCell():getGridSquare(cx + dx, cy + dy, cz)
            if sq then
                loaded = loaded + 1
                if sq:HasTree() then trees = trees + 1 elseif sq:hasBush() then bushes = bushes + 1 end
                if sq:getBuilding() then inside = inside + 1 end
            end
        end
    end
    return string.format("trees=%.0f%% bushes=%.0f%% buildings=%.0f%% loaded=%.0f%% here=%s", 100 * trees / total,
        100 * bushes / total, 100 * inside / total, 100 * loaded / total, p:getCurrentBuilding() and "indoors" or "outdoors")
end, "a survey of the ground about the survivor")

-- Drawing as little as the game lets it -------------------------------------------------------------
-- Each of these changes only what is drawn, never what the game does.

-- debug <Option.Name> [true|false]: read or set one of the engine's DebugOptions by its full name.
S.register("debug", function(a)
    local option = getDebugOptions():getOptionByName(a[1] or "")
    if not option then error("no debug option " .. tostring(a[1])) end
    if a[2] then getDebugOptions():setBoolean(a[1], a[2] == "true") end
    return a[1] .. "=" .. tostring(getDebugOptions():getBoolean(a[1]))
end, "read or set an engine debug option")

-- The debug switches that stop the world's pieces being drawn: (name, the value that stops it being drawn).
S.BARE = {
    { "IsoSprite.Render.Sprites", false }, { "IsoSprite.Render.Models", false },
    { "Model.Render.SkipVehicles", true }, { "Character.Debug.Render.SkipCharacters", true },
    { "Terrain.RenderTiles.Enable", false }, { "Terrain.RenderTiles.Shadows", false },
    { "Terrain.RenderTiles.BloodDecals", false }, { "Terrain.RenderTiles.Water", false },
    { "Weather.Fog", false }, { "Weather.Fx", false }, { "Weather.Snow", false }, { "Weather.WaterPuddles", false },
    { "OffscreenBuffer.Render", false }, { "WorldItemAtlas.Enable", false },
}

local function setAll(list, drawn)
    local set, unknown = 0, {}
    for _, entry in ipairs(list) do
        local name, off = entry[1], entry[2]
        if getDebugOptions():getOptionByName(name) then
            local value = off
            if drawn then value = not off end
            getDebugOptions():setBoolean(name, value)
            set = set + 1
        else
            unknown[#unknown + 1] = name
        end
    end
    return set, unknown
end

-- render <full|bare|none>: everything drawn; the world's pieces not drawn (the debug switches above); or no world
-- drawn at all (IsoWorld.setDrawWorld, as the game's own map screen does), for runs that only simulate.
S.register("render", function(a)
    local level = a[1] or "full"
    if level ~= "full" and level ~= "bare" and level ~= "none" then error("render <full|bare|none>") end
    local set, unknown = setAll(S.BARE, level == "full")
    getWorld():setDrawWorld(level ~= "none")
    S.render = level
    S.event("render", { level = level, switches = set, unknown = #unknown })
    return string.format("render=%s switches=%d unknown=%s", level, set, #unknown > 0 and table.concat(unknown, ",") or "-")
end, "draw everything, the bare world, or no world")

-- frames <uncapped|N>: lift the frame limiter, or cap frames at N a second.
S.register("frames", function(a)
    -- (Whether frames are uncapped is the settings object's; the lock is a static of its class.)
    local perf = getPerformance()
    if a[1] == "uncapped" then
        perf:setFramerateUncapped(true)
    else
        local n = tonumber(a[1])
        if not n then error("frames <uncapped|N>") end
        perf:setFramerateUncapped(false)
        PerformanceSettings.setLockFPS(n)
    end
    return string.format("uncapped=%s lock=%s fps=%s", tostring(perf:isFramerateUncapped()),
        tostring(PerformanceSettings.getLockFPS()), tostring(S.fps()))
end, "lift or set the frame limiter")
