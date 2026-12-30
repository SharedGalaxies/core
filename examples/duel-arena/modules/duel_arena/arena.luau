-- The terminal, the ring, and what becomes of a duel from the challenge to the last cheer.

local hooks = require("sg.server.capability.double_hooks.v1")
local scene = require("sg.shared.capability.scene.v1")
local duel = require("./duel")
local options = require("./options.json")

local TICK = 0.25
local RETRY = 1    -- seconds until what must not be left out is tried again
local AT_REST = { { tags = { "combat" }, block = true, notice = "Challenge someone at the terminal to fight here." } }

local name = if string.find(options.name, "%S") then options.name else "Duel Terminal"

-- A scene can have both of them at other places, as objects with these ids.
local terminal = scene.find("duel_terminal") or scene.spawn{
    template = "object/tangible/furniture/all/shared_frn_all_data_terminal_free_s1.iff",
    name = name,
    use_label = "Duel",
    position = options.terminal,
}
local ring = scene.find("duel_ring")
ring = if ring then ring:position() else table.clone(options.ring)
ring.radius = options.ring_radius

local offers = {}       -- the rules to choose from: { id, name }
local invited = {}      -- by the visitor who was invited: { by, who, offer, window, timer }
local menus = {}        -- the window of the terminal that each visitor has open
local resting = {}      -- the rule for each visitor who is not fighting
local match = nil       -- { id, offer, fighters, phase, ends, ticking, ... }
local matches = 0

local function tell(who, text)
    duel.try(scene.tell, who, text)
end

local function announce(text)
    if options.announce == "nearby" then
        duel.try(scene.say, terminal, text)
    else
        duel.try(scene.tell, nil, text)
    end
end

local function is_in_ring(who)
    local distance = space.distance(who, ring)
    return distance ~= nil and distance <= ring.radius
end

local function is_fighter(who)
    return match ~= nil and (who == match.fighters[1] or who == match.fighters[2])
end

local function other(who)
    return match.fighters[if who == match.fighters[1] then 2 else 1]
end

local function is_fighting(who)
    return is_fighter(who) and match.phase == "fighting"
end

-- Nobody but the fighters uses anything of their double.
local function rest(who)
    if who.role ~= "participant" or resting[who.id] or is_fighting(who) then
        return
    end
    local done, rule = duel.try(duel.with, who, hooks.add_rules, AT_REST, who)
    if done then
        resting[who.id] = rule
    else
        space.after(RETRY, function()
            rest(who)
        end)
    end
end

local function rouse(who)
    if resting[who.id] then
        resting[who.id]:cancel()
        resting[who.id] = nil
    end
end

local function open_menu(who, window)
    if menus[who.id] then
        menus[who.id]:close()
    end
    menus[who.id] = who:open_window(window)
end

-- The match

local function clear_match()
    local ended = match
    match = nil
    ended.ticking:cancel()
    for _, who in ended.fighters do
        rest(who)
    end
end

-- The rules take their part of the duel down when they hear of it.
local function report_end(report)
    if not duel.try(space.emit, "ended", report) then
        space.after(RETRY, function()
            report_end(report)
        end)
    end
end

local function call_off(reason)
    clear_match()
    announce(`The duel is off. {reason}`)
end

local function finish(winner, reason)
    report_end{
        match = match.id, rules = match.offer.id, fighters = match.fighters,
        winner = winner, reason = reason,
    }
    clear_match()
    if winner then
        duel.try(scene.animate, winner, "celebrate")
        announce(`{winner.name} wins the duel. {reason}`)
    else
        announce(`The duel ends in a draw. {reason}`)
    end
end

local function start_fighting()
    -- Whoever would fight without rules stays at rest.
    local has_started = duel.try(space.emit, "started", {
        match = match.id, rules = match.offer.id, fighters = match.fighters, ring = ring,
    })
    if not has_started then
        call_off("It could not begin.")
        return
    end
    match.phase = "fighting"
    match.ends = space.time() + options.time_limit_seconds
    match.outside = {}
    for _, who in match.fighters do
        rouse(who)
    end
    announce("Fight!")
