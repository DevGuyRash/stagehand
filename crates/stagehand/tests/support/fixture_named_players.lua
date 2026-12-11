-- The test changes only this model of the game boundary; the real fixture parses, selects and sends its own ACK / OBS.
namedPlayers = { side = "server" }
local M = namedPlayers
local output, replications = {}, {}
local nextId = 0

Events = setmetatable({}, { __index = function() return { Add = function() end } end })
ISBaseTimedAction = { derive = function() return {} end }
CharacterStat = { HUNGER = "hunger" }
function isServer() return M.side == "server" end
function isClient() return M.side == "client" end
function getGameTime() return { getWorldAgeHours = function() return 12.25 end } end
function print(line) output[#output + 1] = line end

local function survivor(name, hunger)
    local p = { hunger = hunger, items = {} }
    local inv = { owner = p }
    function inv:AddItem(item) table.insert(p.items, item) end
    function inv:contains(item)
        for _, carried in ipairs(p.items) do if carried == item then return true end end
        return false
    end
    function inv:getItemCountRecurse(fullType)
        local count = 0
        for _, item in ipairs(p.items) do if item.fullType == fullType then count = count + 1 end end
        return count
    end
    local stats = {
        get = function(_, stat) assert(stat == CharacterStat.HUNGER); return p.hunger end,
        set = function(_, stat, value) assert(stat == CharacterStat.HUNGER); p.hunger = value end,
    }
    function p:getUsername() return name end
    function p:isDead() return self.dead == true end
    function p:getInventory() return inv end
    function p:getInventoryWeight() return #self.items end
    function p:getStats() return stats end
    return p
end

local witness = survivor("Lab_[50%]_Friend", 0.25)
local target = survivor("Lab [50%]  Friend", 0.5)
local online = { witness, target }
function getOnlinePlayers()
    assert(isServer(), "client must not query the server roster")
    return { size = function() return #online end, get = function(_, i) return online[i + 1] end }
end
function getSpecificPlayer(index)
    assert(not isServer() and index == 0)
    return witness
end
function instanceItem(fullType)
    assert(fullType == "Base.Apple")
    nextId = nextId + 1
    local item = { fullType = fullType, id = nextId }
    function item:getID() return self.id end
    function item:setCondition(condition) self.condition = condition end
    return item
end
function sendAddItemToContainer(inv, item)
    replications[#replications + 1] = { owner = inv.owner, item = item }
end

local function send(seq, line, status, detail, observation)
    local begin = #output
    Stagehand.execute(tostring(seq) .. " " .. line)
    local verb = line:match("^%S+")
    local prefix = ("[STAGEHAND] ACK %d %s %s "):format(seq, status, verb)
    local ack = output[#output] or ""
    assert(ack:sub(1, #prefix) == prefix and ack:find(detail, #prefix + 1, true),
        "unexpected reply: " .. ack)
    if observation then
        assert(#output == begin + 2, "expected exactly one observation before ACK")
        local expected = ("[STAGEHAND] OBS %d 0 12.25 %s"):format(seq, observation)
        assert(output[begin + 1] == expected, "unexpected observation: " .. tostring(output[begin + 1]))
    else
        assert(#output == begin + 1, "unexpected observation or second reply")
    end
end

local function unchanged()
    assert(#witness.items == 0 and #target.items == 0 and #replications == 0)
    assert(witness.hunger == 0.25 and target.hunger == 0.5)
end

function M.exact()
    local name = target:getUsername()
    local deadDuplicate = survivor(name, 0)
    deadDuplicate.dead = true
    online = { deadDuplicate, witness, target }
    send(41, "stat HUNGER 0.75 --to " .. name, "ok", "HUNGER=0.75")
    assert(witness.hunger == 0.25 and target.hunger == 0.75 and deadDuplicate.hunger == 0)
    send(42, "give Base.Apple 1 7 --to " .. name, "ok", "Base.Apple x1",
        "given count=1 hunger=0.75 item=s:Base.Apple item_id=1\t" .. name)
    assert(#witness.items == 0 and #deadDuplicate.items == 0 and #target.items == 1)
    assert(target.items[1].condition == 7 and #replications == 1)
    assert(replications[1].owner == target and replications[1].item == target.items[1])
    send(43, "observe Base.Apple --to " .. name, "ok", "count=1 hunger=0.75 item=Base.Apple",
        "player-state count=1 hunger=0.75 item=s:Base.Apple\t" .. name)
    send(44, "observe Base.Apple --to " .. witness:getUsername(), "ok", "count=0 hunger=0.25 item=Base.Apple",
        "player-state count=0 hunger=0.25 item=s:Base.Apple\t" .. witness:getUsername())
end

function M.absent()
    for i, name in ipairs({ "Offline Friend", "Lab [50%] Friend", target:getUsername():lower() }) do
        send(40 + i, "stat HUNGER 0.75 --to " .. name, "fail", "no matching live player")
    end
    send(44, "give Base.Apple 1 7 --to Offline Friend", "fail", "no matching live player")
    send(45, "observe Base.Apple --to Offline Friend", "fail", "no matching live player")
    unchanged()
end

function M.dead()
    target.dead = true
    send(41, "give Base.Apple 1 7 --to " .. target:getUsername(), "fail", "no matching live player")
    send(42, "observe Base.Apple --to " .. target:getUsername(), "fail", "no matching live player")
    unchanged()
end

function M.ambiguous()
    local another = survivor(target:getUsername(), 0.125)
    table.insert(online, another)
    send(41, "stat HUNGER 0.75 --to " .. target:getUsername(), "fail", "ambiguous live player")
    send(42, "give Base.Apple 1 7 --to " .. target:getUsername(), "fail", "ambiguous live player")
    send(43, "observe Base.Apple --to " .. target:getUsername(), "fail", "ambiguous live player")
    unchanged()
    assert(#another.items == 0 and another.hunger == 0.125)
end

function M.badSelector()
    send(41, "stat HUNGER 0.75 --to", "fail", "missing account")
    send(42, "give Base.Apple 1 7 --to  " .. target:getUsername(), "fail", "invalid account")
    send(43, "give Base.Apple 1 7 --to " .. target:getUsername() .. " ", "fail", "invalid account")
    send(44, "observe --to " .. target:getUsername(), "fail", "observe <fullType>")
    unchanged()
end

function M.default()
    witness.dead = true
    send(41, "give Base.Apple 1 7", "ok", "Base.Apple x1")
    send(42, "stat HUNGER 0.75", "ok", "HUNGER=0.75")
    assert(#witness.items == 0 and #target.items == 1 and witness.hunger == 0.25 and target.hunger == 0.75)
end

function M.clientOnly()
    send(41, "observe Base.Apple --to " .. target:getUsername(), "fail", "no matching live player")
    send(42, "observe Base.Apple", "ok", "count=0",
        "player-state count=0 hunger=0.25 item=s:Base.Apple\t" .. witness:getUsername())
    unchanged()
end

function M.solo()
    send(41, "give Base.Apple --to " .. target:getUsername(), "fail", "no matching live player")
    send(42, "give Base.Apple --to " .. witness:getUsername(), "ok", "Base.Apple x1",
        "given count=1 hunger=0.25 item=s:Base.Apple item_id=1\t" .. witness:getUsername())
    send(43, "observe Base.Apple", "ok", "count=1",
        "player-state count=1 hunger=0.25 item=s:Base.Apple\t" .. witness:getUsername())
end
