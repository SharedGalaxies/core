-- What the rules of a duel are made with:
--
--     local duel = require("sg.server.script.duel_arena.v1")
--     duel.offer{
--         id = script.package,
--         name = "First to three",
--         start = function(match) end,            -- the countdown is over
--         command = function(match, by, input) return false end,
--         leader = function(match) end,           -- who wins if the time runs out, or nil
--         finish = function(match) end,           -- optional
--         may_fight = function(who) end,          -- optional: why they cannot, or nil
--     }
--
-- `command` is asked about whatever a fighter uses, and answers as in `visitor.command`. `input` has
-- the `command`, its `tags` and `args`, and as `target` the opponent if it was aimed at them.

local display = require("sg.shared.capability.gameplay_display.v1")
local scene = require("sg.shared.capability.scene.v1")

local ARENA = "sg.server.script.duel_arena.v1"

local duel = { id = ARENA }

local function is_here(who)
    return who:position() ~= nil
end

-- Calls `action(...)`, which arranges something with `who` that fails for whoever has just left, such
-- as rules for them. Then it does nothing instead of ending the script that is just taking the duel
-- apart. What only shows something needs no such care.
function duel.with(who, action, ...)
    if not is_here(who) then
        return nil
    end
    local done, result = pcall(action, ...)
    if not done and is_here(who) then
        error(result, 0)
    end
    return if done then result else nil
end

-- Calls `action(...)`, which the rest does not depend on. If it fails, as everything does that shows
-- something while the package does too much at once, that is logged and the script goes on. Returns
-- whether it worked, and the result if it did.
function duel.try(action, ...)
    local done, result = pcall(action, ...)
    if not done then
        pcall(print, result)
    end
    return done, if done then result else nil
end

function duel.fly_text(who, text, color, to)
    duel.try(display.fly_text, who, text, { color = color, to = to })
end

-- Nothing is shown of a blow once either of the two has left.
function duel.strike(blow)
    duel.try(display.act, blow)
end

-- A duel that is going on. Whatever is set up through it ends with it.
local Match = {}
Match.__index = Match

function Match.has(match, who)
    return who == match.fighters[1] or who == match.fighters[2]
end

function Match.other(match, who)
    return match.fighters[if who == match.fighters[1] then 2 else 1]
end

function Match.after(match, seconds, action)
    table.insert(match.handles, space.after(seconds, function()
        if not match.over then
            action()
        end
    end))
end

function Match.every(match, seconds, action)
    table.insert(match.handles, space.every(seconds, function()
        if not match.over then
            action()
        end
    end))
end

-- The same rules for both fighters, and for nobody else.
function Match.rules(match, rules)
    local hooks = require("sg.server.capability.double_hooks.v1")
    for _, who in match.fighters do
        table.insert(match.handles, duel.with(who, hooks.add_rules, rules, who))
    end
end

function Match.spawn(match, object)
    local spawned = scene.spawn(object)
    table.insert(match.objects, spawned)
    return spawned
end

function Match.remove(match, object)
    for number, spawned in match.objects do
        if spawned == object then
            table.remove(match.objects, number)
            scene.remove(object)
            return
        end
    end
end

-- Game clients have bars for `health`, `action` and `mind`.
function Match.bar(match, who, name, current, maximum)
    match.bars[who.id][name] = true
    duel.try(display.set_attribute, who, name, current, maximum)
end

function Match.state(match, who, name, state)
    match.states[who.id][name] = true
    duel.try(display.set_state, who, name, state)
end

function Match.clear_state(match, who, name)
    if match.states[who.id][name] then
        match.states[who.id][name] = nil
        duel.try(display.clear_state, who, name)
    end
end

-- Ends the duel. `reason` is a sentence, and without a `winner` it is a draw.
function Match.finish(match, winner, reason)
    if not match.over then
        match.over = true
        space.ask(ARENA .. "/finish", { match = match.id, winner = winner, reason = reason })
    end
end

-- `ring` has the place of its middle and its `radius`.
local function begin(started)
    local fighters = started.fighters
    local match = {
        id = started.match, fighters = fighters, ring = started.ring, over = false,
        handles = {}, objects = {}, bars = {}, states = {},
    }
    for _, who in fighters do
        match.bars[who.id], match.states[who.id] = {}, {}
    end
    return setmetatable(match, Match)
end

local function clean_up(match)
    match.over = true
    for _, handle in match.handles do
        handle:cancel()
    end
    for _, object in match.objects do
        duel.try(scene.remove, object)
    end
    for _, who in match.fighters do
        for name in match.bars[who.id] do
            duel.try(display.clear_attribute, who, name)
        end
        for name in match.states[who.id] do
            duel.try(display.clear_state, who, name)
        end
    end
end

function duel.offer(rules)
    local match = nil

    local function take_apart()
        local ended = match
        match = nil
        clean_up(ended)
        if rules.finish then
            duel.try(rules.finish, ended)
        end
    end

    space.define("may_fight", function(question)
        return rules.may_fight and rules.may_fight(question.data.who)
    end)
    space.define("command", function(question)
        local input = question.data
        if match and not match.over and match.id == input.match then
            return rules.command(match, input.by, input)
        end
        return false
    end)
    space.define("leader", function(question)
        return match and match.id == question.data.match and rules.leader(match)
    end)

    space.on(ARENA .. "/started", function(event)
        if event.data.rules ~= rules.id then
            return
        end
        if match then
            take_apart()    -- the arena has yet to get through that it ended
        end
        match = begin(event.data)
        if not duel.try(rules.start, match) then
            match:finish(nil, "Something is wrong with the rules.")
        end
    end)
    space.on(ARENA .. "/ended", function(event)
        if match and match.id == event.data.match then
            take_apart()
        end
    end)

    space.ask(ARENA .. "/offer", { rules = rules.id, name = rules.name })
end

return duel
