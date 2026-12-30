-- A trench, attached to an object that visitors can use. It is dug layer by layer with the tool that each
-- layer takes, and gives up what the survey buried in it.

local kit = require("sg.server.script.kit.v1")
local scene = require("sg.shared.capability.scene.v1")
local options = require("./options.json")
local strata = require("./data/strata.tab")
local handbook = require("./texts/handbook.txt")

-- How long a layer takes whose `seconds` are 1.
local DIG_SECONDS = math.clamp(options.dig_seconds, 0.1, 120)
-- From this layer down, nobody digs unless somebody else braces the wall.
local BRACE_FROM = kit.whole(options.brace_from_layer, 1, #strata + 1)
-- How far from the trench somebody can dig or brace, in metres.
local REACH = 6
local SCAN_SOUND = "sound/item_surveypad_lp.snd"
local SLUMP_EFFECT = "clienteffect/lair_damage_light.cef"

local trench = script.target
local package = script.package
-- How many layers are gone.
local cleared = 0
-- What lies in each layer: `relic`, `piece` and whether it is `chipped`.
local buried = {}
-- The work that is under way: `visitor`, `tool`, `layer` and its `clock`. Whoever is at it has
-- `state.digging`, which every trench sees, as nobody digs in two of them at once.
local dig
-- Who braces the wall, and what tells of their steps.
local bracer, steps

local tools = {}
for _, layer in strata do
	if not table.find(tools, layer.tool) then
		table.insert(tools, layer.tool)
	end
end

local function say(text)
	kit.say(trench, text)
end

local function effect(path)
	if path ~= "" then
		pcall(scene.play_effect, path, { from = trench })
	end
end

local function near(visitor)
	local metres = space.distance(visitor, trench)
	return metres ~= nil and metres <= REACH
end

local function is_deep(layer)
	return layer >= BRACE_FROM
end

-- Ends the work that is under way, whether it is done or not. Returns what it was.
local function down_tools()
	local job = dig
	dig = nil
	if job then
		job.clock:cancel()
		job.visitor.state.digging = nil
	end
	return job
end

-- ---------------------------------------------------------------- The wall

local function let_go()
	bracer = nil
	if steps then
		steps:cancel()
		steps = nil
	end
end

-- Nobody braces the wall any more. What was being dug under it has to be dug again.
local function slump(why)
	let_go()
	if dig and is_deep(dig.layer) then
		local job = down_tools()
		local digger, layer = job.visitor, strata[job.layer]
		effect(SLUMP_EFFECT)
		say(`{why} The wall slumps, and {digger.name} scrambles out. The {layer.name} is as it was.`)
	else
		say(why)
	end
end

local function brace(visitor)
	if bracer == visitor then
		return slump(`{visitor.name} lets go of the wall.`)
	elseif bracer then
		return kit.tell(visitor, `{bracer.name} braces the wall already.`)
	elseif dig and dig.visitor == visitor then
		return kit.tell(visitor, "You cannot brace the wall while you dig.")
	elseif not near(visitor) then
		return kit.tell(visitor, "You are too far from the trench.")
	end
	bracer = visitor
	steps = visitor:on("visitor.moved", function()
		if not near(visitor) then
			slump(`{visitor.name} walks away from the wall.`)
		end
	end)
	say(`{visitor.name} braces the wall of the {string.lower(trench.name)}.`)
end

-- ---------------------------------------------------------------- Digging

local function finish()
	local job = down_tools()
	local visitor, tool, layer = job.visitor, job.tool, strata[job.layer]
	if not near(visitor) then
		return say(`{visitor.name} wandered off, and the {layer.name} is as it was.`)
	end
	local find = buried[cleared + 1]
	if tool ~= layer.tool then
		if find and not find.chipped then
			find.chipped = true
			return say(`The {tool} gets nowhere in the {layer.name}, and something under it cracks.`)
		end
		return say(`The {tool} gets nowhere in the {layer.name}.`)
	end
	cleared += 1
	buried[cleared] = nil
	effect(layer.effect)
	if not find then
		return say(`{visitor.name} clears the {layer.name}. Nothing lies in it.`)
	end
	-- The survey hands it over, or puts it on the spoil heap if the visitor came by a find meanwhile.
	visitor.state.carrying = visitor.state.carrying or find
	say(`{visitor.name} lifts a piece of something out of the {layer.name}!`)
	kit.emit("piece.found", {
		visitor = visitor,
		object = trench,
		relic = find.relic,
		piece = find.piece,
		chipped = find.chipped,
	})
end

local function work(visitor, tool)
	local layer = strata[cleared + 1]
	if not layer then
		return kit.tell(visitor, "This trench is down to bedrock.")
	elseif dig then
		return kit.tell(visitor, `{dig.visitor.name} is in the trench already.`)
	elseif visitor.state.digging then
		return kit.tell(visitor, "You are at work in another trench already.")
	elseif visitor.state.carrying then
		return kit.tell(visitor, "Your hands are full. Take your find to the sorting table first.")
	elseif visitor == bracer then
		return kit.tell(visitor, "You cannot dig while you brace the wall.")
	elseif not near(visitor) then
		return kit.tell(visitor, "You are too far from the trench.")
	elseif is_deep(cleared + 1) and not (bracer and near(bracer)) then
		return kit.tell(visitor, "The wall would come down on you. Somebody else has to brace it first.")
	elseif layer.delicate and tool == layer.tool and visitor:posture() ~= "sitting" then
		return kit.tell(visitor, `Sit down by the trench to work on {layer.name}.`)
	end
	dig = { visitor = visitor, tool = tool, layer = cleared + 1 }
	dig.clock = space.after(layer.seconds * DIG_SECONDS, finish)
	visitor.state.digging = true
	kit.animate(visitor, "manipulate_low")
	kit.sound(layer.sound, { from = trench })
	say(`{visitor.name} sets to work on the {layer.name} with the {tool}.`)
end

local function scan(visitor)
	kit.animate(visitor, "search")
	kit.sound(SCAN_SOUND, { from = trench, to = visitor })
	for layer = cleared + 1, #strata do
		if buried[layer] then
			local name = string.lower(trench.name)
			return kit.tell(visitor, `The scanner shows something in layer {layer} of the {name}: {strata[layer].name}.`)
		end
	end
	kit.tell(visitor, `The scanner shows nothing in the {string.lower(trench.name)}.`)
end

-- ---------------------------------------------------------------- The menu

local function describe()
	local lines = {}
	local layer = strata[cleared + 1]
	if layer then
		table.insert(lines, `Layer {cleared + 1} of {#strata}: {layer.name}.`)
		if is_deep(cleared + 1) then
			table.insert(lines, "This deep, somebody else has to brace the wall while you dig.")
		end
	else
		table.insert(lines, "The trench is down to bedrock.")
	end
	if dig then
		table.insert(lines, `{dig.visitor.name} is at work with the {dig.tool}.`)
	end
	if bracer then
		table.insert(lines, `{bracer.name} braces the wall.`)
	end
	return table.concat(lines, "\n")
end

trench:on("object.used", function(event)
	local visitor = event.visitor
	local choices = {}
	for _, tool in tools do
		table.insert(choices, {
			text = `Use the {tool}`,
			act = function()
				work(visitor, tool)
			end,
		})
	end
	table.insert(choices, {
		text = "Scan the trench",
		act = function()
			scan(visitor)
		end,
	})
	table.insert(choices, {
		text = if bracer == visitor then "Let go of the wall" else "Brace the wall",
		act = function()
			brace(visitor)
		end,
	})
	table.insert(choices, {
		text = "Read the handbook",
		act = function()
			kit.note(visitor, "Field handbook", handbook)
		end,
	})
	kit.menu(visitor, {
		title = trench.name,
		prompt = describe(),
		choices = choices,
		otherwise = { text = "Step back" },
	})
end)

-- ---------------------------------------------------------------- The survey

space.on("visitor.left", function(event)
	if event.visitor == bracer then
		slump(`{event.visitor.name} is gone.`)
	end
	if dig and dig.visitor == event.visitor then
		down_tools()
	end
end)

trench:on(`{package}/bury`, function(event)
	local find = event.data
	buried[find.layer] = { relic = find.relic, piece = find.piece, chipped = false }
end)

space.on(`{package}/refill`, function()
	down_tools()
	let_go()
	cleared, buried = 0, {}
end)

space.on(`{package}/roll_call`, function()
	kit.emit("trench.ready", { object = trench })
end)

kit.emit("trench.ready", { object = trench })
