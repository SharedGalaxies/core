-- What many games have in common: speech and sounds that cannot stop a game, questions that do not wait
-- for ever, objects that a scene may bring itself, and parties who gather and play together.

local scene = require("sg.shared.capability.scene.v1")

local kit = {}

-- The most that an object can say at once.
local MAX_SPEECH = 512

-- ---------------------------------------------------------------- Show
-- A package that does too much for a moment gets errors. A game goes on without its sounds then.

function kit.say(object, text)
	if (utf8.len(text) or 0) > MAX_SPEECH then
		text = string.sub(text, 1, utf8.offset(text, MAX_SPEECH) - 1) .. "…"
	end
	pcall(scene.say, object, text)
end

function kit.tell(to, text)
	pcall(scene.tell, to, text)
end

function kit.sound(path, options)
	pcall(scene.play_sound, path, options)
end

function kit.animate(who, animation)
	pcall(scene.animate, who, animation)
end

function kit.emit(name, data)
	pcall(space.emit, name, data)
end

-- ---------------------------------------------------------------- Words and numbers

-- "1 chip", "2 chips", "3 trenches", "4 bodies". A word with a plural of its own comes with it, as in
-- `kit.count(2, "fish", "fish")`.
function kit.count(number, thing, plural)
	if number == 1 then
		return `{number} {thing}`
	elseif plural then
		return `{number} {plural}`
	elseif string.find(thing, "[^aeiou]y$") then
		return `{number} {string.sub(thing, 1, -2)}ies`
	elseif string.find(thing, "[sxz]$") or string.find(thing, "[cs]h$") then
		return `{number} {thing}es`
	end
	return `{number} {thing}s`
end

-- "Han, Leia and Chewie"
function kit.names(visitors)
	local names = {}
	for _, visitor in visitors do
		table.insert(names, visitor.name)
	end
	local last = table.remove(names)
	if #names == 0 then
		return last or "nobody"
	end
	return `{table.concat(names, ", ")} and {last}`
end

-- A number that a creator chose, which can have a fraction, as a whole one within bounds.
function kit.whole(number, least, most)
	return math.clamp(math.floor(number), least, most)
end

function kit.shuffle(list)
	for last = #list, 2, -1 do
		local pick = math.random(last)
		list[last], list[pick] = list[pick], list[last]
	end
	return list
end

-- ---------------------------------------------------------------- Questions

-- Opens a window. `on_answer` gets the answer, or nil if there is none after `seconds`. Exactly one of
-- them comes, unless the question is cancelled first.
function kit.ask(visitor, question)
	local over = false
	local window, clock

	local function close()
		over = true
		if clock then
			clock:cancel()
		end
		if window then
			window:close()
		end
	end
	local function finish(answer)
		if not over then
			close()
			if question.on_answer then
				question.on_answer(answer)
			end
		end
	end

	-- There is no window for a visitor who has just left, whose `visitor.left` is on its way. This fails
	-- if the package has too many windows open for them, or does too much at once.
	local opened, result = pcall(visitor.open_window, visitor, {
		kind = question.kind,
		title = question.title,
		prompt = question.prompt,
		items = question.items,
		ok = question.ok,
		cancel = question.cancel,
		on_answer = finish,
	})
	if opened then
		window = result
	end
	if question.seconds then
		clock = space.after(question.seconds, function()
			finish(nil)
		end)
	end
	return { cancel = close }
end

-- Has a visitor pick one of `choices`, each with a `text` and a function `act`. `otherwise` is one more,
-- on the button that closes the window, and what happens if there is no answer. Before any of them,
-- `heard` is told whether there was one.
function kit.choose(visitor, question)
	local choices, otherwise = question.choices, question.otherwise
	local items = {}
	for _, choice in choices do
		table.insert(items, choice.text)
	end
	return kit.ask(visitor, {
		kind = "list",
		title = question.title,
		prompt = question.prompt,
		items = items,
		cancel = otherwise and otherwise.text,
		seconds = question.seconds,
		on_answer = function(answer)
			if question.heard then
				question.heard(answer ~= nil)
			end
			local choice = otherwise
			if answer and answer.confirmed then
				choice = choices[answer.index]
			end
			if choice and choice.act then
				choice.act()
			end
		end,
	})
end

-- Shows something that a visitor asked for, in place of what they asked for before.
local function instead(visitor, open)
	local state = visitor.state
	if state.kit_menu then
		state.kit_menu.cancel()
	end
	state.kit_menu = open()
end

function kit.menu(visitor, question)
	instead(visitor, function()
		return kit.choose(visitor, question)
	end)
end

function kit.note(visitor, title, text)
	instead(visitor, function()
		return kit.ask(visitor, { title = title, prompt = text })
	end)
end

-- ---------------------------------------------------------------- Objects

-- The object that the scene calls `id`, made usable as `new` says. If the scene has none, `new` is put
-- into it. Either way, the `script` of `new` is attached to it with its `args`.
function kit.furnish(id, new)
	local object = scene.find(id)
	if not object then
		return scene.spawn(new)
	end
	scene.change(object, { use_label = new.use_label })
	if new.script then
		space.attach(new.script, object, new.args)
	end
	return object
end

-- ---------------------------------------------------------------- Parties

local Party = {}
Party.__index = Party

-- Visitors who play together. `rules` has
--   least, most   how many can play
--   seconds       from when there are enough until it begins, so that others can still join
--   begin()       starts a round, which goes on until `over` or `disband`
--   left(visitor) somebody left during a round, whether the party or the space
function kit.party(rules)
	local self = setmetatable({ rules = rules, members = {}, playing = false, clock = nil }, Party)
	space.on("visitor.left", function(event)
		self:leave(event.visitor)
	end)
	return self
end

function Party:has(visitor)
	return table.find(self.members, visitor) ~= nil
end

function Party:is_full()
	return #self.members >= self.rules.most
end

-- Begins a round soon if there are enough, and waits for more otherwise.
function Party:wait()
	local enough = #self.members >= self.rules.least
	if enough and not self.clock then
		self.clock = space.after(self.rules.seconds, function()
			self.clock = nil
			self.playing = true
			self.rules.begin()
		end)
	elseif not enough and self.clock then
		self.clock:cancel()
		self.clock = nil
	end
end

function Party:join(visitor)
	if self:has(visitor) or self:is_full() then
		return false
	end
	table.insert(self.members, visitor)
	if not self.playing then
		self:wait()
	end
	return true
end

function Party:leave(visitor)
	local at = table.find(self.members, visitor)
	if not at then
		return false
	end
	table.remove(self.members, at)
	if self.playing then
		self.rules.left(visitor)
	else
		self:wait()
	end
	return true
end

-- Ends a round. Whoever is still in the party plays the next one.
function Party:over()
	self.playing = false
	self:wait()
end

-- Ends a round and the party. Returns who was in it.
function Party:disband()
	local members = self.members
	self.members = {}
	self:over()
	return members
end

return kit
