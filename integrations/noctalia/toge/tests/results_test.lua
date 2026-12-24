-- Unit tests for results.luau. The module sticks to the Lua 5.1 subset, so
-- any Lua 5.1+ interpreter runs this: `luajit tests/results_test.lua`.
local dir = (arg and arg[0] or ""):match("^(.*)/tests/") or "."
local results = dofile(dir .. "/results.luau")

local failures = 0
local function check(name, cond, detail)
    if cond then
        print("ok   " .. name)
    else
        failures = failures + 1
        print("FAIL " .. name .. (detail and (": " .. tostring(detail)) or ""))
    end
end

local fixtures = {
    ['{"path":"/home/u/docs/a.pdf","name":"a.pdf","parent":"/home/u/docs","ext":"pdf","is_dir":false}'] = {
        path = "/home/u/docs/a.pdf", name = "a.pdf", parent = "/home/u/docs", ext = "pdf", is_dir = false,
    },
    ['{"path":"/srv/src","name":"src","parent":"/srv","ext":"","is_dir":true}'] = {
        path = "/srv/src", name = "src", parent = "/srv", ext = "", is_dir = true,
    },
    ['{"status":"indexing","ready":false,"message":"Indexing 2/5: /home"}'] = {
        status = "indexing", ready = false, message = "Indexing 2/5: /home",
    },
    ['{"status":"ready","ready":true,"message":"","indexed_count":42}'] = {
        status = "ready", ready = true, message = "", indexed_count = 42,
    },
}
local ctx = {
    tr = function(key, subst)
        if subst and subst.count then
            return key .. "(" .. subst.count .. ")"
        end
        if subst and subst.version then
            return key .. "(" .. subst.version .. ")"
        end
        return key
    end,
    decode = function(text)
        return fixtures[text]
    end,
    home = "/home/u",
}

local function run(exitCode, stdout, stderr, timedOut)
    return { exitCode = exitCode, stdout = stdout or "", stderr = stderr or "", timedOut = timedOut or false }
end

