-- An angling derby at a pond. Anglers enter at the scales, and whoever lands the most weight in a heat
-- wins it. Fish come from wherever a visitor's galaxy has them: the derby counts what any galaxy's own
-- angling module says was landed, and has a rod rack for everyone else.
--
-- The scene brings the pond: an object `derby_buoy` in the middle of the water, whose `data` says how
-- far the `shore` and the `deep` water are from it. `derby_scales` and `derby_rods` are put up beside
-- the pond if the scene has none.

local kit = require("sg.server.script.kit.v1")
local scene = require("sg.shared.capability.scene.v1")
local display = require("sg.shared.capability.gameplay_display.v1")
local fish = require("./data/fish.tab")
local options = require("./options.json")
local rules = require("./texts/rules.txt")

local package = script.package
local DISPLAY = "sg.shared.capability.gameplay_display.v1"
-- What an angler's catch of the heat is shown as, to those whose galaxies show such things.
local ATTRIBUTE, LABEL = "catch_kg", "Catch in kg"
local NAME = if string.match(options.derby_name or "", "%S") then options.derby_name else "Pond derby"
local GATHER_SECONDS = kit.whole(options.gather_seconds, 1, 3600)
local HEAT_SECONDS = kit.whole(options.heat_seconds, 5, 86400)
local BITE_SECONDS = math.clamp(options.bite_seconds, 0.1, 600)
local REEL_SECONDS = kit.whole(options.reel_seconds, 1, 600)
-- How far from the water somebody can cast, in metres.
local CAST = 4
-- The heaviest fish that anybody is believed to have landed.
local MAX_KILOS = 500
-- What an angler says to cast a rod from the rack.
local CAST_WORD = "cast"
local CAST_SOUND = "sound/item_fishing_cast.snd"
local SPLASH_EFFECT = "clienteffect/fishing_splash.cef"
local HORN_SOUND = "sound/music_themequest_victory_imperial.snd"

local buoy = scene.find("derby_buoy")
local scales, rods
local party
-- The heat that is on: its `clock`, and what each angler landed, by the visitor's id: `kilos`, `count`,
-- and the `best` fish with its `kilos`.
local heat
-- How the last heat ended.
local last_result
-- The lines that are out from the rod rack, by the visitor's id: a `clock` and then a `question`.
local lines = {}

local function news(text)
	kit.tell(nil, `{NAME}: {text}`)
end

local function kg(kilos)
	return string.format("%.1f kg", kilos)
end

-- ---------------------------------------------------------------- The water

-- Which water a visitor can reach: "deeps", "shallows" or "none".
local function zone_of(visitor)
	local metres = buoy and space.distance(visitor, buoy)
	if not metres then
		return "none"
	elseif metres <= buoy.data.deep then
		return "deeps"
	elseif metres <= buoy.data.shore + CAST then
		return "shallows"
	end
	return "none"
end

-- Other packages can ask where a visitor fishes.
space.define("zone", function(question)
	local visitor = space.visitor(question.data.visitor)
	return if visitor then zone_of(visitor) else "none"
end)

-- ---------------------------------------------------------------- Heats

-- Shows an angler's catch of the heat, or no longer without `kilos`. The derby may have shown too much
-- for a moment. The heat goes on without it then.
local function shown(visitor, kilos)
	if visitor:supports(DISPLAY) then
		if kilos then
			pcall(display.set_attribute, visitor, ATTRIBUTE, kilos, MAX_KILOS, LABEL)
		else
			pcall(display.clear_attribute, visitor, ATTRIBUTE)
		end
	end
end

local function standings()
	if not heat then
		return last_result or "No heat has been fished yet."
	end
	local ranked = table.clone(party.members)
	local function landed(visitor)
		local entry = heat.catches[visitor.id]
		return if entry then entry.kilos else 0
	end
	table.sort(ranked, function(a, b)
		if landed(a) ~= landed(b) then
			return landed(a) > landed(b)
		end
		return a.name < b.name
	end)
	local rows = {}
	for place, visitor in ranked do
		local entry = heat.catches[visitor.id]
		local best = if entry and entry.best then `, best: {entry.best}, {kg(entry.best_kilos)}` else ""
		table.insert(rows, `{place}. {visitor.name}, {kg(landed(visitor))}{best}`)
	end
	return table.concat(rows, "\n"), ranked[1], ranked[1] and landed(ranked[1]) or 0
end

