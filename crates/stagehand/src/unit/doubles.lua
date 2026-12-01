-- stagehand's game doubles, generated from the game's own API (read from its jar and the Java runtime it ships):
-- stand-ins for the game's Java objects and global functions that can only be what the game has. A double cannot be
-- given a method its class lacks, a stub cannot be made for a global the game lacks, and a real method a test did not
-- stub raises, naming itself, when the code under test calls it.
--
--   local D = require "stagehand/doubles"
--   local item = D.double("InventoryItem", { getType = "Axe", getWeight = function(self) return 1.5 end })
--   D.stub("getPlayer", function() return player end)
--   D.strict()              -- every game global the test left undefined raises when called, naming itself
--   D.instanceof(item, "InventoryItem") --> true, as the game's instanceof answers for its own objects
--
-- `api` is stagehand's own: class(name), global(name), globals(), functions(), closest(kind, name) and object(meta),
-- which makes a userdata, as the game's own Java objects are to Lua. Errors carry no level: the game's Kahlua puts no position on
-- an error's message whatever the level.
local api = ...
local error, type, pairs, ipairs, tostring, setmetatable, getmetatable, rawget, rawset =
    error, type, pairs, ipairs, tostring, setmetatable, getmetatable, rawget, rawset
local gmatch, gsub = string.gmatch, string.gsub
local concat, sort = table.concat, table.sort

local D = {}
-- The class a double stands for, kept in its metatable.
local CLASS = "__stagehand_class"

local function fail(message)
    error("stagehand doubles: " .. message)
end

local function meant(list)
    if list and #list > 0 then
        return " (did you mean " .. concat(list, ", ") .. "?)"
    end
    return ""
end

local classes = {}
local function class(name)
    if type(name) ~= "string" then
        fail("a class is named by a string, not a " .. type(name))
    end
    local c = classes[name]
    if c == nil then
        local several
        c, several = api.class(name)
        if c == nil and several then
            fail(name .. " names several of the game's classes, so give one by its full name: " .. concat(several, ", "))
        elseif c == nil then
            fail("the game exposes no class " .. name .. meant(api.closest("class", name)))
        end
        classes[name] = c
    end
    return c
end

-- A stub: a function as it is, any other value as a method that returns it.
local function stub(value)
    if type(value) == "function" then
        return value
    end
    return function()
        return value
    end
end

local function method(c, name, key)
    if type(key) ~= "string" then
        fail("a method of " .. name .. " is named by a string, not a " .. type(key))
    end
    if c.checked and not c.methods[key] then
        fail(name .. " has no method " .. key .. meant(api.closest("method:" .. name, key)))
    end
end

--- A double of an instance of the game's class `name`, its methods the `stubs` given. Every stub must name one of
--- the class's methods; a method of the class left unstubbed raises when called; a name the class does not have reads
--- as nil, as it does on the game's own objects. As on those, its metatable's `__index` is a table of its methods,
--- where a test (or the mod under test) may hook one as mods do: `getmetatable(obj).__index.update = ...`.
function D.double(name, stubs)
    local c = class(name)
    local methods = setmetatable({}, {
        __index = function(_, key)
            if c.methods[key] then
                return function()
                    fail(name .. ":" .. key .. " was called, but this double does not stub it")
                end
            end
            return nil
        end,
    })
    for key, value in pairs(stubs or {}) do
        method(c, name, key)
        rawset(methods, key, stub(value))
    end
    local meta = { __index = methods }
    meta[CLASS] = c.java
    -- A Java object takes no fields; a method of its class may be stubbed anew.
    meta.__newindex = function(_, key, value)
        method(c, name, key)
        rawset(methods, key, stub(value))
    end
    meta.__tostring = function()
        return name .. " (a stagehand double)"
    end
    return api.object(meta)
end

--- The table the game makes for class `name`, with these stubs: its static methods (a stub as for an instance), its
--- static fields (a value as it is) and `new` where it has a public constructor. Like Kahlua, it is put at the class's
--- full name (`zombie.scripting.objects.ItemKey.Food`, tables built along the way) and, where only one exposed class
--- has its simple name, at that global too.
function D.class(name, stubs)
    local c = class(name)
    local function static(key)
        return c.statics[key] or (key == "new" and c.constructible)
    end
    local meta = {
        __index = function(_, key)
            if static(key) then
                return function()
                    fail(name .. "." .. key .. " was called, but this double does not stub it")
                end
            end
            return nil
        end,
        __newindex = function(t, key, value)
            if type(key) ~= "string" then
                fail("a static of " .. name .. " is named by a string, not a " .. type(key))
            end
            if static(key) then
                rawset(t, key, stub(value))
            elseif c.fields[key] or not c.checked then
                rawset(t, key, value)
            else
                fail(name .. " has no static method or field " .. key)
            end
        end,
    }
    local parent, parts = _G, {}
    for part in gmatch(c.java, "[^/$]+") do
        parts[#parts + 1] = part
    end
    for i = 1, #parts - 1 do
        local next_table = rawget(parent, parts[i])
        if type(next_table) ~= "table" then
            next_table = {}
            rawset(parent, parts[i], next_table)
        end
        parent = next_table
    end
    -- A table already built here (for a class nested in this one) becomes this class's table.
    local holder = rawget(parent, parts[#parts])
    if type(holder) ~= "table" then
        holder = {}
    end
    setmetatable(holder, meta)
    rawset(parent, parts[#parts], holder)
    for key, value in pairs(stubs or {}) do
        holder[key] = value
    end
    if c.unique then
        _G[c.simple] = holder
    end
    return holder
end

--- Set the game's global `name` to `value`: the game must have a global of that name.
function D.stub(name, value)
    if type(name) ~= "string" or not api.global(name) then
        fail("the game has no global " .. tostring(name) .. meant(api.closest("global", tostring(name))))
    end
    _G[name] = value
    return value
end

--- Every global function of the game this test has not defined raises when called, naming itself. (The globals the
--- game's Java sets as tables, `Events` among them, are left for the test to stub.)
function D.strict()
    for _, name in ipairs(api.functions()) do
        if rawget(_G, name) == nil then
            _G[name] = function()
                fail(name .. " is the game's, but this test did not stub it")
            end
        end
    end
end

--- Whether `object` is a double of a class the game's instanceof answers true for by this name: its own, or one above
--- it that Kahlua exposes (a nested class named `Outer$Inner`, as the game names it).
function D.instanceof(object, name)
    local meta = type(object) == "userdata" and getmetatable(object)
    local java = type(meta) == "table" and rawget(meta, CLASS)
    if not java then
        return false
    end
    return class((gsub(java, "[/$]", "."))).instance_of[name] == true
end

--- The methods an instance of class `name` has, sorted.
function D.methods(name)
    local list = {}
    for m in pairs(class(name).methods) do
        list[#list + 1] = m
    end
    sort(list)
    return list
end

--- Whether class `name` has method `m`.
function D.has(name, m)
    return class(name).methods[m] == true
end

--- Whether every method of class `name` is known: false for a class with a supertype in neither the game's jar nor
--- its runtime, whose doubles take any method.
function D.checked(name)
    return class(name).checked
end

return D
