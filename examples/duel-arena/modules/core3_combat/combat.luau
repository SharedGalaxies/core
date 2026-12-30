-- Three pools, and whoever has one of them empty is down.

local hooks = require("sg.server.capability.double_hooks.v1")

local TABLE = "datatables/combat/combat_abilities.tab"
local POOLS = { "health", "action", "mind" }
local LEAST, MOST = 1.2e-38, 3.4e38    -- what a bar can show

-- What a galaxy's server says can be anything. Of numbers, NaN fails every comparison.
local function is_amount(value)
    return type(value) == "number" and value >= 0 and value <= MOST
end

local function read_most(sheet)
    if type(sheet) ~= "table" then
        return nil
    end
    local most = {}
    for _, pool in POOLS do
        if not is_amount(sheet[pool]) or sheet[pool] < LEAST then
            return nil
        end
        most[pool] = sheet[pool]
    end
    return most
end

local function is_ability(row)
    if type(row) ~= "table" or not table.find(POOLS, row.pool) then
        return false
    end
    for _, pool in POOLS do
        if not is_amount(row[`{pool}_cost`] or 0) then
            return false
        end
    end
    return is_amount(row.damage) and is_amount(row.range) and is_amount(row.speed)
end

local function text_or_nil(value)
    return if type(value) == "string" then value else nil
end

local function read_sheet(who)
    local state = who.state
    if state.most or state.is_reading_sheet then
        return
    end
    state.is_reading_sheet = pcall(hooks.call, who, "ham.sheet", {}, function(sheet, failed)
        state.is_reading_sheet = false
        if state.most then
            return
        end
        local most = read_most(sheet)
        if not most then
            print(`no sheet of {who.name}: {failed or "it is malformed"}`)
            return
        end
        state.most, state.left = most, table.clone(most)
    end)
end

space.on("visitor.entered", function(event)
    read_sheet(event.visitor)
end)

-- What is left of each pool and the most it holds, or nil if the galaxy has yet to tell.
space.define("pools", function(question)
    local state = question.data.who.state
    if not state.most then
        read_sheet(question.data.who)
        return nil
    end
    return { left = state.left, most = state.most }
end)

-- A fight begins or ends with everything full. An ability that still waits for its row belongs to
-- the fight before.
space.define("restore", function(question)
    local who = question.data.who
    local state = who.state
    if state.request then
        state.request:cancel()
        state.request = nil
    end
    state.generation = (state.generation or 0) + 1
    state.ready_at = 0
    state.left = state.most and table.clone(state.most)
    hooks.call(who, "ham.restore", {})
end)

space.define("wound", function(question)
    local left, pool = question.data.who.state.left, question.data.pool
    left[pool] = math.max(0, left[pool] - question.data.points)
end)

-- Uses an ability. If it can be used, `performed` tells what comes of it, and otherwise `failed`
-- tells why.
space.define("perform", function(question)
    local by, ability = question.data.by, question.data.ability
    local state = by.state
    local function fail(why)
        pcall(space.emit, "failed", { by = by, why = why })
    end

    if not state.left or state.request or space.time() < (state.ready_at or 0) then
        fail("You are not ready yet.")
        return
    end
    local generation = state.generation
    local asked, request = pcall(hooks.table, by, TABLE, ability, function(row, failed)
        if state.generation ~= generation then
            return
        end
        state.request = nil
        if failed or not is_ability(row) then
            fail(`You cannot use {ability} here.`)
            return
        elseif question.data.distance > row.range then
            fail("You are too far away.")
            return
        end
        for _, pool in POOLS do
            if (row[`{pool}_cost`] or 0) >= state.left[pool] then
                fail(`You have too little {pool} for that.`)
                return
            end
        end
        for _, pool in POOLS do
            state.left[pool] -= row[`{pool}_cost`] or 0
        end
        state.ready_at = space.time() + row.speed
        space.emit("performed", {
            by = by, ability = ability, pool = row.pool, points = row.damage,
            animation = text_or_nil(row.animation), effect = text_or_nil(row.effect),
        })
    end)
    if asked then
        state.request = request
    else
        fail(`You cannot use {ability} right now.`)
    end
end)
