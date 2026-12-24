-- Runs launcher.luau against a stub of Noctalia: `luajit tests/launcher_test.lua`.
-- Luau's compound assignments are rewritten, so any Lua 5.1+ interpreter works.
local dir = (arg and arg[0] or ""):match("^(.*)/tests/") or "."

local failures = 0
local function check(name, cond, detail)
    if cond then
        print("ok   " .. name)
    else
        failures = failures + 1
        print("FAIL " .. name .. (detail ~= nil and (": " .. tostring(detail)) or ""))
    end
end

-- State of the stub, reset by `load`.
local commands, callbacks, installed, config, settings, published, launcherText

local function load()
    commands, callbacks, published = {}, {}, nil
    launcherText = nil
    installed = { ["toge-ui"] = true }
    config, settings = {}, {}

    local file = assert(io.open(dir .. "/launcher.luau"))
    local source = file:read("*a")
    file:close()
    source = source:gsub("(%w+) %+= (%w+)", "%1 = %1 + %2")

    local env = setmetatable({
        require = function()
            return dofile(dir .. "/results.luau")
        end,
        math = setmetatable({
            clamp = function(value, low, high)
                return math.max(low, math.min(high, value))
            end,
        }, { __index = math }),
        launcher = {
            setResults = function(query, rows)
                published = { query = query, rows = rows }
            end,
            setQuery = function(text)
                launcherText = text
            end,
        },
        noctalia = {
            tr = function(key)
                return key
            end,
            getenv = function()
                return "/home/u"
            end,
            getConfig = function(key)
                return config[key]
            end,
            getSetting = function(key)
                return settings[key]
            end,
            expandPath = function(path)
                return path
            end,
            commandExists = function(name)
                return installed[name] == true
            end,
            notify = function() end,
            string = {
                trim = function(text)
                    return (text:gsub("^%s+", ""):gsub("%s+$", ""))
                end,
            },
            json = {
                decode = function()
                    return { path = "/a/b", name = "b", parent = "/a", ext = "", is_dir = false }
                end,
            },
            runAsync = function(argv, callback)
                -- A string would go through a shell.
                assert(type(argv) == "table", "command is not a list of arguments")
                table.insert(commands, table.concat(argv, "|"))
                table.insert(callbacks, callback or false)
                return true
            end,
        },
    }, { __index = _G })

    local chunk
    if setfenv then
        chunk = assert(loadstring(source, "launcher.luau"))
        setfenv(chunk, env)
    else
        chunk = assert(loadstring or _G.load)(source, "launcher.luau", "t", env)
    end
    chunk()
    return env
end

local function finish(exitCode, stdout)
    callbacks[#callbacks]({ exitCode = exitCode, stdout = stdout or "", stderr = "", timedOut = false })
end

local function lastRow()
    return published.rows[#published.rows]
end

do
    local env = load()
    config.default_sort = "modified"
    env.onQuery(" ext:pdf ")
    check("search with the default sort", commands[1] == "toge|--json|--no-wait|-n|20|--sort|modified-desc|--|ext:pdf", commands[1])
    finish(0, "{}\n")
    check("results, then open in toge", #published.rows == 2 and lastRow().id == "search:ext:pdf", lastRow().id)
    env.onActivate(lastRow().id)
    check("the query is one argument", commands[2] == "toge-ui|--query|ext:pdf", commands[2])
    check("the client has no time limit", callbacks[2] == false)
end

do
    local env = load()
    env.onActivate("open:/a b/$(id)")
    check("opened without a shell", commands[1] == "xdg-open|/a b/$(id)", commands[1])
    check("and counted", commands[2] == "toge|--record-run|/a b/$(id)", commands[2])
    check("the launcher closes", launcherText == nil)
end

do
    local env = load()
    env.onQuery("nothing")
    finish(9)
    check("open in toge after no results", lastRow().id == "search:nothing")
    env.onQuery("broken")
    finish(1)
    check("not after an error", lastRow().id == "noop")
    installed = { ["toge-slint"] = true }
    env.onQuery("old client")
    finish(9)
    check("not with a client that lacks --query", lastRow().id == "noop")
    installed = {}
    env.onQuery("no client")
    finish(9)
    check("not without a client", lastRow().id == "noop")
end

do
    local env = load()
    env.onQuery("")
    local queries = {}
    for _, row in ipairs(published.rows) do
        queries[row.id] = row.query
    end
    check("recent changes stay in the plugin", queries.recent == "/toge rc: sort:recent-change-desc", queries.recent)
    check("most opened stays in the plugin", queries.opened == "/toge runcount: sort:run-count-desc", queries.opened)
    env.onActivate("reindex")
    check("rebuilding shows the status", launcherText == "/toge ", launcherText)
    settings["shell.launcher.provider_prefix"] = "."
    env.onQuery("abc")
    env.onActivate("noop")
    check("another prefix character", launcherText == ".toge abc", launcherText)
end

if failures > 0 then
    print(failures .. " failure(s)")
    os.exit(1)
end
print("all passed")
