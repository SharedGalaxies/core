-- A relic survey: relics lie in pieces under the trenches of a site, and visitors dig them up, sort them
-- and put them back together. Nobody can do it alone.
--
-- A scene places the site itself, as `scenes/dig_site` does: objects with the ids below, and `trench`
-- attached to each trench. In a scene without them, the survey sets up camp where the first visitor
-- arrives.

local kit = require("sg.server.script.kit.v1")
local scene = require("sg.shared.capability.scene.v1")
local options = require("./options.json")
local relics = require("./data/relics.tab")
local strata = require("./data/strata.tab")
local handbook = require("./texts/handbook.txt")

local package = script.package
local SITE = if string.match(options.site_name or "", "%S") then options.site_name else "Survey site"
local WANTED = kit.whole(options.relics, 1, #relics)
local REPORT_SECONDS = kit.whole(options.report_seconds, 5, 86400)
local LABEL_SECONDS = kit.whole(options.label_seconds, 1, 600)
local REST_SECONDS = kit.whole(options.rest_seconds, 1, 86400)
-- The most letters of a label.
local MAX_LABEL = 40
local RESTORED_EFFECT = "clienteffect/level_granted.cef"

local trenches = {}
-- The survey that is under way: `entries` by the key of the relic, their `order`, and how many are
-- `left`. An entry has the `relic`, its `pieces`, how many are `laid` out, whether one is `chipped`,
-- and its `label` once it is restored.
local survey
-- What each visitor carries, by the visitor's id. It is here as well as in `visitor.state`, since that
-- is gone when the visitor is.
local carried = {}
-- Pieces that somebody left behind.
local heap = {}
-- The restored relics on show.
local shown = {}
local sorting, spoil, plinth, beacon
local begin

local function announce(text)
	kit.say(beacon or sorting, text)
end

-- ---------------------------------------------------------------- The catalogue

local function progress()
	local lines = {}
	for _, key in survey.order do
		local entry = survey.entries[key]
		if entry.label then
			local state = if entry.chipped then "restored, chipped" else "restored"
			table.insert(lines, `"{entry.label}", {entry.relic.name} of the {entry.relic.era}: {state}.`)
		else
			table.insert(lines, `Something of the {entry.relic.era}: {entry.laid} of {entry.pieces} pieces sorted.`)
		end
	end
	return lines
end

local function catalogue(visitor)
	local text = "No survey is under way."
	if survey then
		text = table.concat(progress(), "\n")
	end
	kit.note(visitor, SITE, text)
end

-- A label as it goes into the catalogue: one line of what somebody typed, or the name of the relic.
local function label_of(text, relic)
	text = string.gsub(text or "", "%c", " ")
	text = string.gsub(text, "%s+", " ")
	text = string.match(text, "^ ?(.-) ?$")
	if (utf8.len(text) or 0) > MAX_LABEL then
		text = string.sub(text, 1, utf8.offset(text, MAX_LABEL + 1) - 1)
	end
	if text == "" or not utf8.len(text) then
		text = string.upper(string.sub(relic.name, 1, 1)) .. string.sub(relic.name, 2)
	end
	return text
end

local function complete()
	announce(`The survey of {SITE} is complete. The next one begins in {kit.count(REST_SECONDS, "second")}.`)
	kit.emit("survey.complete", { relics = #survey.order })
	space.after(REST_SECONDS, begin)
end

local function restore(by, entry, text)
	local relic = entry.relic
	-- A Space can have its own way with labels. It is still one line of no more than so many letters.
	local label = label_of(text, relic)
	local asked, answer = pcall(space.ask, `{package}/label`, { relic = relic.key, era = relic.era, text = label }, label)
	entry.label = label_of(if asked and type(answer) == "string" then answer else label, relic)
	local at = plinth:position()
	if at then
		at.x += #shown * 1.5
		at.y += 1
		local made, object = pcall(scene.spawn, {
			template = relic.template,
			name = `{entry.label} ({relic.era})`,
			position = at,
		})
		if made then
			table.insert(shown, object)
		end
	end
	kit.sound(relic.sound, { from = plinth })
	pcall(scene.play_effect, RESTORED_EFFECT, { from = plinth })
	local state = if entry.chipped then ", chipped" else ""
	kit.say(plinth, `Restored: "{entry.label}", {relic.name} of the {relic.era}{state}. Catalogued by {by.name}.`)
	-- Whoever catalogued it may be gone by now.
	local visitor = space.visitor(by.id)
	if visitor then
		kit.animate(visitor, "celebrate")
	end
	kit.emit("relic.restored", { visitor = visitor, relic = relic.key, label = entry.label, chipped = entry.chipped })
	survey.left -= 1
	if survey.left == 0 then
		complete()
	end
end

-- ---------------------------------------------------------------- Finds

-- Gives a visitor a find to carry. Nobody carries two, however they came by the second: with their hands
-- full, it goes on the spoil heap, where anybody can pick it up. Returns whether the visitor has it.
local function take(visitor, find)
	if carried[visitor.id] then
		table.insert(heap, find)
		kit.say(spoil, `{visitor.name} has no hand free for another find. It is on the spoil heap.`)
		return false
	end
	carried[visitor.id] = find
	visitor.state.carrying = find
	return true
end

local function sort(visitor)
	local find = carried[visitor.id]
	if not find then
		return catalogue(visitor)
	end
	carried[visitor.id] = nil
	visitor.state.carrying = nil
	local entry = survey and survey.entries[find.relic]
	if not entry or find.survey ~= survey or entry.label then
		return kit.tell(visitor, "That piece is of an earlier survey. It goes into a drawer.")
	end
	entry.laid += 1
	entry.chipped = entry.chipped or find.chipped
	kit.say(sorting, `{visitor.name} lays out piece {entry.laid} of {entry.pieces} of {entry.relic.name}.`)
	if entry.laid < entry.pieces then
		return
	end
	local current = survey
	kit.ask(visitor, {
		kind = "input",
		title = "Catalogue entry",
		prompt = `All of {entry.relic.name} is on the table. Under what label does it go into the catalogue?`,
		seconds = LABEL_SECONDS,
		on_answer = function(answer)
			if survey == current and not entry.label then
				restore(visitor, entry, if answer and answer.confirmed then answer.text else nil)
			end
		end,
	})
end

local function search(visitor)
	if carried[visitor.id] then
		return kit.tell(visitor, "Your hands are full.")
	end
	local find = table.remove(heap)
	if not find then
		return kit.tell(visitor, "Nothing but sand.")
	end
	take(visitor, find)
	kit.say(spoil, `{visitor.name} picks a piece out of the spoil heap.`)
	kit.tell(visitor, "Take it to the sorting table.")
end

space.on(`{package}/piece.found`, function(event)
	if not event.visitor then
		return
	end
	local find = event.data
	if take(event.visitor, { relic = find.relic, piece = find.piece, chipped = find.chipped, survey = survey }) then
		kit.tell(event.visitor, "You hold a piece of a relic. Take it to the sorting table.")
	else
		kit.tell(event.visitor, "Your hands are full, so the piece goes on the spoil heap.")
	end
end)

space.on("visitor.left", function(event)
	local find = carried[event.visitor.id]
	if find then
		carried[event.visitor.id] = nil
		table.insert(heap, find)
		kit.say(spoil, `{event.visitor.name} left a find behind. It is on the spoil heap.`)
	end
end)

-- ---------------------------------------------------------------- A survey

function begin()
	kit.emit("refill", {})
	for _, object in shown do
		pcall(scene.remove, object)
	end
	shown, heap, carried = {}, {}, {}
	for _, visitor in space.visitors() do
		visitor.state.carrying = nil
	end
	-- A place for a piece is a layer of a trench. The top layer never holds one.
	local places = {}
	for _, trench in trenches do
		for layer = 2, #strata do
			table.insert(places, { trench = trench, layer = layer })
		end
	end
	kit.shuffle(places)
	survey = { entries = {}, order = {}, left = 0 }
	local used = 0
	for _, relic in kit.shuffle(table.clone(relics)) do
		local pieces = math.min(relic.pieces, #places - used)
		if #survey.order == WANTED or pieces < 1 then
			break
		end
		survey.entries[relic.key] = { relic = relic, pieces = pieces, laid = 0, chipped = false }
		table.insert(survey.order, relic.key)
		survey.left += 1
		for piece = 1, pieces do
			used += 1
			local place = places[used]
			kit.emit("bury", { object = place.trench, relic = relic.key, piece = piece, layer = place.layer })
		end
	end
	local count = kit.count(#survey.order, "relic")
	announce(`A new survey of {SITE}: {count} in {used} pieces under {#trenches} trenches.`)
end

-- Trenches say that they are there when they start, and when the survey asks. The first of them begins
-- a survey, a moment later, so that the others are in it as well.
local gathering
space.on(`{package}/trench.ready`, function(event)
	if event.object and not table.find(trenches, event.object) then
		table.insert(trenches, event.object)
	end
	if not survey and not gathering then
		gathering = space.after(0.2, begin)
	end
end)

-- ---------------------------------------------------------------- The site

local function use(object, act)
	object:on("object.used", function(event)
		act(event.visitor)
	end)
end

-- What of the camp stands, by what it is, so that setting up goes on from there if it failed.
local camp = {}

-- Sets up what the scene does not bring, around a place. It raises an error if something cannot be put
-- up, and can be called again then.
local function set_up(around, with_trenches)
	-- Puts up a part of the camp east and north of the place, once. Where that is no place for it,
	-- beyond the edge of the scene for one, it stands at the place itself.
	local function raise(part, east, north, make)
		if not camp[part] then
			local at = table.clone(around)
			at.x += east
			at.z += north
			local stands, object = pcall(make, at)
			camp[part] = if stands then object else make(around)
		end
		return camp[part]
	end
	sorting = raise("sorting", 3, 3, function(at)
		return kit.furnish("relic_sorting_table", {
			template = "object/tangible/furniture/all/shared_frn_all_desk_map_table.iff",
			name = "Sorting table",
			use_label = "Sort finds",
			position = at,
		})
	end)
	spoil = raise("spoil", -3, 3, function(at)
		return kit.furnish("relic_spoil_heap", {
			template = "object/tangible/camp/shared_camp_crate_s1.iff",
			name = "Spoil heap",
			use_label = "Search the spoil heap",
			position = at,
		})
	end)
	plinth = raise("plinth", 0, 5, function(at)
		return kit.furnish("relic_plinth", {
			template = "object/tangible/furniture/cheap/shared_end_table_s01.iff",
			name = "Plinth",
			position = at,
		})
	end)
	if with_trenches then
		for number, name in { "First trench", "Second trench", "Third trench" } do
			raise(name, (number - 2) * 5, -5, function(at)
				return scene.spawn({
					template = "object/tangible/camp/shared_camp_light_s1.iff",
					name = name,
					use_label = "Work the trench",
					position = at,
					script = "trench",
				})
			end)
		end
	end
	-- All of it stands, so this happens once.
	beacon = scene.find("relic_survey_beacon")
	use(sorting, sort)
	use(spoil, search)
	if beacon then
		use(beacon, function(visitor)
			kit.note(visitor, "Field handbook", handbook)
		end)
	end
end

if scene.find("relic_sorting_table") and scene.find("relic_spoil_heap") and scene.find("relic_plinth") then
	-- Everything is where the scene put it, and so are the trenches.
	set_up({ cell = 0, x = 0, y = 0, z = 0 }, false)
else
	-- Whether the survey brings its own trenches. It knows once somebody is there: those of the scene
	-- have said by then that they are.
	local own_trenches
	local arrival
	arrival = space.on("visitor.entered", function(event)
		local at = event.visitor:position()
		if not at then
			return
		end
		if own_trenches == nil then
			own_trenches = #trenches == 0
		end
		-- If the camp cannot go up now, the next arrival tries again.
		local stands, failed = pcall(set_up, at, own_trenches)
		if stands then
			arrival:cancel()
		else
			print(`The camp of {SITE} is not set up yet: {failed}`)
		end
	end)
end
kit.emit("roll_call", {})

space.every(REPORT_SECONDS, function()
	if survey and survey.left > 0 and #space.visitors() > 0 then
		announce(table.concat(progress(), " "))
	end
end)

space.define("label", function(question)
	return question.data.text
end)

space.on("visitor.entered", function(event)
	kit.tell(event.visitor, `{SITE}: relics lie in pieces under the trenches. The handbook is at every trench.`)
end)
