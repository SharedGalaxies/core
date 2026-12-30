-- Core3: an ability hurts one of three pools and costs from all of them. Its module works that out
-- from the galaxy's table, and the galaxy runs nothing.

local MODULE = "core3.server.script.combat.v1"

local core3 = { module = MODULE }

function core3.bars(who)
    local pools = space.ask(MODULE .. "/pools", { who = who }, nil)
    if not pools then
        return nil
    end
    local bars = {}
    for _, name in { "health", "action", "mind" } do
        local left, most = pools.left[name], pools.most[name]
        table.insert(bars, { name = name, left = left, most = most, is_vital = true })
    end
    return bars
end

function core3.restore(who)
    space.ask(MODULE .. "/restore", { who = who })
end

-- Takes `share` of a pool, and returns the damage in the numbers of Core3. What other galaxies do
-- hurts the health.
function core3.suffer(who, share, pool)
    pool = pool or "health"
    local pools = space.ask(MODULE .. "/pools", { who = who })
    local points = math.round(pools.most[pool] * share)
    space.ask(MODULE .. "/wound", { who = who, pool = pool, points = points })
    return points
end

function core3.use(by, who, ability)
    if who then
        space.ask(MODULE .. "/perform", {
            by = by, ability = ability, distance = space.distance(by, who) or 1000,
        })
    end
    return false
end

function core3.listen(on_hit, on_failed)
    space.on(MODULE .. "/performed", function(event)
        local hit = event.data
        local pools = space.ask(MODULE .. "/pools", { who = hit.by }, nil)
        local most = pools and pools.most[hit.pool]
        if not most then
            return
        end
        on_hit{
            by = hit.by, ability = hit.ability, pool = hit.pool,
            share = hit.points / most,
            animation = hit.animation, effect = hit.effect,
        }
    end)
    space.on(MODULE .. "/failed", function(event)
        on_failed(event.data.by, event.data.why)
    end)
end

return core3
