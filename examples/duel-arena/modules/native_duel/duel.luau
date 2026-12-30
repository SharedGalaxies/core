-- A hit that would take a tenth of someone like the attacker takes a tenth of the opponent. That is
-- all that the galaxies have to agree on, and the question `<package>/hit` lets others change it.

local scene = require("sg.shared.capability.scene.v1")
local duel = require("sg.server.script.duel_arena.v1")
local options = require("./options.json")

local GALAXIES = { require("./galaxies/restoration"), require("./galaxies/core3") }
local HIT = script.package .. "/hit"
local RED, YELLOW = 0xFF4040, 0xFFCC00

local match = nil

local function galaxy_of(who)
    for _, galaxy in GALAXIES do
        if who:supports(galaxy.module) then
            return galaxy
        end
    end
    return nil
end

-- How much is left of what a fighter must not run out of, from 0 to 1.
local function strength(who)
    local least = 1
    for _, bar in galaxy_of(who).bars(who) do
        if bar.is_vital then
            least = math.min(least, bar.left / bar.most)
        end
    end
    return least
end

local function show_bars(who)
    for _, bar in galaxy_of(who).bars(who) do
        match:bar(who, bar.name, bar.left, bar.most)
    end
end

-- Those who do not have it from the attacker's galaxy already.
local function onlookers(hit)
    local others = {}
    for _, who in space.visitors() do
        if not hit.is_shown or who.galaxy ~= hit.by.galaxy then
            table.insert(others, who)
        end
    end
    return others
end

space.define("hit", function(question)
    return question.data.share
end)

local function on_hit(hit)
    if not match or match.over or not match:has(hit.by) then
        return
    end
    local who = match:other(hit.by)
    if who:position() == nil or hit.by:position() == nil then
        return
    end
    local share = space.ask(HIT, {
        by = hit.by, who = who, ability = hit.ability, share = hit.share,
    }, 0)
    -- Any package can have a say in it. NaN is the one number that is not equal to itself.
    if type(share) ~= "number" or share ~= share then
        return
    end
    share = math.clamp(share, 0, options.most_percent_per_hit / 100)
    local damage = galaxy_of(who).suffer(who, share, hit.pool)

    duel.strike{
        actor = hit.by, target = who,
        animation = hit.animation, reaction = "get_hit_medium", effect = hit.effect,
        to = onlookers(hit),
    }
    duel.fly_text(who, `-{damage}`, if hit.critical then YELLOW else RED)
    show_bars(hit.by)
    show_bars(who)
    if strength(who) <= 0 then
        match:finish(hit.by, `{who.name} is down.`)
    end
end

local function on_failed(by, why)
    if match and match:has(by) then
        scene.tell(by, why)
    end
end

for _, galaxy in GALAXIES do
    galaxy.listen(on_hit, on_failed)
end

duel.offer{
    id = script.package,
    name = "Your own abilities",

    may_fight = function(who)
        local galaxy = galaxy_of(who)
        if not galaxy then
            return "their galaxy has no combat module for duels."
        elseif not galaxy.bars(who) then
            return "their galaxy has yet to tell how strong they are. Try again in a moment."
        end
        return nil
    end,

    start = function(started)
        match = started
        -- Here, damage is what the bars of the duel say.
        match:rules{ { suppress = { "damage" }, suppress_fly_text = true } }
        for _, who in match.fighters do
            duel.with(who, galaxy_of(who).restore, who)
            show_bars(who)
        end
    end,

    command = function(_, by, input)
        return galaxy_of(by).use(by, input.target, input.command)
    end,

    leader = function()
        local one, two = match.fighters[1], match.fighters[2]
        if strength(one) == strength(two) then
            return nil
        end
        return if strength(one) > strength(two) then one else two
    end,

    finish = function(ended)
        match = nil
        for _, who in ended.fighters do
            duel.try(duel.with, who, galaxy_of(who).restore, who)
        end
    end,
}
