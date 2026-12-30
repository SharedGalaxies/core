-- The cards of sabacc and what a hand is worth. The best total is zero.

local kit = require("sg.server.script.kit.v1")

local hands = {}

-- Two sylops, which count zero, and from +1 to +10 and -1 to -10 in each of three suits.
function hands.deck()
	local cards = { { value = 0 }, { value = 0 } }
	for _, suit in { "circles", "squares", "triangles" } do
		for value = 1, 10 do
			table.insert(cards, { value = value, suit = suit })
			table.insert(cards, { value = -value, suit = suit })
		end
	end
	return kit.shuffle(cards)
end

local function signed(number)
	return if number > 0 then `+{number}` else tostring(number)
end

function hands.card(card)
	return if card.suit then `{signed(card.value)} of {card.suit}` else "Sylop"
end

function hands.list(cards)
	local names = {}
	for _, card in cards do
		table.insert(names, hands.card(card))
	end
	return table.concat(names, ", ")
end

local function total(cards)
	local sum = 0
	for _, card in cards do
		sum += card.value
	end
	return sum
end

local function is_pure(cards)
	return #cards == 2 and not cards[1].suit and not cards[2].suit
end

function hands.name(cards)
	if is_pure(cards) then
		return "a pure sabacc"
	end
	local sum = total(cards)
	return if sum == 0 then "sabacc" else signed(sum)
end

-- What decides between hands, the most important first. The lower number wins each time.
local function rank(cards)
	local sum, high = total(cards), -10
	for _, card in cards do
		high = math.max(high, card.value)
	end
	return {
		if is_pure(cards) then 0 else 1,
		math.abs(sum),
		if sum >= 0 then 0 else 1,
		-#cards,
		-high,
	}
end

-- Whether `a` beats `b` (1), loses to it (-1) or neither (0).
function hands.compare(a, b)
	local left, right = rank(a), rank(b)
	for at = 1, #left do
		if left[at] ~= right[at] then
			return if left[at] < right[at] then 1 else -1
		end
	end
	return 0
end

return hands
