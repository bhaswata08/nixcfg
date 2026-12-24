local todos = require("../lib/todos")

local total, failed = 0, 0
local function check(desc: string, cond: boolean)
    total += 1
    if not cond then
        failed += 1
        print("FAIL: " .. desc)
    end
end

local n = 0
local function newId(): string
    n += 1
    return "t" .. n
end

-- normalize
check("normalize nil is empty", #todos.normalize(nil, newId) == 0)
check("normalize non-table is empty", #todos.normalize("x", newId) == 0)
local norm = todos.normalize({
    { id = "a", text = "one", done = true },
    { text = "no id" },
    { id = "b", text = "" },
    { id = "c", text = 5 },
    "junk",
    { id = "d", text = "  pad  ", done = "yes" },
}, newId)
check("normalize keeps 3 valid entries", #norm == 3)
check("normalize keeps id and done", norm[1].id == "a" and norm[1].done == true)
check("normalize assigns missing id", norm[2].id ~= nil and norm[2].id ~= "" and norm[2].text == "no id")
check("normalize non-bool done is false", norm[3].done == false)
check("normalize trims text", norm[3].text == "pad")

-- add
local l0 = {}
local l1 = todos.add(l0, "  buy milk ", newId)
check("add appends trimmed", #l1 == 1 and l1[1].text == "buy milk" and l1[1].done == false)
check("add does not mutate input", #l0 == 0)
check("add blank is unchanged", #todos.add(l1, "   ", newId) == 1)
local l2 = todos.add(l1, "call", newId)
check("add keeps order", l2[1].text == "buy milk" and l2[2].text == "call")

-- toggle
local id1 = l2[1].id
local t = todos.toggle(l2, id1)
check("toggle flips done", t[1].done == true)
check("toggle does not mutate input", l2[1].done == false)
check("toggle twice flips back", todos.toggle(t, id1)[1].done == false)
check("toggle unknown id is no-op", todos.toggle(l2, "nope")[1].done == false)

-- rename
local r = todos.rename(l2, id1, " eggs ")
check("rename trims and sets", r[1].text == "eggs")
check("rename blank is unchanged", todos.rename(l2, id1, "  ")[1].text == "buy milk")

-- remove
local rm = todos.remove(l2, id1)
check("remove drops item", #rm == 1 and rm[1].text == "call")
check("remove does not mutate input", #l2 == 2)

print(string.format("todos_test: %d/%d passed", total - failed, total))
if failed > 0 then
    error("todos tests failed")
end
