-- The office of this dig. It welcomes visitors, numbers what goes into the catalogue, and tells everyone
-- of it. The survey itself is the module's, and knows nothing of this.

local scene = require("sg.shared.capability.scene.v1")

local SURVEY = "sg.server.script.relic_survey.v1"
-- The number of the last lot in the catalogue.
local lots = 0
-- Who catalogued how many relics, by name, so that it outlasts their visit.
local credits = {}

space.on("visitor.entered", function(event)
	scene.tell(event.visitor, `Welcome to the dig, {event.visitor.name}. Finds stay on site.`)
end)

-- Every label gets the number of its lot, whatever its finder called it.
space.decide(`{SURVEY}/label`, function(question, next)
	local label = next()
	if type(label) ~= "string" then
		label = question.data.text
	end
	lots += 1
	return `Lot {lots}: {label}`
end)

space.on(`{SURVEY}/relic.restored`, function(event)
	local by = if event.visitor then event.visitor.name else "somebody who has left"
	credits[by] = (credits[by] or 0) + 1
	scene.tell(nil, `The catalogue has a new entry by {by}: {event.data.label}.`)
end)

space.on(`{SURVEY}/survey.complete`, function()
	local names = {}
	for name, count in credits do
		table.insert(names, `{name} ({count})`)
	end
	table.sort(names)
	scene.tell(nil, `The site office thanks its cataloguers: {table.concat(names, ", ")}.`)
	credits = {}
end)
