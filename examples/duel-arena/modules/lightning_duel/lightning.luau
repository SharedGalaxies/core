local scene = require("sg.shared.capability.scene.v1")
local duel = require("sg.server.script.duel_arena.v1")
local options = require("./options.json")

local HIT = script.package .. "/hit"
local REACH = 6           -- metres
local PAUSE = 1           -- seconds between strikes
local GUARD = 1.5         -- how long a crouch parries
local GUARD_REST = 4      -- from one parry to the next
-- The effects of the ability itself, `pl_force_lightning_*`, are only heard. This one is seen as well.
local LIGHTNING = "clienteffect/trap_electric_01.cef"
local BLUE, GOLD = 0x66CCFF, 0xFFCC00

local HOW = `Ranged attacks do nothing here. Strike with any melee attack from up to {REACH} metres, and crouch just before you are hit.`

local match = nil
local fighters = {}       -- by id: { points, ready_at, guarded_until, guard_at }

-- What a strike does. Others can decide this question, and change or replace the answer.
space.define("hit", function(question)
    local by, who = question.data.by, question.data.who
    if question.data.is_parried then
        return {
            target = by, damage = 1, text = "Parried! -1", color = GOLD,
            reaction = "get_hit_medium", effect = "clienteffect/pl_force_absorb_hit.cef",
        }
    end
    return {
        target = who, damage = 1, text = "-1", color = BLUE,
        reaction = "get_hit_medium",
        effect = LIGHTNING,
    }
end)

local function strike(by, who)
    local striker, struck = fighters[by.id], fighters[who.id]
    local now = space.time()
    if now < striker.ready_at then
        return
    elseif (space.distance(by, who) or math.huge) > REACH then
        scene.tell(by, "You are too far away.")
        return
    end
    striker.ready_at = now + PAUSE

    local hit = space.ask(HIT, { by = by, who = who, is_parried = now < struck.guarded_until })
    duel.strike{
        actor = by, target = who, animation = "force_lightning",
        effect = LIGHTNING,
        reaction = if hit.target == who then hit.reaction else "force_absorb",
    }
    if hit.target == by then
        duel.strike{
            actor = who, target = by, animation = "force_push",
            reaction = hit.reaction, effect = hit.effect,
        }
    end
    duel.fly_text(hit.target, hit.text, hit.color)
    if hit.damage > 0 then
        local hurt = fighters[hit.target.id]
        hurt.points = math.max(0, hurt.points - hit.damage)
        match:bar(hit.target, "health", hurt.points)
        if hurt.points == 0 then
            match:finish(match:other(hit.target), `{hit.target.name} is out of points.`)
        end
    end
end

space.on("visitor.posture", function(event)
    local who, now = event.visitor, space.time()
    if not match or match.over or not match:has(who) then
        return
    end
    local fighter = fighters[who.id]
    if event.data.posture ~= "crouched" then
        fighter.guarded_until = 0
        match:clear_state(who, "guard")
    elseif now >= fighter.guard_at then
        fighter.guarded_until, fighter.guard_at = now + GUARD, now + GUARD_REST
        match:state(who, "guard", { label = "On guard", seconds = GUARD })
        duel.fly_text(who, "On guard", GOLD)
    end
end)

duel.offer{
    id = script.package,
    name = "Force lightning",

    start = function(started)
        match, fighters = started, {}
        match:rules{
            { tags = { "ranged" }, block = true, notice = "Ranged attacks do nothing here. Get close and use a melee attack." },
            { suppress = { "damage" }, suppress_fly_text = true },
        }
        for _, who in match.fighters do
            fighters[who.id] = { points = options.points, ready_at = 0, guarded_until = 0, guard_at = 0 }
            match:bar(who, "health", options.points, options.points)
        end
        duel.try(scene.tell, match.fighters, HOW)
    end,

    -- Whatever it was, the galaxy does nothing of it.
    command = function(_, by, input)
        if input.target then
            strike(by, input.target)
        end
        return false
    end,

    leader = function()
        local one, two = match.fighters[1], match.fighters[2]
        local first, second = fighters[one.id].points, fighters[two.id].points
        if first == second then
            return nil
        end
        return if first > second then one else two
    end,

    finish = function()
        match = nil
    end,
}
