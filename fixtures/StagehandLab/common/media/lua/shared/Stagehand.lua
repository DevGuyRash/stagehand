-- stagehand's lab fixture: the command channel and the verb registry, on the server and on every client.
-- Development only: loaded into the lab's disposable sessions, never shipped with any mod.
--
-- The lab writes one command at a time to Lua/stagehand-cmd.txt in this side's cache ("<seq> <verb> <rest>"); the
-- fixture runs each one once, in order of its sequence number, and answers on the console:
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

function S.say(...)
    local parts = {}
    for i = 1, select("#", ...) do parts[#parts + 1] = clean(select(i, ...)) end
    print("[STAGEHAND] " .. table.concat(parts, " "))
end

-- An event for the lab's log: a kind and its fields (each value written without spaces).
local function fieldText(fields)
    local parts = {}
    local keys = {}
    for k in pairs(fields or {}) do keys[#keys + 1] = k end
    table.sort(keys)
    for _, k in ipairs(keys) do parts[#parts + 1] = k .. "=" .. (clean(fields[k]):gsub("%s", "_")) end
    return table.concat(parts, " ")
end

function S.event(kind, fields)
    S.say("EV", kind, fieldText(fields))
end

-- Counts this side's OnTick deliveries. Paused command polling does not advance it.
S.update = 0
Events.OnTick.Add(function() S.update = S.update + 1 end)

-- Keep the account verbatim after the tab. The older EV fields deliberately normalize whitespace.
function S.observation(kind, p, fields, seq)
    local id = seq or S.current
    if not id then error("an observation outside a command needs its sequence number") end
    S.say("OBS", id, S.update, getGameTime():getWorldAgeHours(), kind,
        fieldText(fields) .. (p and "\t" .. p:getUsername() or ""))
end

function S.itemState(p, fullType)
    return { item = fullType, count = p:getInventory():getItemCountRecurse(fullType),
        hunger = p:getStats():get(CharacterStat.HUNGER) }
end

-- The rest of the command after --to is the account, including interior whitespace.
function S.target(rest)
    local spec, name = rest:match("^(.-)%s+%-%-to%s(.+)$")
    if not name and rest:match("%s%-%-to%s*$") then error("missing username after --to") end
    return spec or rest, name
end

function S.register(verb, fn, help)
    S.verbs[verb] = { fn = fn, help = help or "" }
end

-- Answer a command a verb answered with S.LATER (S.current, read while the verb runs, says which).
function S.answer(seq, ok, verb, result)
    S.pending[seq] = nil
    S.say("ACK", seq, ok and "ok" or "fail", verb, result)
end

function S.words(rest)
    local args = {}
    for word in rest:gmatch("%S+") do args[#args + 1] = word end
    return args
end

function S.execute(line)
    local seq, verb, rest = line:match("^(%d+)%s+(%S+)%s*(.*)$")
    seq = tonumber(seq)
    if not seq or seq <= S.lastSeq then return end
    S.lastSeq = seq
    local args = S.words(rest)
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
    local now = getTimestampMs()
    if now < S.nextPoll then return end
    S.nextPoll = now + 100
    local lines = readLines("stagehand-cmd.txt")
    if lines then
        for _, line in ipairs(lines) do S.execute(line) end
    end
end
Events.OnTick.Add(poll)
if Events.OnTickEvenPaused then Events.OnTickEvenPaused.Add(poll) end

-- Verbs on both sides --------------------------------------------------------------------------

S.register("ping", function() return "pong " .. S.side end, "answers pong")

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

-- clock: the game's clock and how fast it runs.
S.register("clock", function()
    local t = getGameTime()
    return string.format("hour=%.3f multiplier=%.3f true=%.3f fps=%s", t:getTimeOfDay(), t:getMultiplier(),
        t:getTrueMultiplier(), tostring(S.fps()))
end, "the game's clock and speed")

-- observe <fullType> [--to username]: inventory and hunger on the side asked.
S.register("observe", function(_, rest)
    local fullType, name = S.target(rest)
    if not fullType:match("^%S+$") then error('observe <fullType> [--to username]') end
    local p = S.player(nil, name)
    if not p or p:isDead() or (name and p:getUsername() ~= name) then error("no matching live player") end
    local fields = S.itemState(p, fullType)
    S.observation("player-state", p, fields)
    return fieldText(fields)
end, "observe a survivor's inventory count and hunger")

-- A heartbeat for the lab's log: the clock and frame rate every five seconds of real time.
local nextBeat = 0
Events.OnTick.Add(function()
    local now = getTimestampMs()
    if now < nextBeat then return end
    nextBeat = now + 5000
    local t = getGameTime()
    S.event("beat", { side = S.side, hour = string.format("%.3f", t:getTimeOfDay()), fps = S.fps(),
        multiplier = string.format("%.3f", t:getTrueMultiplier()) })
end)

S.say("LOADED", S.side)
