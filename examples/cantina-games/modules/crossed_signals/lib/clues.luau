-- Makes up tunes, and splits what there is to know about one among those who have to play it.

local kit = require("sg.server.script.kit.v1")
local instruments = require("../data/instruments.tab")
local phrases = require("../data/clues.tab")

local clues = {}

-- Instruments by chance, but never the same twice in a row.
function clues.tune(length)
	local tune = {}
	while #tune < length do
		local next = instruments[math.random(#instruments)]
		if next ~= tune[#tune] then
			table.insert(tune, next)
		end
	end
	return tune
end

function clues.names(tune)
	local names = {}
	for _, instrument in tune do
		table.insert(names, instrument.name)
	end
	return table.concat(names, ", ")
end

local function times(count)
	return if count == 1 then "once" elseif count == 2 then "twice" else `{count} times`
end

-- A clue about one place in the tune, which is always true.
local function write(phrase, tune, place)
	local instrument, count = tune[place], 0
	local others = {}
	for _, known in instruments do
		if known ~= tune[#tune] then
			table.insert(others, known.name)
		end
	end
	for _, known in tune do
		if known == instrument then
			count += 1
		end
	end
	local words = {
		place = tostring(place),
		name = instrument.name,
		times = times(count),
		before = if place > 1 then tune[place - 1].name else nil,
		other = others[math.random(#others)],
	}
	return (string.gsub(phrase, "{(%w+)}", words))
end

-- A list of clues for each of `crew` players. Together they know every note. Each of them also has a
-- hint, by which a lie can be found out.
function clues.deal(tune, crew)
	local exact, hints = nil, {}
	for _, row in phrases do
		if row.kind == "place" then
			exact = row.text
		else
			table.insert(hints, row.text)
		end
	end
	local dealt, places = {}, {}
	for at = 1, crew do
		dealt[at] = {}
	end
	for place = 1, #tune do
		places[place] = place
	end
	for turn, place in kit.shuffle(places) do
		table.insert(dealt[(turn - 1) % crew + 1], write(exact, tune, place))
	end
	for _, known in dealt do
		table.sort(known)
		-- Every phrase makes sense from the second note on.
		table.insert(known, write(hints[math.random(#hints)], tune, math.random(2, #tune)))
	end
	return dealt
end

return clues