local function finish(why)
	local result, winner, kilos = standings()
	heat.clock:cancel()
	for _, visitor in party.members do
		shown(visitor, nil)
	end
	heat = nil
	last_result = result
	if winner and kilos > 0 then
		news(`{why} {winner.name} wins the heat with {kg(kilos)}.`)
		kit.sound(HORN_SOUND, { from = scales })
		kit.animate(winner, "celebrate")
	else
		news(`{why} Nobody landed anything that counts.`)
		winner = nil
	end
	kit.emit("heat.over", { visitor = winner, kilos = kilos })
	party:over()
end

local function begin()
	heat = { catches = {} }
	heat.clock = space.after(HEAT_SECONDS, function()
		finish("Time is up.")
	end)
	for _, visitor in party.members do
		shown(visitor, 0)
	end
	news(`A heat begins for {kit.names(party.members)}. You have {kit.count(HEAT_SECONDS, "second")}.`)
	kit.emit("heat.begun", { anglers = #party.members })
end

party = kit.party({
	least = 2,
	most = 16,
	seconds = GATHER_SECONDS,
	begin = begin,
	left = function(visitor)
		-- Whoever only left the derby is still there, and is no part of the heat when it ends.
		shown(visitor, nil)
		news(`{visitor.name} is out of the heat.`)
		if #party.members < 2 then
			finish("Too few are left to fish.")
		end
	end,
})

-- ---------------------------------------------------------------- Catches

-- Counts a fish that a visitor landed, wherever it came from: its `fish`, `kilos` and `rarity`.
local function land(visitor, catch)
	if visitor.role ~= "participant" or type(catch.fish) ~= "string" then
		return
	end
	local kilos = math.clamp(tonumber(catch.kilos) or 0, 0, MAX_KILOS)
	if not heat or not party:has(visitor) then
		return kit.tell(visitor, `A fine {catch.fish}, but you are in no heat. Enter the next one at the scales.`)
	end
	-- What a fish counts is a question, so that a pond can have its own measure.
	local question = {
		visitor = visitor.id,
		galaxy = visitor.galaxy,
		fish = catch.fish,
		kilos = kilos,
		rarity = catch.rarity,
	}
	local asked, counted = pcall(space.ask, `{package}/weigh`, question, kilos)
	counted = if asked and type(counted) == "number" then math.clamp(counted, 0, MAX_KILOS) else kilos
	local entry = heat.catches[visitor.id]
	if not entry then
		entry = { kilos = 0, count = 0, best_kilos = 0 }
		heat.catches[visitor.id] = entry
	end
	entry.count += 1
	entry.kilos += counted
	if counted > entry.best_kilos then
		entry.best, entry.best_kilos = catch.fish, counted
	end
	pcall(scene.play_effect, SPLASH_EFFECT, { from = visitor })
	if counted <= 0 then
		news(`{visitor.name} lands a {catch.fish} of {kg(kilos)}, which goes back in and counts for nothing.`)
	elseif counted ~= kilos then
		news(`{visitor.name} lands a {catch.fish} of {kg(kilos)}, which counts {kg(counted)} here. Total: {kg(entry.kilos)}.`)
	else
		news(`{visitor.name} lands a {catch.fish} of {kg(kilos)}. Total: {kg(entry.kilos)}.`)
	end
	shown(visitor, entry.kilos)
	if counted > 0 and visitor:supports(DISPLAY) then
		pcall(display.fly_text, visitor, `+{kg(counted)}`, { color = 0x66CCFF })
	end
end

-- What the rod rack lands.
space.on(`{package}/catch`, function(event)
	if event.visitor then
		land(event.visitor, event.data)
	end
end)

-- What a galaxy's own angling lands for its players. Any galaxy's module can say so, as `catch`.
space.on("*.server.script.angling.*/catch", function(event)
	if event.visitor then
		land(event.visitor, event.data)
	end
end)

-- ---------------------------------------------------------------- The rod rack

local function reel_in(visitor)
	local line = lines[visitor.id]
	lines[visitor.id] = nil
	if line then
		line.clock:cancel()
		if line.question then
			line.question.cancel()
		end
	end
end

local function bite(visitor, zone)
	local line = lines[visitor.id]
	local stock = {}
	for _, kind in fish do
		if kind.zone == zone then
			table.insert(stock, kind)
		end
	end
	local kind = stock[math.random(#stock)]
	local metres = kind.least + math.random() * (kind.most - kind.least)
	line.question = kit.ask(visitor, {
		title = "A bite!",
		prompt = "Something pulls at your line.",
		ok = "Reel it in",
		cancel = "Let it go",
		seconds = REEL_SECONDS,
		on_answer = function(answer)
			lines[visitor.id] = nil
			if answer and answer.confirmed then
				local kilos = math.floor(metres * kind.kilos_per_metre * 10 + 0.5) / 10
				kit.emit("catch", { visitor = visitor, fish = kind.name, kilos = kilos, rarity = kind.rarity })
			else
				kit.tell(visitor, "It got away.")
			end
		end,
	})
end

local function cast(visitor)
	if lines[visitor.id] then
		return kit.tell(visitor, "Your line is out already.")
	end
	local zone = zone_of(visitor)
	if zone == "none" then
		return kit.tell(visitor, "You are too far from the water. Go down to the shore, or wade out.")
	end
	kit.sound(CAST_SOUND, { from = visitor })
	kit.tell(visitor, `You cast into the {zone}.`)
	local line = {}
	lines[visitor.id] = line
	line.clock = space.after(BITE_SECONDS, function()
		-- Whether anything bites is a question, so that a pond can have its quiet hours. It is asked when
		-- a fish would bite, as the hours may have begun or ended since the line went out.
		local asked, bites = pcall(space.ask, `{package}/bite`, { visitor = visitor.id, zone = zone }, true)
		if asked and bites == false then
			lines[visitor.id] = nil
			return kit.tell(visitor, "Nothing bites.")
		end
		bite(visitor, zone)
	end)
end

-- A rod from the rack is cast with a word, wherever its angler stands.
space.on("visitor.said", function(event)
	local visitor = event.visitor
	local word = string.lower(string.match(event.data.text or "", "^%s*(.-)%s*$"))
	if visitor and visitor.state.rod and word == CAST_WORD then
		cast(visitor)
	end
end)

-- ---------------------------------------------------------------- The scales

local function enter(visitor)
	if party:join(visitor) then
		news(`{visitor.name} of {visitor.galaxy} enters the derby.`)
		if not heat and #party.members < 2 then
			kit.tell(visitor, "A heat begins once somebody else enters.")
		elseif heat then
			kit.tell(visitor, "A heat is on. You are in from the next one.")
		end
	else
		kit.tell(visitor, "The derby is full.")
	end
end

local function set_up()
	local at = buoy:position()
	local function beside(east, north)
		return { cell = at.cell, x = at.x - buoy.data.shore - 6 + east, y = at.y + 1, z = at.z + north }
	end
	scales = kit.furnish("derby_scales", {
		template = "object/tangible/crafting/station/shared_food_station.iff",
		name = "Weigh-in scales",
		use_label = "Step up to the scales",
		position = beside(0, -3),
	})
	rods = kit.furnish("derby_rods", {
		template = "object/tangible/furniture/cheap/shared_armoire_s01.iff",
		name = "Rod rack",
		use_label = "Take a rod",
		position = beside(0, 3),
	})
	scales:on("object.used", function(event)
		local visitor = event.visitor
		local member = party:has(visitor)
		kit.menu(visitor, {
			title = NAME,
			prompt = (standings()),
			choices = {
				{
					text = if member then "Leave the derby" else "Enter the derby",
					act = function()
						if member then
							party:leave(visitor)
							kit.tell(visitor, "You are out of the derby.")
						else
							enter(visitor)
						end
					end,
				},
				{
					text = "Read the rules",
					act = function()
						kit.note(visitor, NAME, rules)
					end,
				},
			},
			otherwise = { text = "Step back" },
		})
	end)
	rods:on("object.used", function(event)
		event.visitor.state.rod = true
		kit.tell(event.visitor, `You take a rod. Say "{CAST_WORD}" at the water to cast it.`)
	end)
end

if buoy and type(buoy.data.shore) == "number" and type(buoy.data.deep) == "number" then
	set_up()
else
	buoy = nil
end

space.on("visitor.left", function(event)
	reel_in(event.visitor)
end)

space.on("visitor.entered", function(event)
	local visitor = event.visitor
	if not buoy then
		kit.tell(visitor, `{NAME}: there is no pond here to fish in.`)
	elseif visitor.role == "participant" then
		kit.tell(visitor, `{NAME}: step up to the scales to enter. The rules are there as well.`)
	else
		kit.tell(visitor, `{NAME}: you can watch from the shore.`)
	end
end)
