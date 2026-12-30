-- Crossed Signals: a coded tune has to be played on the band's instruments. Everyone knows only a part
-- of it, so they have to talk, and one of them may be an informer who wants it to fail.

local kit = require("sg.server.script.kit.v1")
local clues = require("./lib/clues")
local instruments = require("./data/instruments.tab")
local options = require("./options.json")
local rules = require("./texts/rules.txt")

local NOTES = kit.whole(options.notes, 3, 9)
local MISTAKES = kit.whole(options.mistakes, 1, 10)
local GATHER_SECONDS = kit.whole(options.gather_seconds, 1, 300)
local TUNE_SECONDS = kit.whole(options.tune_seconds, 5, 1800)
local VOTE_SECONDS = kit.whole(options.vote_seconds, 1, 300)
-- With fewer players, an informer would be found out at once.
local LEAST_WITH_INFORMER = 3
local LAST_CALL = 15

local party
-- The tune that is being played, or nil.
--   tune, step      the instruments, and how many of them have been played
--   mistakes, last  how many wrong notes there were, and who played the last one, right or wrong
--   crew            players who want it to work, each with `visitor` and `clues`
--   informer        the visitor who does not, if there is one
--   parts           windows with what each player knows, by the visitor's id
--   ballots         questions about who the informer is, by the visitor's id, once the tune is over
--   votes           whom each visitor suspects: a list of `voter` and `suspect`
local round

local receiver = kit.furnish("signals_receiver", {
	template = "object/tangible/terminal/shared_terminal_jukebox.iff",
	name = "Battered jukebox",
	use_label = "Tune in",
	position = { cell = 2, x = 4.75, z = 4.4, yaw = 3.14 },
})
for _, instrument in instruments do
	kit.furnish(`signals_{instrument.key}`, {
		template = instrument.template,
		name = instrument.name,
		use_label = "Play a note",
		position = instrument,
		script = "instrument",
		args = { key = instrument.key, sound = instrument.sound },
	})
end

local function say(text)
	kit.say(receiver, text)
end

local function score(visitor, points)
	visitor.state.score = (visitor.state.score or 0) + points
end

-- ---------------------------------------------------------------- What players know

local function member_of_crew(visitor)
	for at, member in round.crew do
		if member.visitor == visitor then
			return member, at
		end
	end
	return nil
end

local function show_part(visitor)
	local known
	if visitor == round.informer then
		known = `You are the INFORMER. The tune must fail, and nobody may suspect you.\n\nThe tune is: {clues.names(round.tune)}.`
	else
		local member = member_of_crew(visitor)
		known = `Your part of the tune of {NOTES} notes:\n\n{table.concat(member.clues, "\n")}\n\nTell the others what you know.`
		if round.informer then
			known ..= " One of them is an informer."
		end
	end
	local part = round.parts[visitor.id]
	if part then
		part.cancel()
	end
	round.parts[visitor.id] = kit.ask(visitor, { title = "Crossed Signals", prompt = known })
end

-- ---------------------------------------------------------------- The end of a round

local function close(windows)
	for _, window in windows do
		window.cancel()
	end
end

local join

local function disband()
	round = nil
	for _, visitor in party:disband() do
		kit.menu(visitor, {
			title = "Crossed Signals",
			prompt = "Listen for another tune?",
			seconds = 60,
			choices = {
				{
					text = "Play again",
					act = function()
						join(visitor)
					end,
				},
			},
		})
	end
end

local function call_off(reason)
	round.clock:cancel()
	close(round.parts)
	close(round.ballots)
	say(reason)
	disband()
end

-- Whether more of them suspect the informer than anyone else.
local function is_caught()
	local count = {}
	for _, vote in round.votes do
		local id = vote.suspect.id
		count[id] = (count[id] or 0) + 1
	end
	local against = count[round.informer.id] or 0
	for id, votes in count do
		if id ~= round.informer.id and votes >= against then
			return false
		end
	end
	return against > 0
end

local function count_points()
	local informer = round.informer
	for _, member in round.crew do
		score(member.visitor, if round.worked then 2 else 0)
	end
	if informer then
		local caught = is_caught()
		for _, vote in round.votes do
			if vote.suspect == informer and vote.voter ~= informer then
				score(vote.voter, 1)
			end
		end
		-- One who is found out has nothing from it, so plain sabotage does not pay.
		if not caught then
			score(informer, if round.worked then 1 else 3)
		end
		say(`{informer.name} was the informer, and {if caught then "was found out" else "got away with it"}.`)
	end
	local points = {}
	for _, visitor in party.members do
		table.insert(points, `{visitor.name} {visitor.state.score or 0}`)
	end
	if #points > 0 then
		say(`Points: {table.concat(points, ", ")}.`)
	end
	local worked = round.worked
	disband()
	kit.emit("round.over", { worked = worked })
end

local function voted(visitor, suspect)
	round.ballots[visitor.id] = nil
	if suspect then
		table.insert(round.votes, { voter = visitor, suspect = suspect })
	end
	if next(round.ballots) == nil then
		count_points()
	end
end

local function vote()
	say("Somebody here listened in for the Empire. Who was it?")
	for _, visitor in table.clone(party.members) do
		local choices = {}
		for _, suspect in party.members do
			if suspect ~= visitor then
				table.insert(choices, {
					text = suspect.name,
					act = function()
						voted(visitor, suspect)
					end,
				})
			end
		end
		round.ballots[visitor.id] = kit.choose(visitor, {
			title = "Who is the informer?",
			prompt = "The informer gets away unless most suspect them.",
			seconds = VOTE_SECONDS,
			choices = choices,
			otherwise = {
				text = "No idea",
				act = function()
					voted(visitor, nil)
				end,
			},
		})
	end