end

local function wait_for_both()
    local missing = nil
    for _, who in match.fighters do
        if not is_in_ring(who) then
            missing = who
        end
    end

    if missing and match.phase == "countdown" then
        match.phase = "gathering"
        tell(match.fighters, `{missing.name} left the ring. The countdown starts over.`)
    elseif match.phase == "gathering" and not missing then
        match.phase = "countdown"
        match.count = options.countdown_seconds
        match.next_count = space.time()
    end

    if match.phase == "gathering" then
        if space.time() >= match.ends then
            call_off(`{if missing then missing.name else "Someone"} did not come to the ring.`)
        end
    elseif space.time() >= match.next_count then
        if match.count <= 0 then
            start_fighting()
        else
            announce(`{match.count}...`)
            match.count -= 1
            match.next_count += 1
        end
    end
end

local function watch_fight()
    if space.time() >= match.ends then
        local _, leader = duel.try(space.ask, match.offer.id .. "/leader", { match = match.id }, nil)
        finish(if is_fighter(leader) then leader else nil, "Time is up.")
        return
    end
    local now, late = space.time(), {}
    for _, who in match.fighters do
        if is_in_ring(who) then
            match.outside[who.id] = nil
        elseif not match.outside[who.id] then
            match.outside[who.id] = now
            tell(who, `Get back into the ring within {options.leave_ring_seconds} seconds!`)
        elseif now - match.outside[who.id] >= options.leave_ring_seconds then
            table.insert(late, who)
        end
    end
    if #late == 2 then
        finish(nil, "Both left the ring.")
    elseif #late == 1 then
        finish(other(late[1]), `{late[1].name} left the ring.`)
    end
end

local function gather(offer, by, who)
    matches += 1
    match = {
        id = matches, offer = offer, fighters = { by, who },
        phase = "gathering", ends = space.time() + options.gather_seconds,
    }
    match.ticking = space.every(TICK, function()
        if match.phase == "fighting" then
            watch_fight()
        else
            wait_for_both()
        end
    end)
    announce(`{by.name} and {who.name} are about to duel: {offer.name}.`)
    tell(match.fighters, `Step into the ring within {options.gather_seconds} seconds.`)
end

-- Challenges

local function withdraw(invitation)
    if invited[invitation.who.id] == invitation then
        invited[invitation.who.id] = nil
        invitation.timer:cancel()
        invitation.window:close()
    end
end

-- What keeps these two from a duel, if anything.
local function obstacle(offer, by, who)
    if match then
        return "The ring is taken."
    end
    for _, fighter in { by, who } do
        if fighter:position() == nil then
            return `{fighter.name} is gone.`
        elseif fighter.role ~= "participant" then
            return `{fighter.name} is only watching.`
        end
        local why = space.ask(offer.id .. "/may_fight", { who = fighter }, nil)
        if why then
            return `{fighter.name} cannot fight by these rules: {why}`
        end
    end
    return nil
end

local function invite(offer, by, who)
    local why = obstacle(offer, by, who)
    if not why and invited[who.id] then
        why = `{who.name} has another challenge to answer.`
    end
    if why then
        tell(by, why)
        return
    end

    local invitation = { by = by, who = who, offer = offer }
    local _, window = duel.try(who.open_window, who, {
        kind = "message",
        title = "A challenge",
        prompt = `{by.name} challenges you to a duel: {offer.name}. Nothing of it follows you home.`,
        ok = "Accept",
        cancel = "Decline",
        on_answer = function(answer)
            if invited[who.id] ~= invitation then
                return
            end
            withdraw(invitation)
            if not answer.confirmed then
                tell(by, `{who.name} declines.`)
                return
            end
            why = obstacle(offer, by, who)
            if why then
                tell({ by, who }, why)
            else
                gather(offer, by, who)
            end
        end,
    })
    if not window then
        tell(by, `{who.name} cannot be asked right now.`)
        return
    end
    for _, earlier in table.clone(invited) do
        if earlier.by == by then
            withdraw(earlier)
        end
    end
    invitation.window = window
    invitation.timer = space.after(options.invitation_seconds, function()
        withdraw(invitation)
        tell(by, `{who.name} did not answer.`)
    end)
    invited[who.id] = invitation
    tell(by, `You challenge {who.name}.`)