do
    local out = '{"path":"/home/u/docs/a.pdf","name":"a.pdf","parent":"/home/u/docs","ext":"pdf","is_dir":false}\n'
        .. '{"path":"/srv/src","name":"src","parent":"/srv","ext":"","is_dir":true}\n'
        .. '{"path":"/trunc'
    local rows, notReady = results.fromCommand(run(0, out), ctx)
    check("rows parsed, truncated line dropped", #rows == 2, #rows)
    check("not ready flag off", notReady == false)
    check("open id carries path", rows[1].id == "open:/home/u/docs/a.pdf", rows[1].id)
    check("title is name", rows[1].title == "a.pdf")
    check("home shortened", rows[1].subtitle == "~/docs", rows[1].subtitle)
    check("pdf glyph", rows[1].glyph == "file-type-pdf", rows[1].glyph)
    check("folder glyph", rows[2].glyph == "folder")
    check("order kept by score", rows[1].score > rows[2].score)
end

do
    local rows, notReady = results.fromCommand(
        run(10, '{"status":"indexing","ready":false,"message":"Indexing 2/5: /home"}\n'), ctx)
    check("not ready row", rows[1].title == "launcher.indexing" and rows[1].subtitle == "Indexing 2/5: /home")
    check("not ready flag on", notReady == true)
end

do
    local rows = results.fromCommand(run(9), ctx)
    check("exit 9 is no results", rows[1].title == "launcher.no_results")
    rows = results.fromCommand(run(0, ""), ctx)
    check("empty output is no results", rows[1].title == "launcher.no_results")
    rows = results.fromCommand(run(127), ctx)
    check("missing binary", rows[1].title == "launcher.missing")
    rows = results.fromCommand(run(1, "", "query failed: invalid regex: (foo\n"), ctx)
    check("error subtitle strips prefix", rows[1].subtitle == "invalid regex: (foo", rows[1].subtitle)
    rows = results.fromCommand(run(2, "", "toge: unknown flag: --json\n"), ctx)
    check("old toge is reported as outdated", rows[1].title == "launcher.outdated", rows[1].title)
    check("outdated row names the minimum version", rows[1].subtitle == "launcher.outdated_subtitle(" .. results.MIN_TOGE_VERSION .. ")", rows[1].subtitle)
    rows = results.fromCommand(run(2, "", "toge: missing max-results value\n"), ctx)
    check("other bad-args errors stay generic", rows[1].title == "launcher.error")
    local statusOld = results.statusRow(run(2, "", "toge: unknown flag: --json\n"), ctx)
    check("status on old toge is outdated", statusOld.title == "launcher.outdated")
    rows = results.fromCommand(run(-1, "", "", true), ctx)
    check("timeout row", rows[1].title == "launcher.timed_out")
    for _, row in ipairs(rows) do
        check("info rows are inert", row.id == "noop")
    end
end

do
    local row, readyRetry = results.statusRow(run(0, '{"status":"ready","ready":true,"message":"","indexed_count":42}\n'), ctx)
    check("status ready row", row.subtitle == "launcher.status_ready(42)", row.subtitle)
    check("status ready no retry", readyRetry == false)
    local notReady
    row, notReady = results.statusRow(run(0, '{"status":"indexing","ready":false,"message":"Indexing 2/5: /home"}\n'), ctx)
    check("status indexing row", row.title == "launcher.indexing")
    check("status indexing flags retry", notReady == true)
end

do
    local function args(query, sort)
        return table.concat(results.searchArgs("toge", query, 20, sort), "|")
    end
    check("no sort by default", args("a b", "") == "toge|--json|--no-wait|-n|20|--|a b", args("a b", ""))
    check("unset sort", args("a", nil) == "toge|--json|--no-wait|-n|20|--|a")
    check("none is no sort", args("a", "none") == "toge|--json|--no-wait|-n|20|--|a")
    check("unknown sort is ignored", args("a", "bogus") == "toge|--json|--no-wait|-n|20|--|a")
    for sort, value in pairs({
        name = "name-asc",
        modified = "modified-desc",
        ["recent-change"] = "recent-change-desc",
        ["run-count"] = "run-count-desc",
        size = "size-desc",
    }) do
        check("sort by " .. sort, args("a", sort) == "toge|--json|--no-wait|-n|20|--sort|" .. value .. "|--|a", args("a", sort))
    end
    for _, query in ipairs({ "a sort:name", "SORT:size a", 'x "a b" sort:path' }) do
        check("sort in the query wins: " .. query, not string.find(args(query, "size"), "--sort", 1, true))
    end
    for _, query in ipairs({ "resort:x", '"sort:name"', '"a sort:name b"', 'content:sort:x', '"sort:open' }) do
        check("no sort in the query: " .. query, results.hasSort(query) == false)
    end
    local query = "--reindex; $(touch /tmp/x) 'a' \"b\""
    local list = results.searchArgs("toge", query, 5, "size")
    check("query is the last single argument", list[#list] == query and list[#list - 1] == "--")
end

do
    local kind, value = results.parseId("open:/a/b:c\nd")
    check("open row", kind == "open" and value == "/a/b:c\nd", value)
    kind, value = results.parseId(results.openInTogeRow("ext:pdf $(id)", ctx.tr).id)
    check("search row", kind == "search" and value == "ext:pdf $(id)", value)
    for _, id in ipairs({ "noop", "reindex", "gui", "recent", "open:", "other:x" }) do
        check("no path in " .. id, results.parseId(id) == nil)
    end
    local rows = results.fromCommand(run(9), ctx)
    check("open in toge comes last", results.openInTogeRow("a", ctx.tr).score < (rows[1].score or 0))
    check("searched with results", results.searched(run(0)))
    check("searched without results", results.searched(run(9)))
    for _, code in ipairs({ 1, 2, 10, 127 }) do
        check("not searched: " .. code, not results.searched(run(code)))
    end
    check("not searched: timeout", not results.searched(run(0, "", "", true)))
end

do
    local function ids(hasGui)
        local list = {}
        for _, row in ipairs(results.utilityRows(ctx.tr, ".toge ", hasGui)) do
            table.insert(list, row.id)
        end
        return table.concat(list, " ")
    end
    check("rows for an empty query", ids(true) == "noop recent opened reindex gui", ids(true))
    check("no gui row without the gui", ids(false) == "noop recent opened reindex", ids(false))
    local rows = results.utilityRows(ctx.tr, ".toge ", false)
    check("recent changes query", rows[2].query == ".toge rc: sort:recent-change-desc", rows[2].query)
    check("most opened query", rows[3].query == ".toge runcount: sort:run-count-desc", rows[3].query)
    check("quick rows keep their sort", results.hasSort(rows[2].query) and results.hasSort(rows[3].query))
end

check("shortenHome leaves other prefixes", results.shortenHome("/home/uu/x", "/home/u") == "/home/uu/x")
check("shortenHome exact home", results.shortenHome("/home/u", "/home/u") == "~")

if failures > 0 then
    print(failures .. " failure(s)")
    os.exit(1)
end
print("all passed")
