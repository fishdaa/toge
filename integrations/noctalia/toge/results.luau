--!nonstrict
-- Turns `toge` CLI results into launcher rows. Kept free of host globals so it
-- can be exercised by tests/results_test.luau with a stub `tr` and JSON decoder.

local M = {}

-- Exit codes documented by `toge --help` / toge/src/main.rs.
M.EXIT_OK = 0
M.EXIT_BAD_ARGS = 2
M.EXIT_NO_RESULTS = 9
M.EXIT_NOT_READY = 10
M.EXIT_NOT_FOUND = 127

-- First toge release with --json, --no-wait and `--`.
M.MIN_TOGE_VERSION = "0.3.0"

-- Values of the default_sort setting, and the direction that puts the most
-- useful results first. `toge` alone would sort names from Z to A. "none" is not here:
-- it keeps the order of toge, like an empty value.
local SORTS = {
    ["name"] = "name-asc",
    ["modified"] = "modified-desc",
    ["recent-change"] = "recent-change-desc",
    ["run-count"] = "run-count-desc",
    ["size"] = "size-desc",
}

-- The searches behind the rows for an empty query.
M.RECENT_CHANGES = "rc: sort:recent-change-desc"
M.MOST_OPENED = "runcount: sort:run-count-desc"

local EXT_GLYPHS = {
    pdf = "file-type-pdf",
    txt = "file-text",
    md = "file-text",
    doc = "file-word",
    docx = "file-word",
    odt = "file-word",
    xls = "file-spreadsheet",
    xlsx = "file-spreadsheet",
    ods = "file-spreadsheet",
    csv = "file-spreadsheet",
    zip = "file-zip",
    tar = "file-zip",
    gz = "file-zip",
    xz = "file-zip",
    zst = "file-zip",
    ["7z"] = "file-zip",
    png = "photo",
    jpg = "photo",
    jpeg = "photo",
    gif = "photo",
    webp = "photo",
    svg = "photo",
    mp3 = "music",
    flac = "music",
    ogg = "music",
    wav = "music",
    mp4 = "movie",
    mkv = "movie",
    webm = "movie",
    mov = "movie",
    rs = "file-code",
    lua = "file-code",
    luau = "file-code",
    py = "file-code",
    js = "file-code",
    ts = "file-code",
    c = "file-code",
    h = "file-code",
    cpp = "file-code",
    go = "file-code",
    sh = "file-code",
    toml = "file-code",
    json = "file-code",
    yaml = "file-code",
    yml = "file-code",
}

function M.glyphFor(entry)
    if entry.is_dir then
        return "folder"
    end
    return EXT_GLYPHS[string.lower(entry.ext or "")] or "file"
end

