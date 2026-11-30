-- stagehand's simulation driver. Every worker runs this chunk whole: it loads the mod's simulation module, works
-- out from ARGS which rounds to play, and plays each round it claims, printing one result line per round.
--
-- It uses only what both kahlua-rs's pool and the game's own Kahlua runner give a script: ARGS, require, print,
-- and claim and clock where they exist. So the same rounds can be played in either, and their fingerprints
-- compared.

-- The driver's own use of the base library, held before the module loads, so a module that replaces a global (print,
-- say) cannot reach the result lines.
local print, pcall, error, tostring, tonumber, type, ipairs, pairs, select =
    print, pcall, error, tostring, tonumber, type, ipairs, pairs, select
local concat, sort, format, match, find, gsub, byte = table.concat, table.sort, string.format, string.match,
    string.find, string.gsub, string.byte
local floor, huge = math.floor, math.huge

local function fail(message)
    error("stagehand sim: " .. message, 0)
end

local HELP = "the simulation module must return a table with `scenarios` (a list of names, or of tables with a "
    .. "`name`) and `play(scenario, round, settings)`"

-- ARGS, as stagehand passes them: key=value, one per argument.
local opts = { first = 0, rounds = 1, seed = 0, only = "", extra = {}, set = {} }
for i = 1, #(ARGS or {}) do
    local key, value = match(ARGS[i], "^([%a_]+)=(.*)$")
    if key == "extra" then
        local round, name = match(value, "^(%d+):(.*)$")
        if not round then
            fail("bad extra round: " .. value)
        end
        opts.extra[#opts.extra + 1] = { name = name, round = tonumber(round) }
    elseif key == "set" then
        local k, v = match(value, "^([^=]+)=(.*)$")
        if not k then
            fail("bad setting: " .. value)
        end
        opts.set[k] = v
    elseif key == "first" or key == "rounds" or key == "seed" then
        opts[key] = tonumber(value) or fail("bad " .. key .. ": " .. value)
    elseif key == "module" or key == "only" then
        opts[key] = value
    else
        fail("unknown argument: " .. tostring(ARGS[i]))
    end
end
if not opts.module then
    fail("no simulation module named")
end

-- One line's fields may not hold a tab or a line break: those, and `%`, are written as %XX.
local ESCAPES = { ["%"] = "%25", ["\t"] = "%09", ["\n"] = "%0A", ["\r"] = "%0D" }
local function esc(text)
    return (gsub(tostring(text), "[%%\t\n\r]", ESCAPES))
end

-- java.util.Random, held as two 24-bit halves of its 48-bit state so that every step is exact in a double. Each
-- round reseeds it, so a round draws the same numbers whichever worker plays it and whatever it played before.
local TWO24, TWO31 = 16777216, 2147483648
local MH, ML = 1502, 15525485 -- 0x5DEECE66D = 1502 * 2^24 + 15525485
local gen = { hi = 0, lo = 0 }

local function xor24(a, b)
    local result, bit = 0, 1
    for _ = 1, 24 do
        local x, y = a % 2, b % 2
        if x ~= y then
            result = result + bit
        end
        a, b, bit = (a - x) / 2, (b - y) / 2, bit * 2
    end
    return result
end

-- new Random(seed), for 0 <= seed < 2^48.
local function reseed(seed)
    gen.hi = xor24(floor(seed / TWO24) % TWO24, MH)
    gen.lo = xor24(seed % TWO24, ML)
end

-- Random.next(bits): seed = seed * 0x5DEECE66D + 0xB, mod 2^48; its top `bits` bits.
local function nextBits(bits)
    local hi, lo = gen.hi, gen.lo
    local low = lo * ML + 11
    local carry = floor(low / TWO24)
    gen.lo = low % TWO24
    gen.hi = (hi * ML + lo * MH + carry) % TWO24
    return floor((gen.hi * TWO24 + gen.lo) / 2 ^ (48 - bits))
end

-- Random.nextInt(bound), for 0 < bound < 2^31.
local function nextInt(bound)
    local r = nextBits(31)
    local power = 1
    while power < bound do
        power = power * 2
    end
    if power == bound then
        return floor(r / (TWO31 / bound))
    end
    local u = r
    r = u % bound
    while u - r + bound - 1 >= TWO31 do
        u = nextBits(31)
        r = u % bound
    end
    return r
end

local function nextDouble()
    return (nextBits(26) * 134217728 + nextBits(27)) / 9007199254740992
end

-- Java's (int) cast of a double.
local function toInt(x)
    if x ~= x then
        return 0
    elseif x >= TWO31 - 1 then
        return TWO31 - 1
    elseif x <= -TWO31 then
        return -TWO31
    elseif x >= 0 then
        return floor(x)
    end
    return -floor(-x)
end

local function number(value, position, name)
    local n = tonumber(value)
    if n == nil then
        error("bad argument #" .. position .. " to '" .. name .. "' (number expected, got " .. type(value) .. ")", 3)
    end
    return n
end

-- ZombRand(n): an integer in [0, n). ZombRand(low, high): an integer in [low, high). An empty or backwards range
-- answers low.
function ZombRand(a, b)
    local low, high
    if b == nil then
        low, high = 0, toInt(number(a, 1, "ZombRand"))
    else
        low, high = toInt(number(a, 1, "ZombRand")), toInt(number(b, 2, "ZombRand"))
    end
    local span = high - low
    if span <= 0 then
        return low
    elseif span > TWO31 - 1 then
        span = TWO31 - 1
    end
    return low + nextInt(span)
end

-- ZombRandFloat(low, high): a double in [low, high), or in [0, 1) with no arguments.
function ZombRandFloat(...)
    local count = select("#", ...)
    local low, high = ...
    low = tonumber(low) or 0
    high = tonumber(high) or (count >= 1 and low or 1)
    return low + nextDouble() * (high - low)
end

-- A round's seed, made from the run's seed, the scenario's name and the round, each mixed in by the generator itself
-- (started from what came before plus the next part, and 46 bits of what it draws), so other seeds, names and rounds
-- give unrelated draws. Below 2^46, so it prints whole.
local TWO44, TWO46 = 17592186044416, 70368744177664
local function hash(text)
    local h = 0
    for i = 1, #text do
        h = (h * 131 + byte(text, i)) % TWO44
    end
    return h
end
local function mix(a, b)
    reseed((a + b) % TWO46)
    return (nextBits(30) * 65536 + nextBits(16)) % TWO46
end
local function roundSeed(name, round)
    return mix(mix(mix(0, opts.seed), hash(name)), round)
end

local sim = require(opts.module)
if type(sim) ~= "table" or type(sim.play) ~= "function" or type(sim.scenarios) ~= "table" then
    fail(HELP)
end

local entries, names = {}, {}
for i, entry in ipairs(sim.scenarios) do
    local name = entry
    if type(entry) == "table" then
        name = entry.name
    end
    if type(name) ~= "string" or name == "" then
        fail("scenario " .. i .. " is neither a name nor a table with a `name`")
    end
    if entries[name] then
        fail("two scenarios are named " .. name)
    end
    entries[name] = entry
    names[i] = name
end

local function mine(key)
    return not claim or claim(key)
end

-- The rounds to play: every scenario the filter keeps over the run's rounds, then the extra ones (each once).
local work, queued = {}, {}
local function add(name, round)
    local key = name .. "#" .. round
    if not queued[key] then
        queued[key] = true
        work[#work + 1] = { name = name, round = round, key = key }
    end
end
for _, name in ipairs(names) do
    if opts.only == "" or find(name, opts.only, 1, true) then
        for round = opts.first, opts.first + opts.rounds - 1 do
            add(name, round)
        end
    end
end
for _, extra in ipairs(opts.extra) do
    if entries[extra.name] then
        add(extra.name, extra.round)
    end
end

if mine("stagehand:scenarios") then
    for _, name in ipairs(names) do
        print("STAGEHAND-SCENARIO\t" .. esc(name))
    end
end
print("STAGEHAND-WORK\t" .. #work)

-- What one round's play gave: its outcome, fingerprint, metrics and note.
local function judge(ok, result)
    if not ok then
        return "error", "", "", tostring(result)
    elseif result == true then
        return "pass", "", "", ""
    elseif result == false then
        return "fail", "", "", ""
    elseif type(result) ~= "table" then
        return "error", "", "", "play returned " .. (result == nil and "nothing" or ("a " .. type(result)))
            .. " (want true, false or a table with `passed`)"
    end
    local fingerprint, note, metrics = "", "", {}
    if result.fingerprint ~= nil then
        fingerprint = tostring(result.fingerprint)
    end
    if result.note ~= nil then
        note = tostring(result.note)
    end
    if result.metrics ~= nil then
        if type(result.metrics) ~= "table" then
            return "error", fingerprint, "", "metrics is a " .. type(result.metrics) .. " (want a table)"
        end
        for key, value in pairs(result.metrics) do
            if type(key) ~= "string" or not match(key, "^[%w_%.%-]+$") then
                return "error", fingerprint, "", "a metric's name is not letters, digits, _ . or -: " .. tostring(key)
            end
            if type(value) == "boolean" then
                value = value and 1 or 0
            end
            if type(value) ~= "number" then
                return "error", fingerprint, "", "metric " .. key .. " is a " .. type(value) .. " (want a number)"
            end
            if value ~= value or value == huge or value == -huge then
                return "error", fingerprint, "", "metric " .. key .. " is " .. tostring(value) .. " (want a finite number)"
            end
            metrics[#metrics + 1] = key .. "=" .. tostring(value)
        end
        sort(metrics)
    end
    return result.passed and "pass" or "fail", fingerprint, concat(metrics, ";"), note
end

-- Every round starts from its own seed: ZombRand's, and math.random's where the environment has math.randomseed.
local function play(item, seed)
    reseed(seed)
    if math.randomseed then
        math.randomseed(seed)
    end
    return pcall(sim.play, entries[item.name], item.round, opts.set)
end

local played, first = 0, nil
for _, item in ipairs(work) do
    if mine(item.key) then
        local seed = roundSeed(item.name, item.round)
        local started = clock and clock() or 0
        local ok, result = play(item, seed)
        local ms = clock and (clock() - started) * 1000 or 0
        local outcome, fingerprint, metrics, note = judge(ok, result)
        if not first then
            first = { item = item, seed = seed, result = concat({ outcome, fingerprint, metrics }, " | ") }
        end
        print(concat({
            "STAGEHAND-ROUND",
            esc(item.name),
            tostring(item.round),
            outcome,
            tostring(seed),
            format("%.3f", ms),
            esc(fingerprint),
            esc(metrics),
            esc(note),
        }, "\t"))
        played = played + 1
    end
end
print("STAGEHAND-DONE\t" .. played)

-- The worker's first round once more, now that it has played the others: it must go the same way, or `play` keeps
-- state from one round to the next and a round's result depends on which worker plays it.
if first and played > 1 then
    local outcome, fingerprint, metrics = judge(play(first.item, first.seed))
    local again = concat({ outcome, fingerprint, metrics }, " | ")
    print(concat({
        "STAGEHAND-REPLAY",
        esc(first.item.name),
        tostring(first.item.round),
        again == first.result and "same" or "differs",
        tostring(played - 1),
        esc("first " .. first.result .. "; again " .. again),
    }, "\t"))
end