end

local function finish(worked, how)
	round.clock:cancel()
	round.worked = worked
	close(round.parts)
	round.parts = {}
	say(`{how} The tune was: {clues.names(round.tune)}.`)
	if worked then
		kit.sound("sound/music_event_figrin_dan.snd", { from = receiver })
	else
		kit.sound("sound/exp_ep3_radio_static.snd", { from = receiver })
	end
	if round.informer then
		vote()
	else
		count_points()
	end
end

-- ---------------------------------------------------------------- A round

local function last_call()
	say(`{LAST_CALL} seconds until the signal fades.`)
	round.clock = space.after(LAST_CALL, function()
		finish(false, "The signal fades away.")
	end)
end

local function begin()
	local players = kit.shuffle(table.clone(party.members))
	round = {
		tune = clues.tune(NOTES),
		step = 0,
		mistakes = 0,
		last = nil,
		crew = {},
		informer = nil,
		parts = {},
		ballots = {},
		votes = {},
		worked = nil,
		clock = nil,
	}
	if options.informer and #players >= LEAST_WITH_INFORMER then
		round.informer = table.remove(players)
	end
	local dealt = clues.deal(round.tune, #players)
	for at, visitor in players do
		table.insert(round.crew, { visitor = visitor, clues = dealt[at] })
	end
	if TUNE_SECONDS > LAST_CALL then
		round.clock = space.after(TUNE_SECONDS - LAST_CALL, last_call)
	else
		round.clock = space.after(TUNE_SECONDS, function()
			finish(false, "The signal fades away.")
		end)
	end
	kit.sound("sound/item_freq_jammer_short.snd", { from = receiver })
	say(`A coded tune of {NOTES} notes! {kit.names(party.members)}, play it on the instruments before it fades.`)
	for _, visitor in party.members do
		show_part(visitor)
	end
end

space.on(`{script.package}/note.played`, function(event)
	local visitor = event.visitor
	if not round or round.worked ~= nil or not party:has(visitor) then
		return
	end
	if visitor == round.last then
		return kit.tell(visitor, "Somebody else has to play the next note.")
	end
	local right = round.tune[round.step + 1]
	if event.data.key ~= right.key then
		round.mistakes += 1
		round.step, round.last = 0, visitor
		if round.mistakes >= MISTAKES then
			return finish(false, `{visitor.name} hits a wrong note, and the signal is lost.`)
		end
		local more = MISTAKES - round.mistakes
		return say(`{visitor.name} hits a wrong note. Start again from the first one! {more} more, and the signal is lost.`)
	end
	round.step += 1
	round.last = visitor
	if round.step == #round.tune then
		return finish(true, `{visitor.name} plays the last note, and the message goes out.`)
	end
	say(`{visitor.name} plays note {round.step} of {NOTES}. It fits.`)
end)

-- Nobody can play a tune alone, and what somebody knew must not leave with them.
local function left(visitor)
	if not round then
		return
	end
	local part, ballot = round.parts[visitor.id], round.ballots[visitor.id]
	round.parts[visitor.id] = nil
	if part then
		part.cancel()
	end
	local was_informer = visitor == round.informer
	local member, at = member_of_crew(visitor)
	if member then
		table.remove(round.crew, at)
	end
	if round.worked == nil and #round.crew < 2 then
		return call_off(`{visitor.name} is gone, and too few are left to play. The signal fades away.`)
	end
	if was_informer then
		round.informer = nil
		say(`{visitor.name} is gone, and was the informer!`)
		if round.worked ~= nil then
			close(round.ballots)
			return count_points()
		end
	elseif round.worked == nil then
		local heir = round.crew[math.random(#round.crew)]
		table.move(member.clues, 1, #member.clues, #heir.clues + 1, heir.clues)
		say(`{visitor.name} is gone. Somebody else has their part of the tune now.`)
		show_part(heir.visitor)
	end
	if ballot then
		ballot.cancel()
		voted(visitor, nil)
	end
end

-- ---------------------------------------------------------------- Joining

party = kit.party({
	least = 2,
	most = 8,
	seconds = GATHER_SECONDS,
	begin = begin,
	left = left,
})

function join(visitor)
	if party:has(visitor) then
		return
	end
	if round then
		return kit.tell(visitor, "The others are in the middle of a tune. Tune in again when it is over.")
	end
	if not party:join(visitor) then
		return kit.tell(visitor, "No more can listen at once.")
	end
	say(`{visitor.name} tunes in.`)
	if #party.members < party.rules.least then
		kit.tell(visitor, "The jukebox crackles. It takes at least one more to make out a signal.")
	end
end

receiver:on("object.used", function(event)
	local visitor = event.visitor
	local listening = party:has(visitor)
	if listening and round and round.worked == nil then
		return show_part(visitor)
	end
	local how = {
		text = "How to play",
		act = function()
			kit.note(visitor, "How to play Crossed Signals", rules)
		end,
	}
	local choices = { how }
	if listening then
		table.insert(choices, 1, {
			text = "Stop listening",
			act = function()
				if party:leave(visitor) then
					kit.tell(visitor, "You stop listening.")
				end
			end,
		})
	else
		table.insert(choices, 1, {
			text = "Listen for a signal",
			act = function()
				join(visitor)
			end,
		})
	end
	kit.menu(visitor, {
		title = "Crossed Signals",
		prompt = `Listening: {kit.names(party.members)}.`,
		choices = choices,
	})
end)

space.on("visitor.entered", function(event)
	kit.tell(event.visitor, "The jukebox here picks up strange signals. Use it to listen in with others.")
end)