end

local function choose_opponent(by, offer)
    local others, names = {}, {}
    for _, who in space.visitors() do
        if who ~= by and who.role == "participant" then
            table.insert(others, who)
            table.insert(names, who.name)
        end
    end
    if #others == 0 then
        tell(by, "There is nobody to challenge.")
        return
    end
    open_menu(by, {
        kind = "list",
        title = offer.name,
        prompt = "Whom do you challenge?",
        items = names,
        on_answer = function(answer)
            if answer.confirmed and others[answer.index] then
                invite(offer, by, others[answer.index])
            end
        end,
    })
end

local function choose_rules(by)
    if #offers == 1 then
        choose_opponent(by, offers[1])
        return
    end
    local names = {}
    for _, offer in offers do
        table.insert(names, offer.name)
    end
    open_menu(by, {
        kind = "list",
        title = name,
        prompt = "By which rules?",
        items = names,
        on_answer = function(answer)
            if answer.confirmed and offers[answer.index] then
                choose_opponent(by, offers[answer.index])
            end
        end,
    })
end

local function offer_to_give_up(who)
    local id = match.id
    open_menu(who, {
        kind = "message",
        title = name,
        prompt = "Do you give up?",
        ok = "Give up",
        cancel = "Fight on",
        on_answer = function(answer)
            if not answer.confirmed or not match or match.id ~= id then
                return
            elseif match.phase == "fighting" then
                finish(other(who), `{who.name} gives up.`)
            else
                call_off(`{who.name} gives up.`)
            end
        end,
    })
end

terminal:on("object.used", function(event)
    local who = event.visitor
    if is_fighter(who) then
        offer_to_give_up(who)
    elseif match then
        tell(who, "The ring is taken. Watch and learn.")
    elseif #offers == 0 then
        tell(who, "No rules are set for duels here.")
    else
        choose_rules(who)
    end
end)

-- What visitors do

space.on("visitor.entered", function(event)
    rest(event.visitor)
end)

space.on("visitor.left", function(event)
    local who = event.visitor
    menus[who.id], resting[who.id] = nil, nil
    if is_fighter(who) then
        if match.phase == "fighting" then
            finish(other(who), `{who.name} is gone.`)
        else
            call_off(`{who.name} is gone.`)
        end
    end
    for _, invitation in table.clone(invited) do
        if invitation.by == who or invitation.who == who then
            withdraw(invitation)
            tell({ invitation.by, invitation.who }, `{who.name} is gone.`)
        end
    end
end)

space.decide("visitor.command", function(input)
    local by, data = input.visitor, input.data
    if not is_fighting(by) then
        return false
    end
    local target = nil
    if input.object or (data.target and data.target ~= by.id) then
        target = other(by)
        if data.target ~= target.id then
            tell(by, `Your opponent is {target.name}.`)
            return false
        end
    end
    -- An error would let the galaxy run it.
    local answered, answer = duel.try(space.ask, match.offer.id .. "/command", {
        match = match.id, by = by, target = target,
        command = data.command, tags = data.tags, args = data.args,
    }, false)
    return answered and answer
end)

-- What rules ask of the arena

space.define("offer", function(question)
    table.insert(offers, { id = question.data.rules, name = question.data.name })
end)

space.define("finish", function(question)
    if match and match.phase == "fighting" and match.id == question.data.match then
        finish(question.data.winner, question.data.reason)
    end
end)
