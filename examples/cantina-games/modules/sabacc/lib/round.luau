-- One hand of sabacc: who has which cards, who paid what, and who is next. It knows nothing of windows
-- or time. Chips are in the `state` of the visitors, so they are gone when the visit is.

local kit = require("sg.server.script.kit.v1")
local hands = require("./hands")

local Round = {}
Round.__index = Round

-- How often the bet can go up between two draws.
local MAX_RAISES = 3

function Round.new(visitors, ante, pot)
	local self = setmetatable({
		players = {},
		pot = pot,
		deck = hands.deck(),
		discards = {},
		number = 1,
		high = 0,
		raises = 0,
		queue = {},
	}, Round)
	for _, visitor in visitors do
		local player = { visitor = visitor, cards = {}, paid = 0, bet = 0, folded = false }
		table.insert(self.players, player)
		self:pay(player, ante)
		self:draw(player)
		self:draw(player)
	end
	return self
end

function Round:pay(player, chips)
	player.visitor.state.chips -= chips
	player.paid += chips
	self.pot += chips
end

function Round:find(visitor)
	for _, player in self.players do
		if player.visitor == visitor then
			return player
		end
	end
	return nil
end

-- Those who have not thrown in their hands.
function Round:live()
	local live = {}
	for _, player in self.players do
		if not player.folded then
			table.insert(live, player)
		end
	end
	return live
end

-- ---------------------------------------------------------------- Cards

function Round:draw(player)
	if #self.deck == 0 then
		self.deck, self.discards = kit.shuffle(self.discards), {}
	end
	table.insert(player.cards, table.remove(self.deck))
end

function Round:swap(player, at)
	table.insert(self.discards, table.remove(player.cards, at))
	self:draw(player)
end

function Round:fold(player)
	player.folded = true
	table.move(player.cards, 1, #player.cards, #self.discards + 1, self.discards)
	player.cards = {}
end

-- Everyone gets as many new cards as they had.
function Round:shift()
	local live = self:live()
	local held = {}
	for at, player in live do
		held[at] = #player.cards
		table.move(player.cards, 1, #player.cards, #self.discards + 1, self.discards)
		player.cards = {}
	end
	for at, player in live do
		for _ = 1, held[at] do
			self:draw(player)
		end
	end
end

-- ---------------------------------------------------------------- Turns

function Round:begin_draws()
	self.queue = self:live()
end

function Round:begin_bets()
	self.high, self.raises = 0, 0
	self.queue = self:live()
	for _, player in self.players do
		player.bet = 0
	end
end

-- Whose turn it is now, or nil if everyone had theirs.
function Round:next()
	while #self.queue > 0 do
		local player = table.remove(self.queue, 1)
		if not player.folded then
			return player
		end
	end
	return nil
end

-- By how much the bet can go up. Nobody has to pay more than they have, so there is only one pot.
function Round:headroom()
	if self.raises >= MAX_RAISES then
		return 0
	end
	local least = math.huge
	for _, player in self:live() do
		least = math.min(least, player.visitor.state.chips + player.bet - self.high)
	end
	return least
end

function Round:owed(player)
	return self.high - player.bet
end

function Round:call(player)
	local owed = self:owed(player)
	player.bet += owed
	self:pay(player, owed)
end

-- Everyone else has to answer it, beginning with whoever comes after the player.
function Round:raise(player, chips)
	self.high += chips
	self.raises += 1
	self:call(player)
	local live = self:live()
	local at = table.find(live, player)
	self.queue = {}
	for step = 1, #live - 1 do
		table.insert(self.queue, live[(at + step - 1) % #live + 1])
	end
end

-- ---------------------------------------------------------------- The end

function Round:winners()
	local best = {}
	for _, player in self:live() do
		local result = if best[1] then hands.compare(player.cards, best[1].cards) else 1
		if result > 0 then
			best = {}
		end
		if result >= 0 then
			table.insert(best, player)
		end
	end
	return best
end

-- Shares the pot out. Returns the winners, what each gets, and what cannot be shared.
function Round:settle()
	local winners = self:winners()
	local share = self.pot // #winners
	for _, winner in winners do
		winner.visitor.state.chips += share
	end
	return winners, share, self.pot - share * #winners
end

-- As if it had not been played. Those who left the Space have no chips any more.
function Round:refund()
	for _, player in self.players do
		local state = player.visitor.state
		if state.chips then
			state.chips += player.paid
		end
	end
end

return Round
