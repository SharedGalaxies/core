-- Uses everything of `sg.server.capability.double_hooks.v1` once and logs what the galaxy makes of it.
-- `settings.json` names a table, a row and an operation that the galaxy has.
--
-- In the game:
--   any command tagged `ranged`   is blocked by the galaxy itself, with a notice
--   any other command             goes ahead, and shows a number and a bar
--   the trigger `test.trigger`    is refused
-- On entry, the row and the operation are asked for.

local hooks = require("sg.server.capability.double_hooks.v1")
local display = require("sg.shared.capability.gameplay_display.v1")
local settings = require("./settings.json")

hooks.add_rules({
	{ tags = { "ranged" }, block = true, notice = "A rule of the Space holds this back." },
})

space.decide("visitor.command", function(input)
	print(`{input.visitor.name} asks for {input.data.command}, tagged {table.concat(input.data.tags, " ")}`)
	return nil
end)

space.on("visitor.command", function(event)
	local visitor = event.visitor
	local count = (visitor.state.count or 0) + 1
	visitor.state.count = count
	display.fly_text(visitor, event.data.command, { color = 0x66CCFF })
	display.set_attribute(visitor, "commands", count, nil, "Commands so far")
end)

space.decide("galaxy/test.trigger", function(input)
	print(`{input.visitor.name}'s galaxy asks about a trigger, and is refused`)
	return false
end)

local function report(what)
	return function(result, failed)
		if failed then
			print(`{what}: the galaxy says no: {failed}`)
		else
			print(`{what}: the galaxy answers`)
		end
	end
end

space.on("visitor.entered", function(event)
	local visitor = event.visitor
	if visitor.role ~= "participant" then
		return
	end
	hooks.table(visitor, settings.table, settings.row, report(`{settings.table} {settings.row}`))
	hooks.call(visitor, settings.operation, {}, report(settings.operation))
end)
