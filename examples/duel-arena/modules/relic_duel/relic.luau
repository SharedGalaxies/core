-- Whoever stands at the relic alone scores a point each second. A hit does no harm, but whoever is
-- staggered by it neither scores nor strikes. Every now and then the relic bursts, which costs those
-- near it who are not down on the ground, and goes to another place. The crystal is a shield from one
-- hit or burst.

local scene = require("sg.shared.capability.scene.v1")
local duel = require("sg.server.script.duel_arena.v1")
local options = require("./options.json")

local TICK = 0.25
local HOLD_REACH = 2            -- metres
local STRIKE_REACH = 4
local BURST_REACH = 5
local CRYSTAL_REACH = 3
local STAGGER = 3               -- seconds
local STRIKE_PAUSE = 5
local WARNING = 3
local BURST_COST = 5
local SPOTS = { 0, -0.7, 0.7 }  -- from the middle of the ring to its edge, along x
local PURPLE, GREEN, RED = 0xCC66FF, 0x66FF66, 0xFF4040

local match = nil
local fighters = {}             -- by id: { score, staggered_until, ready_at, has_shield }
local relic, crystal = nil, nil
local spot = 1                  -- which of SPOTS the relic is at

local function next_spot()
    return spot % #SPOTS + 1
end

local function place_of(number)
    local ring = match.ring
    return { cell = ring.cell, x = ring.x + SPOTS[number] * ring.radius, y = ring.y, z = ring.z }
end

local function is_staggered(who)
    return space.time() < fighters[who.id].staggered_until
end

local function show_score(who)
    match:bar(who, "action", math.floor(fighters[who.id].score), options.goal)
end

-- Takes the shield of someone who has one, or staggers them. Returns whether they are staggered.
local function stagger(who, text)
    local fighter = fighters[who.id]
    if fighter.has_shield then
        fighter.has_shield = false
        match:clear_state(who, "shield")
        duel.fly_text(who, "Shielded", GREEN)
        return false
    end
    fighter.staggered_until = space.time() + STAGGER
    match:state(who, "staggered", { label = "Staggered", seconds = STAGGER })
    duel.fly_text(who, text, RED)
    return true
end

local function put_crystal()
    crystal = match:spawn{
        template = "object/tangible/component/weapon/lightsaber/shared_lightsaber_module_force_crystal.iff",
        name = "Shield Crystal",
        use_label = "Take",
        position = place_of(next_spot()),
    }
    crystal:on("object.used", function(event)
        local who = event.visitor
        if not match or match.over or not match:has(who) then
            return
        elseif is_staggered(who) or (space.distance(who, crystal) or math.huge) > CRYSTAL_REACH then
            scene.tell(who, "You cannot reach it.")
            return
        end
        fighters[who.id].has_shield = true
        match:state(who, "shield", { label = "Shielded" })
        match:remove(crystal)
        crystal = nil
    end)
end

local function strike(by, who)
    local striker = fighters[by.id]
    if is_staggered(by) or space.time() < striker.ready_at then
        return
    elseif (space.distance(by, who) or math.huge) > STRIKE_REACH then
        scene.tell(by, "You are too far away.")
        return
    end
    striker.ready_at = space.time() + STRIKE_PAUSE
    duel.strike{
        actor = by, target = who, animation = "force_push",
        reaction = "get_hit_medium", effect = "clienteffect/pl_force_push.cef",
    }
    stagger(who, "Staggered")
end

local function score()
    local holders = {}
    for _, who in match.fighters do
        local distance = space.distance(who, relic)
        if distance and distance <= HOLD_REACH and not is_staggered(who) then
            table.insert(holders, who)
        end
    end
    if #holders ~= 1 then
        return    -- nobody has it, or they are still fighting over it
    end
    local holder = holders[1]
    local fighter = fighters[holder.id]
    local before = math.floor(fighter.score)
    fighter.score += TICK
    if math.floor(fighter.score) > before then
        show_score(holder)
        duel.fly_text(holder, "+1", PURPLE)
        if fighter.score >= options.goal then
            match:finish(holder, "The relic is theirs.")
        end
    end
end

local function burst()
    duel.try(scene.play_effect, "clienteffect/pl_force_destruction.cef", { from = relic })
    for _, who in match.fighters do
        local distance, posture = space.distance(who, relic), who:posture()
        local is_down = posture == "crouched" or posture == "prone"
        if distance and distance <= BURST_REACH and not is_down and stagger(who, `-{BURST_COST}`) then
            local fighter = fighters[who.id]
            fighter.score = math.max(0, fighter.score - BURST_COST)
            show_score(who)
        end
    end
    spot = next_spot()
    scene.move(relic, place_of(spot))
    if crystal then
        match:remove(crystal)
        crystal = nil
    end
    put_crystal()
end

-- What comes next is set up first, so that it comes even if something fails now.
local function wait_for_burst()
    match:after(math.max(0, options.burst_seconds - WARNING), function()
        match:after(WARNING, function()
            wait_for_burst()
            burst()
        end)
        duel.try(scene.say, relic, "The relic trembles. Get down!")
    end)
end

duel.offer{
    id = script.package,
    name = "Hold the relic",

    start = function(started)
        match, fighters, spot = started, {}, 1
        match:rules{ { suppress = { "damage" }, suppress_fly_text = true } }
        for _, who in match.fighters do
            fighters[who.id] = { score = 0, staggered_until = 0, ready_at = 0, has_shield = false }
            show_score(who)
        end
        relic = match:spawn{
            template = "object/tangible/jedi/shared_jedi_holocron_dark.iff",
            name = "Relic",
            position = place_of(spot),
        }
        put_crystal()
        match:every(TICK, score)
        wait_for_burst()
        local how = "Stand at the relic alone to score. A hit staggers your opponent."
        duel.try(scene.tell, match.fighters, how)
    end,

    command = function(_, by, input)
        if input.target then
            strike(by, input.target)
        end
        return false
    end,

    leader = function()
        local one, two = match.fighters[1], match.fighters[2]
        local first, second = fighters[one.id].score, fighters[two.id].score
        if first == second then
            return nil
        end
        return if first > second then one else two
    end,

    finish = function()
        match, relic, crystal = nil, nil, nil
    end,
}
