-- Fishing as SWG Restoration's own server runs it, for its players in any Shared Space with water.
--
-- The server casts for the player's double, lets fish bite and lands them. This module says where a
-- player can cast, weighs what the server lands by the server's own fish table, and tells the Space
-- of it as `catch`. It knows nothing of derbies: other packages make a game of what it says.
--
-- What the server has to do for it:
--   the command `fish`              casts where `args.zone` says, with `args.bait` if a Space names one
--   the trigger `fishing.bite`      before a fish bites, which waits, with `fish` and `metres`
--   the trigger `fishing.landed`    once the fish is on the double, with the same
--   the table `datatables/fishing/fish.tab`, with `name`, `kilos_per_metre` and `rarity` in each row
--   the call `fishing.release`      takes the `fish` off the double again
--   the event `angler.title`        what the player is called for fishing at home, as `title`

local hooks = require("sg.server.capability.double_hooks.v1")
local display = require("sg.shared.capability.gameplay_display.v1")
local scene = require("sg.shared.capability.scene.v1")

local package = script.package
local FISH_TABLE = "datatables/fishing/fish.tab"
-- How long the server lets a line stay out, in seconds.
local LINE_SECONDS = 60
local CAST_EFFECT = "clienteffect/fishing_splash.cef"

local function tell(visitor, text)
	pcall(scene.tell, visitor, text)
end

-- Nobody brings a better rod than the server lends for a visit.
hooks.add_rules({
	{ commands = { "fish" }, set = { fishing_rod_quality = 50 } },
})

-- ---------------------------------------------------------------- Casting

-- Which water a player stands at. A Space that knows its waters decides it, and says "none" where
-- there is none. If nobody does, any place will do.
space.define("water", function()
	return "shallows"
end)

local function reel_in(visitor)
	local line = visitor.state.line
	visitor.state.line = nil
	if line then
		line:cancel()
		pcall(display.clear_state, visitor, "line_out")
	end
end

space.decide("visitor.command", function(input)
	if input.data.command ~= "fish" then
		return nil
	end
	local visitor = input.visitor
	if visitor.state.line then
		tell(visitor, "Your line is out already.")
		return false
	end
	local asked, zone = pcall(space.ask, `{package}/water`, { visitor = visitor.id }, "shallows")
	if not asked or type(zone) ~= "string" or zone == "none" then
		tell(visitor, "You are too far from the water to cast.")
		return false
	end
	return { command = "fish", args = { zone = zone } }
end)

-- The cast went ahead, whatever others made of it.
space.on("visitor.command", function(event)
	local visitor = event.visitor
	if event.data.command ~= "fish" or not visitor then
		return
	end
	reel_in(visitor)
	visitor.state.line = space.after(LINE_SECONDS, function()
		reel_in(visitor)
	end)
	pcall(display.set_state, visitor, "line_out", { label = "Line in the water", seconds = LINE_SECONDS })
	pcall(display.act, { actor = visitor, animation = "fishing_cast", effect = CAST_EFFECT })
end)

-- Nothing bites on a line that is not out.
space.decide("galaxy/fishing.bite", function(input)
	if not input.visitor.state.line then
		return false
	end
	return nil
end)

-- ---------------------------------------------------------------- Landing

-- Takes a fish off the double again: nothing from here is on it when it goes home. `name` is what the
-- player knows the fish as.
local function release(visitor, fish, name)
	local asked, failed = pcall(hooks.call, visitor, "fishing.release", { fish = fish }, function(result, refused)
		if result then
			tell(visitor, `You let the {name} go.`)
		else
			tell(visitor, `The {name} is still on your line: {refused}.`)
		end
	end)
	if not asked then
		tell(visitor, `The {name} is still on your line: {failed}.`)
	end
end

space.on("galaxy/fishing.landed", function(event)
	local visitor = event.visitor
	local fish, metres = event.data.fish, tonumber(event.data.metres)
	if not visitor or type(fish) ~= "string" then
		return
	end
	reel_in(visitor)
	-- A fish that nobody can weigh is nobody's catch, and goes back like any other.
	local function unweighed(why)
		tell(visitor, `Nobody can say what your {fish} weighs: {why}.`)
		release(visitor, fish, fish)
	end
	if not (type(metres) == "number" and metres > 0 and metres < math.huge) then
		return unweighed("the server gave it no length")
	end
	-- The table is the one that the server runs with at this moment.
	local asked, refused = pcall(hooks.table, visitor, FISH_TABLE, fish, function(row, failed)
		if type(row) ~= "table" or type(row.kilos_per_metre) ~= "number" then
			return unweighed(failed or "the table has no weight for it")
		end
		local name = if type(row.name) == "string" then row.name else fish
		local kilos = math.floor(metres * row.kilos_per_metre * 10 + 0.5) / 10
		pcall(display.fly_text, visitor, `{name}!`, { color = 0xFFD24A })
		pcall(space.emit, "catch", { visitor = visitor, fish = name, kilos = kilos, rarity = row.rarity })
		release(visitor, fish, name)
	end)
	if not asked then
		unweighed(refused)
	end
end)

-- ---------------------------------------------------------------- At home

space.on("galaxy/angler.title", function(event)
	if event.visitor and type(event.data.title) == "string" then
		pcall(space.emit, "title", { visitor = event.visitor, title = event.data.title })
	end
end)

space.on("visitor.left", function(event)
	reel_in(event.visitor)
end)

space.on("visitor.entered", function(event)
	if event.visitor.role == "participant" then
		tell(event.visitor, "Restoration fishes here by its own rules: /fish casts your line.")
	end
end)