-- Replace a leading $HOME with ~ so subtitles stay short.
function M.shortenHome(path, home)
    if home == nil or home == "" or path == nil then
        return path
    end
    if path == home then
        return "~"
    end
    if string.sub(path, 1, #home + 1) == home .. "/" then
        return "~" .. string.sub(path, #home + 1)
    end
    return path
end

-- Whether `query` says itself how to sort. Quoted text is searched for as it is.
function M.hasSort(query)
    local unquoted = string.gsub(query, '"[^"]*"?', '""')
    for word in string.gmatch(string.lower(unquoted), "%S+") do
        if string.sub(word, 1, 5) == "sort:" then
            return true
        end
    end
    return false
end

-- Arguments of the search for `query`. It is one argument after `--`, so neither
-- a shell nor the option parser of toge reads it.
function M.searchArgs(command, query, maxResults, defaultSort)
    local args = { command, "--json", "--no-wait", "-n", tostring(maxResults) }
    local sort = SORTS[defaultSort or ""]
    if sort ~= nil and not M.hasSort(query) then
        table.insert(args, "--sort")
        table.insert(args, sort)
    end
    table.insert(args, "--")
    table.insert(args, query)
    return args
end

local function firstLine(text)
    if text == nil then
        return ""
    end
    local line = string.match(text, "[^\n]+") or ""
    -- The CLI prefixes its own errors; the row title already says it failed.
    line = string.gsub(line, "^toge: ", "")
    line = string.gsub(line, "^query failed: ", "")
    return line
end

-- Older toge releases reject the flags this plugin relies on (--json,
-- --no-wait, --) with exit code 2 and "unknown flag".
function M.isOutdated(result)
    return result.exitCode == M.EXIT_BAD_ARGS and string.find(result.stderr or "", "unknown flag", 1, true) ~= nil
end

local function outdatedRow(tr)
    return {
        id = "noop",
        title = tr("launcher.outdated"),
        subtitle = tr("launcher.outdated_subtitle", { version = M.MIN_TOGE_VERSION }),
        glyph = "alert-triangle",
    }
end

local function infoRow(id, title, subtitle, glyph)
    return { id = id, title = title, subtitle = subtitle, glyph = glyph or "info-circle" }
end

-- Rows for one `toge --json` run.
--   result: CommandResult from noctalia.runAsync
--   ctx:    { tr = fn(key, subst), decode = fn(str) -> value?, home = string? }
-- Returns rows, notReady (true when the daemon is still loading or indexing).
function M.fromCommand(result, ctx)
    local tr = ctx.tr
    if result.timedOut then
        return { infoRow("noop", tr("launcher.timed_out"), nil, "alert-triangle") }, false
    end

    local code = result.exitCode
    if code == M.EXIT_NOT_READY then
        local status = ctx.decode(firstLine(result.stdout))
        local message = status and status.message or nil
        return { infoRow("noop", tr("launcher.indexing"), message, "loader") }, true
    end
    if code == M.EXIT_NO_RESULTS then
        return { infoRow("noop", tr("launcher.no_results")) }, false
    end
    if code == M.EXIT_NOT_FOUND then
        return { infoRow("noop", tr("launcher.missing"), tr("launcher.missing_subtitle"), "alert-triangle") }, false
    end
    if M.isOutdated(result) then
        return { outdatedRow(tr) }, false
    end
    if code ~= M.EXIT_OK then
        return { infoRow("noop", tr("launcher.error"), firstLine(result.stderr), "alert-triangle") }, false
    end

    local entries = {}
    for line in string.gmatch(result.stdout or "", "[^\n]+") do
        -- A truncated final line fails to decode and is dropped.
        local entry = ctx.decode(line)
        if type(entry) == "table" and type(entry.path) == "string" then
            table.insert(entries, entry)
        end
    end

    local rows = {}
    for i, entry in ipairs(entries) do
        table.insert(rows, {
            id = "open:" .. entry.path,
            title = entry.name ~= "" and entry.name or entry.path,
            subtitle = M.shortenHome(entry.parent, ctx.home),
            glyph = M.glyphFor(entry),
            -- toge already ranked the matches; keep that order.
            score = #entries - i + 1,
        })
    end
    if #rows == 0 then
        table.insert(rows, infoRow("noop", tr("launcher.no_results")))
    end
    return rows, false
end

-- Whether toge ran the search. An "Open in Toge" row helps after no results and
-- after too many, but not when toge is missing or failed.
function M.searched(result)
    return not result.timedOut and (result.exitCode == M.EXIT_OK or result.exitCode == M.EXIT_NO_RESULTS)
end

-- Row that continues the search for `query` in the desktop client.
function M.openInTogeRow(query, tr)
    return {
        id = "search:" .. query,
        title = tr("launcher.open_in_toge_title"),
        subtitle = tr("launcher.open_in_toge_subtitle", { query = query }),
        glyph = "app-window",
        -- Below every result.
        score = -1,
    }
end

-- What selecting the row `id` asks for: "open" or "search", and with what.
function M.parseId(id)
    -- Paths may contain line breaks, which `.` matches too.
    local kind, value = string.match(id, "^(%l+):(.+)$")
    if kind == "open" or kind == "search" then
        return kind, value
    end
    return nil
end

-- Rows for the empty query. `prefix` is what routes a query to this plugin, and
-- `hasGui` whether the desktop client is installed.
function M.utilityRows(tr, prefix, hasGui)
    local rows = {
        {
            id = "noop",
            title = tr("launcher.hint_title"),
            subtitle = tr("launcher.hint_subtitle"),
            glyph = "search",
        },
        {
            id = "recent",
            title = tr("launcher.recent_title"),
            subtitle = tr("launcher.recent_subtitle"),
            glyph = "history",
            query = prefix .. M.RECENT_CHANGES,
        },
        {
            id = "opened",
            title = tr("launcher.opened_title"),
            subtitle = tr("launcher.opened_subtitle"),
            glyph = "star",
            query = prefix .. M.MOST_OPENED,
        },
        {
            id = "reindex",
            title = tr("launcher.reindex_title"),
            subtitle = tr("launcher.reindex_subtitle"),
            glyph = "refresh",
        },
    }
    if hasGui then
        table.insert(rows, {
            id = "gui",
            title = tr("launcher.gui_title"),
            subtitle = tr("launcher.gui_subtitle"),
            glyph = "app-window",
        })
    end
    return rows
end

-- Status row for the empty query, from `toge --status --json`.
-- Returns row, notReady (true while the daemon is still loading or indexing).
function M.statusRow(result, ctx)
    local tr = ctx.tr
    if result.timedOut or result.exitCode ~= M.EXIT_OK then
        if result.exitCode == M.EXIT_NOT_FOUND then
            return infoRow("noop", tr("launcher.missing"), tr("launcher.missing_subtitle"), "alert-triangle"), false
        end
        if M.isOutdated(result) then
            return outdatedRow(tr), false
        end
        return infoRow("noop", tr("launcher.error"), firstLine(result.stderr), "alert-triangle"), false
    end
    local status = ctx.decode(firstLine(result.stdout))
    if type(status) ~= "table" then
        return infoRow("noop", tr("launcher.error"), nil, "alert-triangle"), false
    end
    if status.ready then
        local subtitle = tr("launcher.status_ready", { count = status.indexed_count })
        return infoRow("noop", tr("launcher.status_title"), subtitle, "database"), false
    end
    return infoRow("noop", tr("launcher.indexing"), status.message, "loader"), true
end

return M
