-- A sabacc table, attached to an object that visitors can use.

local kit = require("sg.server.script.kit.v1")
local hands = require("./lib/hands")
local options = require("./options.json")
local Round = require("./lib/round")
local rules = require("./texts/rules.txt")

local STAKE = kit.whole(options.starting_chips, 1, 1000000)
local ANTE = kit.whole(options.ante, 1, STAKE)
local ROUNDS = kit.whole(options.rounds, 1, 5)
local TURN_SECONDS = kit.whole(options.turn_seconds, 1, 300)
local DEAL_SECONDS = kit.whole(options.deal_seconds, 1, 300)
-- How far players can be from the table when the cards are dealt, in metres.
local REACH = 12
-- Who lets this many turns pass is away.
local MAX_MISSED = 2
-- From what everyone hears about a hand to the chips that each player is told of, in seconds.
local COUNT_SECONDS = 0.5

-- Speech has no "pot": game clients take that word for profanity.

local object = script.target
local party
-- The hand that is being played, or nil.
local round
-- Whose turn the table waits for: the `player`, the `question`, and the `step` that comes after it.
local turn
-- Chips that the last winners could not share.
local carried = 0
local dealt = 0

local function say(text)
	kit.say(object, text)
end

local function show_hand(player)
	kit.tell(player.visitor, `Your hand: {hands.list(player.cards)}. It makes {hands.name(player.cards)}.`)
end

-- ---------------------------------------------------------------- Seats

local function sit(visitor)
	if visitor.state.table then
		return kit.tell(visitor, "You already sit at a table.")
	end
	if not party:join(visitor) then
		return kit.tell(visitor, "Every seat is taken.")
	end
	local state = visitor.state
	state.table = object.id
	state.seat_gen = (state.seat_gen or 0) + 1
	state.missed = 0
	if (state.chips or 0) < ANTE then
		state.chips = STAKE
		kit.tell(visitor, `The house lends you {kit.count(STAKE, "chip")}. They are worth nothing outside.`)
	end
	say(`{visitor.name} sits down with {kit.count(state.chips, "chip")}.`)
	if party.playing then
		kit.tell(visitor, "You are in from the next hand on.")
	elseif #party.members < party.rules.least then
		kit.tell(visitor, "The cards are dealt once somebody else sits down.")
	end
end

local function stand_up(visitor, reason)
	visitor.state.table = nil
	party:leave(visitor)
	kit.tell(visitor, reason)
end

-- ---------------------------------------------------------------- A hand

local draw_turn, bet_turn

local function finish(remainder)
	carried = remainder
	round, turn = nil, nil
	party:over()
	if #party.members == 1 then
		say("The table waits for more players.")
	end
end

local function showdown()
	local live = round:live()
	if #live > 1 then
		for _, player in live do
			say(`{player.visitor.name} shows {hands.list(player.cards)}: {hands.name(player.cards)}.`)
		end
	end
	local players = round.players
	local winners, share, remainder = round:settle()
	local visitors = {}
	for _, winner in winners do
		table.insert(visitors, winner.visitor)
	end
	local each = if #winners > 1 then " each" else ""
	local verb = if #winners > 1 then "win" else "wins"
	say(`{kit.names(visitors)} {verb} {kit.count(share, "chip")}{each}.`)
	kit.sound("sound/ui_npe2_quest_credits.snd", { to = visitors })
	for _, winner in winners do
		kit.animate(winner.visitor, "pose_proudly")
	end
	local to_tell = {}
	for _, player in players do
		local visitor = player.visitor
		if party:has(visitor) then
			table.insert(to_tell, { visitor = visitor, gen = visitor.state.seat_gen })
		end
	end
	finish(remainder)
	if #to_tell > 0 then
		-- Clients show a system message at once and speech a little later.
		pcall(space.after, COUNT_SECONDS, function()
			for _, entry in to_tell do
				local visitor = entry.visitor
				if party:has(visitor) and visitor.state.seat_gen == entry.gen then
					kit.tell(visitor, `You have {kit.count(visitor.state.chips, "chip")}.`)
				end
			end
		end)
	end
	for _, winner in winners do
		kit.emit("hand.won", { visitor = winner.visitor, chips = share, hand = hands.name(winner.cards) })
	end
end

-- Goes on with `step`, unless only one player is left.
local function go_on(step)
	if #round:live() == 1 then
		showdown()
	else
		step()
	end
end

-- Lets a player choose what to do, and then goes on with `step`.
local function choose(player, title, prompt, step, choices, otherwise)
	for _, choice in choices do
		local act = choice.act
		choice.act = function()
			act()
			go_on(step)
		end
	end
	local state = player.visitor.state
	local owes = `The table stakes are {kit.count(round.pot, "chip")}. You have {state.chips}.`
	turn = {
		player = player,
		step = step,
		question = kit.choose(player.visitor, {
			title = title,
			prompt = `Your hand: {hands.list(player.cards)}\nIt makes {hands.name(player.cards)}.\n\n{owes} {prompt}`,
			choices = choices,
			otherwise = otherwise,
			seconds = TURN_SECONDS,
			heard = function(answered)
				turn = nil
				state.missed = if answered then 0 else state.missed + 1
			end,
		}),
	}
end

local function throw_in(player)
	return {
		text = "Throw in your hand",
		act = function()
			round:fold(player)
			say(`{player.visitor.name} is out.`)
			kit.animate(player.visitor, "dismiss")
		end,
	}
