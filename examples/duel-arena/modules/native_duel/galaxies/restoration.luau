-- Restoration: one health to lose. Its server runs the abilities.

local MODULE = "restoration.server.script.combat.v1"

local restoration = { module = MODULE }

-- Nil if the galaxy has yet to tell. Whoever has a vital bar empty is down.
function restoration.bars(who)
    local sheet = space.ask(MODULE .. "/sheet", { who = who }, nil)
    return sheet and {
        { name = "health", left = sheet.health, most = sheet.max_health, is_vital = true },
        { name = "action", left = sheet.action, most = sheet.max_action },
    }
end

function restoration.restore(who)
    space.ask(MODULE .. "/restore", { who = who })
end

-- Takes `share` of all the health, and returns the damage in the numbers of Restoration.
function restoration.suffer(who, share)
    local sheet = space.ask(MODULE .. "/sheet", { who = who })
    local damage = math.round(sheet.max_health * share)
    space.ask(MODULE .. "/suffer", { who = who, damage = damage })
    return damage
end

-- What to answer when `by` uses an ability on `who`, or on nobody else.
function restoration.use(by, who, ability)
    return true
end

-- `on_hit` gets how much of someone like the attacker the hit would take, from 0 to 1.
function restoration.listen(on_hit)
    space.on(MODULE .. "/landed", function(event)
        local hit = event.data
        local sheet = space.ask(MODULE .. "/sheet", { who = hit.by }, nil)
        if not sheet then
            return
        end
        on_hit{
            by = hit.by, ability = hit.ability, critical = hit.critical,
            share = hit.damage / sheet.max_health,
            is_shown = true,    -- to those whose galaxy ran the ability
        }
    end)
end

return restoration
