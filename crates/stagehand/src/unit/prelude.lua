-- stagehand's unit prelude, run in each test file's fresh state just before the file: Lua 5.1's `package` table and a
-- `require` that works as Lua 5.1's does, so a test can stub a module before requiring the code that uses it, in the
-- game's Kahlua as under Lua 5.1:
--   - a module already in `package.loaded` (any value but nil or false) is given back as it is;
--   - else `package.preload[name]` loads it, or else the first file one of `package.path`'s templates names (`?` the
--     name, its dots as folders, relative to the project's root), or else the first `<root>/<name>.lua` among the
--     roots stagehand was given;
--   - what the loader returns is kept in `package.loaded` (true when it returned nothing and set nothing itself);
--   - a module that requires itself while it loads stops with Lua 5.1's "loop or previous error" message.
--
-- `find` and `open` are stagehand's own: `find(name)` looks among the roots, `open(path)` at one file, and each gives
-- back the compiled chunk, or nil and where it looked.
local find, open = ...
local error, type, tostring, gsub, gmatch = error, type, tostring, string.gsub, string.gmatch

package = { path = "", cpath = "", loaded = { _G = _G }, preload = {} }
for _, name in ipairs({ "string", "table", "math", "coroutine", "os" }) do
    if _G[name] ~= nil then
        package.loaded[name] = _G[name]
    end
end

-- Marks a module while it loads, as Lua 5.1's sentinel does.
local LOADING = {}

local function search(name)
    local looked = "\n\tno field package.preload['" .. name .. "']"
    if type(package.path) == "string" then
        local file = gsub(gsub(name, "%.", "/"), "%%", "%%%%")
        for template in gmatch(package.path, "[^;]+") do
            local path = gsub(template, "%?", file)
            local chunk, missing = open(path)
            if chunk ~= nil then
                return chunk
            end
            looked = looked .. missing
        end
    end
    local chunk, missing = find(name)
    if chunk ~= nil then
        return chunk
    end
    error("module '" .. name .. "' not found:" .. looked .. missing, 3)
end

function require(name)
    if type(name) == "number" then
        name = tostring(name)
    end
    if type(name) ~= "string" then
        error("bad argument #1 to 'require' (string expected, got " .. type(name) .. ")", 2)
    end
    local loaded = package.loaded
    if loaded[name] == LOADING then
        error("loop or previous error loading module '" .. name .. "'", 2)
    end
    if loaded[name] then
        return loaded[name]
    end
    local loader = package.preload[name]
    if loader == nil then
        loader = search(name)
    end
    loaded[name] = LOADING
    local value = loader(name)
    if value ~= nil then
        loaded[name] = value
    end
    if loaded[name] == LOADING then
        loaded[name] = true
    end
    return loaded[name]
end
