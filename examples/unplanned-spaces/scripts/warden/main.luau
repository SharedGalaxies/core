-- The warden of this pond, which is the Space's own script. It changes how the derby and a galaxy's own
-- fishing work here, without a line of theirs being touched: they ask, and the warden answers first.

local hooks = require("sg.server.capability.double_hooks.v1")
local scene = require("sg.shared.capability.scene.v1")
local rules = require("./rules.json")

local DERBY = "sg.server.script.angling_derby.v1"
local RESTORATION = "restoration.server.script.angling.v1"
local BELL_SOUND = "sound/item_bell_ring.snd"

local bell = scene.find("warden_bell")
-- Until when nothing bites, in the time of `space.time()`.
local quiet_until = 0

local function is_quiet()
	return space.time() < quiet_until
end

-- No weapons at the pond, whatever galaxy a visitor is from. Their galaxies see to it themselves.
hooks.add_rules({
	{ tags = { "combat" }, block = true, notice = "Blasters scare the fish. Not at this pond." },
})

-- ---------------------------------------------------------------- The bell

-- Whoever rings the bell gives the fish a rest, from every kind of line.
if bell then
	bell:on("object.used", function(event)
		quiet_until = space.time() + rules.quiet_seconds
		pcall(scene.play_sound, BELL_SOUND, { from = bell })
		scene.tell(nil, `{event.visitor.name} rings the warden's bell. Nothing bites for {rules.quiet_seconds} seconds.`)
	end)
end

space.decide("galaxy/fishing.bite", function()
	if is_quiet() then
		return false
	end
	return nil
end)

space.decide(`{DERBY}/bite`, function()
	if is_quiet() then
		return false
	end
	return nil
end)

-- ---------------------------------------------------------------- The pond's measure

-- Small fry goes back and counts for nothing, and a rare fish counts for more.
space.decide(`{DERBY}/weigh`, function(question, next)
	local kilos = next()
	if type(kilos) ~= "number" then
		kilos = question.data.kilos
	end
	if kilos < rules.keeper_kilos then
		return 0
	elseif question.data.rarity == "rare" then
		return kilos * rules.rare_counts
	end
	return kilos
end)

-- ---------------------------------------------------------------- Restoration's fishing

-- Its module asks where a player stands. The derby knows this pond.
space.decide(`{RESTORATION}/water`, function(question)
	return space.ask(`{DERBY}/zone`, { visitor = question.data.visitor }, "none")
end)

-- Everyone fishes with the pond's own bait, whatever their galaxy would let them use.
space.decide("visitor.command", function(input, next)
	local decided = next()
	if input.data.command == "fish" and type(decided) == "table" then
		decided.args = decided.args or {}
		decided.args.bait = rules.bait
	end
	return decided
end)

-- ---------------------------------------------------------------- News

space.on(`{RESTORATION}/title`, function(event)
	if event.visitor then
		scene.tell(nil, `The warden nods at {event.visitor.name}, {event.data.title} of Restoration.`)
	end
end)

space.on(`{DERBY}/heat.over`, function(event)
	if event.visitor then
		scene.tell(nil, `The warden chalks {event.visitor.name} of {event.visitor.galaxy} on the board.`)
	end
end)

space.on("visitor.entered", function(event)
	if event.visitor.role == "spectator" then
		scene.tell(event.visitor, "The warden waves you to the bench. Your galaxy cannot fish here, but you can watch.")
	else
		scene.tell(event.visitor, "The warden nods. No weapons, the pond's own bait, and small fry goes back.")
	end
end)
