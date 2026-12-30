-- Health in the thousands, and action that abilities cost.

local hooks = require("sg.server.capability.double_hooks.v1")

local LEAST, MOST = 1.2e-38, 3.4e38    -- what a bar can show

-- What a galaxy's server says can be anything. NaN fails every comparison.
local function is_number(value)
    return type(value) == "number" and value >= -MOST and value <= MOST
end

local function read_sheet(who)
    local state = who.state
    if state.sheet or state.is_reading_sheet then
        return
    end
    state.is_reading_sheet = pcall(hooks.call, who, "combat.sheet", {}, function(sheet, failed)
        state.is_reading_sheet = false
        if state.sheet then
            return
        end
        local health = type(sheet) == "table" and sheet.max_health
        local action = type(sheet) == "table" and sheet.max_action
        if not is_number(health) or not is_number(action) or math.min(health, action) < LEAST then
            print(`no sheet of {who.name}: {failed or "it is malformed"}`)
            return
        end
        state.sheet = {
            health = health, max_health = health, action = action, max_action = action,
        }
    end)
end

space.on("visitor.entered", function(event)
    read_sheet(event.visitor)
end)

-- Its health and action, or nil if the galaxy has yet to tell.
space.define("sheet", function(question)
    local who = question.data.who
    read_sheet(who)
    return who.state.sheet
end)

-- A fight begins or ends with everything full.
space.define("restore", function(question)
    local who = question.data.who
    local sheet = who.state.sheet
    if sheet then
        sheet.health, sheet.action = sheet.max_health, sheet.max_action
    end
    hooks.call(who, "combat.restore", {})
end)

space.define("suffer", function(question)
    local sheet = question.data.who.state.sheet
    sheet.health = math.max(0, sheet.health - question.data.damage)
end)

local function land(by, hit)
    local sheet = by.state.sheet
    if not sheet then
        return
    end
    if is_number(hit.action_left) then
        sheet.action = math.clamp(hit.action_left, 0, sheet.max_action)
    end
    if is_number(hit.damage) then
        space.emit("landed", {
            by = by, ability = hit.ability, damage = math.max(0, hit.damage),
            critical = hit.critical == true,
        })
    end
end

-- Restoration rolled the damage and took the action. The target is not one of its characters, so
-- that it leaves the rest to the Space. An error would let the damage count, whatever caused it.
space.decide("galaxy/combat.hit", function(input)
    local landed, failed = pcall(land, input.visitor, input.data)
    if not landed then
        pcall(print, failed)
    end
    return false
end)
