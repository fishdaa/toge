--!nonstrict
-- toge — launcher provider. `/toge <text>` asks the toge daemon for matches
-- through the `toge` CLI and lists them; activating a row opens it with
-- xdg-open (directories open in the file manager).
--
-- One search runs at a time. Keystrokes that arrive meanwhile only replace
-- `pendingQuery`, and the finished search starts the latest one, so a slow
-- query never queues a backlog. setResults echoes the query it answers, which
-- lets the host drop anything that is no longer current.
--
-- `toge --no-wait` exits with code 10 while the daemon is still loading or
-- indexing instead of blocking for up to 30 seconds; the provider then shows
-- the daemon's progress message and retries once a second.

local results = require("./results.luau")

local SEARCH_TIMEOUT_MS = 10000
local STATUS_TIMEOUT_MS = 8000
local RETRY_LIMIT = 120

local searching = false
local pendingQuery = nil
local latestQuery = nil
local retryQuery = nil
local retries = 0

local search
local showStatus

local function tr(key, subst)
    return noctalia.tr(key, subst)
end

local function ctx()
    return {
        tr = tr,
        decode = function(text)
            local value = noctalia.json.decode(text)
            return value
        end,
        home = noctalia.getenv("HOME"),
    }
end

local function configString(key, fallback)
    local value = noctalia.getConfig(key)
    if type(value) ~= "string" or noctalia.string.trim(value) == "" then
        return fallback
    end
    return noctalia.expandPath(noctalia.string.trim(value))
end

local function togeCommand()
    return configString("toge_command", "toge")
end

local function maxResults()
    local value = tonumber(noctalia.getConfig("max_results")) or 20
    return math.clamp(math.floor(value), 5, 100)
end

-- Releases through v0.4.1 install the GUI as `toge-slint`.
local function guiCommand()
    local gui = configString("gui_command", "toge-ui")
    if gui == "toge-ui" and not noctalia.commandExists(gui) then
        return "toge-slint"
    end
    return gui
end

-- The "Open in Toge" row needs `--query`, which `toge-slint` does not have.
local function canSearchInGui()
    local gui = guiCommand()
    return gui ~= "toge-slint" and noctalia.commandExists(gui)
end

-- What routes the launcher's text to this plugin, such as "/toge ".
local function prefix()
    local character = noctalia.getSetting("shell.launcher.provider_prefix")
    if type(character) ~= "string" or character == "" then
        character = "/"
    end
    return character .. "toge "
end

local function utilityRows()
    return results.utilityRows(tr, prefix(), noctalia.commandExists(guiCommand()))
end

-- Re-run `query` in a second if it is still what the user is looking at.
-- The launcher has no timer API, so `sleep 1` stands in for one.
local function scheduleRetry(query, rerun)
    if retryQuery == query or retries >= RETRY_LIMIT then
        return
    end
    retryQuery = query
    retries += 1
    noctalia.runAsync({ "sleep", "1" }, function()
        retryQuery = nil
        if latestQuery == query then
            rerun(query)
        end
    end, 3000)
end

showStatus = function(query, previousRow)
    local rows = utilityRows()
    local function publish(statusRow)
        local all = { statusRow }
        for _, row in ipairs(rows) do
            table.insert(all, row)
        end
        launcher.setResults(query, all)
    end
    if previousRow ~= nil then
        publish(previousRow)
    else
        launcher.setResults(query, rows)
    end
    noctalia.runAsync({ togeCommand(), "--status", "--json" }, function(result)
        if latestQuery ~= query then
            return
        end
        local row, notReady = results.statusRow(result, ctx())
        publish(row)
        if notReady then
            scheduleRetry(query, function(q)
                showStatus(q, row)
            end)
        else
            retries = 0
        end
    end, STATUS_TIMEOUT_MS)
end

search = function(query)
    if searching then
        pendingQuery = query
        return
    end
    local text = noctalia.string.trim(query)
    searching = true
    local argv = results.searchArgs(togeCommand(), text, maxResults(), noctalia.getConfig("default_sort"))
    local started = noctalia.runAsync(argv, function(result)
        searching = false
        local rows, notReady = results.fromCommand(result, ctx())
        if results.searched(result) and canSearchInGui() then
            table.insert(rows, results.openInTogeRow(text, tr))
        end
        launcher.setResults(query, rows)

        local nextQuery = pendingQuery
        pendingQuery = nil
        if nextQuery ~= nil and nextQuery ~= query then
            search(nextQuery)
        elseif notReady then
            scheduleRetry(query, search)
        else
            retries = 0
        end
    end, SEARCH_TIMEOUT_MS)
    if not started then
        searching = false
        launcher.setResults(query, {
            { id = "noop", title = tr("launcher.missing"), subtitle = tr("launcher.missing_subtitle"), glyph = "alert-triangle" },
        })
    end
end

function onQuery(query)
    latestQuery = query
    if noctalia.string.trim(query) == "" then
        showStatus(query)
        return
    end
    search(query)
end

local function reindex()
    noctalia.runAsync({ togeCommand(), "--reindex" })
    noctalia.notify(tr("title"), tr("launcher.reindex_started"))
end

local function open(path)
    if not noctalia.runAsync({ "xdg-open", path }) then
        return
    end
    -- For "Most opened" and `runcount:`. toge skips this while run history is
    -- turned off, and releases without the option refuse it, which is harmless.
    noctalia.runAsync({ togeCommand(), "--record-run", path })
end

function onActivate(id)
    local kind, value = results.parseId(id)
    if kind == "open" then
        open(value)
        return
    end
    if kind == "search" then
        -- Without a callback: Noctalia would stop the client after a time limit.
        noctalia.runAsync({ guiCommand(), "--query", value })
        return
    end
    if id == "reindex" then
        reindex()
        -- Keep the launcher open on the status view so progress is visible.
        launcher.setQuery(prefix())
        return
    end
    if id == "gui" then
        noctalia.runAsync({ guiCommand() })
        return
    end
    -- Informational rows keep the launcher open where it is.
    launcher.setQuery(prefix() .. (latestQuery or ""))
end

-- `noctalia msg plugin fishdaa/toge:launcher all reindex`
function onIpc(event, _payload)
    if event == "reindex" then
        reindex()
    end
end
