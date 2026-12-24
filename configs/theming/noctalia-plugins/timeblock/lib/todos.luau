-- todos.luau — pure logic for today's checklist (no noctalia.* calls).
-- Every function returns a new list and leaves its input untouched.
local todos = {}

export type Todo = {
    id: string,
    text: string,
    done: boolean,
}

local function trim(s: string): string
    return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function copy(list: {Todo}): {Todo}
    local out = {}
    for _, t in ipairs(list) do
        table.insert(out, { id = t.id, text = t.text, done = t.done })
    end
    return out
end

-- Clean up a decoded JSON value. Drops entries without usable text.
function todos.normalize(raw: any, newId: () -> string): {Todo}
    local out = {}
    if type(raw) ~= "table" then
        return out
    end
    for _, t in ipairs(raw) do
        if type(t) == "table" and type(t.text) == "string" then
            local text = trim(t.text)
            if text ~= "" then
                table.insert(out, {
                    id = (type(t.id) == "string" and t.id ~= "") and t.id or newId(),
                    text = text,
                    done = t.done == true,
                })
            end
        end
    end
    return out
end

function todos.add(list: {Todo}, text: string, newId: () -> string): {Todo}
    local out = copy(list)
    local clean = trim(text)
    if clean ~= "" then
        table.insert(out, { id = newId(), text = clean, done = false })
    end
    return out
end

function todos.toggle(list: {Todo}, id: string): {Todo}
    local out = copy(list)
    for _, t in ipairs(out) do
        if t.id == id then
            t.done = not t.done
            break
        end
    end
    return out
end

function todos.rename(list: {Todo}, id: string, text: string): {Todo}
    local out = copy(list)
    local clean = trim(text)
    if clean == "" then
        return out
    end
    for _, t in ipairs(out) do
        if t.id == id then
            t.text = clean
            break
        end
    end
    return out
end

function todos.remove(list: {Todo}, id: string): {Todo}
    local out = {}
    for _, t in ipairs(list) do
        if t.id ~= id then
            table.insert(out, { id = t.id, text = t.text, done = t.done })
        end
    end
    return out
end

return todos