end

function draw_turn()
	local player = round:next()
	if not player then
		round:begin_bets()
		return bet_turn()
	end
	local name = player.visitor.name
	local stand = {
		text = "Stand",
		act = function()
			say(`{name} stands.`)
		end,
	}
	local choices = {
		stand,
		{
			text = "Draw a card",
			act = function()
				round:draw(player)
				say(`{name} draws a card.`)
				show_hand(player)
			end,
		},
	}
	for at, card in player.cards do
		table.insert(choices, {
			text = `Swap {hands.card(card)}`,
			act = function()
				round:swap(player, at)
				say(`{name} swaps a card.`)
				show_hand(player)
			end,
		})
	end
	table.insert(choices, throw_in(player))
	choose(player, `Sabacc: round {round.number} of {ROUNDS}`, "", draw_turn, choices, stand)
end

local function roll()
	local one, other = math.random(6), math.random(6)
	kit.sound("sound/item_dice.snd", { from = object })
	if one ~= other then
		say(`The dice show {one} and {other}.`)
	else
		say(`The dice show {one} twice. Sabacc shift! All hands are dealt anew.`)
		round:shift()
		for _, player in round:live() do
			show_hand(player)
		end
	end
	if round.number >= ROUNDS then
		return showdown()
	end
	round.number += 1
	round:begin_draws()
	draw_turn()
end

function bet_turn()
	local headroom = round:headroom()
	if round.high == 0 and headroom < ANTE then
		-- Nobody can open a bet.
		return roll()
	end
	local player = round:next()
	if not player then
		return roll()
	end
	local name, owed = player.visitor.name, round:owed(player)
	local call = {
		text = if owed > 0 then `Call {owed}` else "Check",
		act = function()
			round:call(player)
			say(if owed > 0 then `{name} calls.` else `{name} checks.`)
		end,
	}
	local choices = { call }
	for _, chips in { ANTE, 2 * ANTE } do
		if chips <= headroom then
			table.insert(choices, {
				text = `Raise by {chips}`,
				act = function()
					round:raise(player, chips)
					say(`{name} raises by {kit.count(chips, "chip")}.`)
				end,
			})
		end
	end
	local out = throw_in(player)
	table.insert(choices, out)
	local prompt = if owed > 0 then `It takes {owed} more to stay in.` else "Nobody has bet yet."
	choose(player, "Sabacc: your bet", prompt, bet_turn, choices, if owed > 0 then out else call)
end

local function deal()
	for _, visitor in table.clone(party.members) do
		if visitor.state.missed >= MAX_MISSED then
			stand_up(visitor, "You seem to be away, so somebody else can have your seat.")
		elseif (space.distance(visitor, object) or math.huge) > REACH then
			stand_up(visitor, "You are too far from the sabacc table to play on.")
		elseif visitor.state.chips < ANTE then
			stand_up(visitor, "You cannot pay the ante. The house lends you more if you sit down again.")
		end
	end
	local count = #party.members
	if count < party.rules.least then
		say("The table waits for more players.")
		return party:over()
	end
	-- Each hand, somebody else goes first.
	dealt += 1
	local order = {}
	for step = 1, count do
		table.insert(order, party.members[(dealt + step) % count + 1])
	end
	round = Round.new(order, ANTE, carried)
	carried = 0
	kit.sound("sound/item_sabaac_card_shuffle.snd", { from = object })
	say(`A new hand for {kit.names(order)}. The table stakes are {kit.count(round.pot, "chip")}.`)
	for _, player in round.players do
		show_hand(player)
	end
	round:begin_draws()
	draw_turn()
end

-- Whoever leaves during a hand loses what they paid into it.
local function left(visitor)
	local player = round and round:find(visitor)
	if not player or player.folded then
		return
	end
	round:fold(player)
	say(`{visitor.name} leaves the table. {kit.count(player.paid, "chip")} of theirs stay on the table.`)
	local current = turn
	local alone = #round:live() == 1
	if current and (alone or current.player == player) then
		current.question.cancel()
		turn = nil
		go_on(current.step)
	end
end

-- ---------------------------------------------------------------- The table

party = kit.party({
	least = 2,
	most = 6,
	seconds = DEAL_SECONDS,
	begin = deal,
	left = left,
})

object:on("object.used", function(event)
	local visitor = event.visitor
	local how = {
		text = "How to play",
		act = function()
			kit.note(visitor, "How to play sabacc", rules)
		end,
	}
	local choices, prompt
	if party:has(visitor) then
		prompt = `You have {kit.count(visitor.state.chips, "chip")}.`
		choices = {
			{
				text = "Leave the table",
				act = function()
					if party:has(visitor) then
						stand_up(visitor, "You leave the sabacc table.")
					end
				end,
			},
			how,
		}
	else
		prompt = `The ante is {kit.count(ANTE, "chip")}. At the table: {kit.names(party.members)}.`
		choices = {
			{
				text = "Sit down",
				act = function()
					sit(visitor)
				end,
			},
			how,
		}
	end
	kit.menu(visitor, { title = object.name, prompt = prompt, choices = choices })
end)

-- If the table is taken away, nobody wins the table stakes.
script.on_stop(function()
	if round then
		round:refund()
		kit.tell(party.members, "The sabacc table is gone. Everyone has back what they paid into this hand.")
	end
	for _, visitor in party.members do
		visitor.state.table = nil
	end
end)
