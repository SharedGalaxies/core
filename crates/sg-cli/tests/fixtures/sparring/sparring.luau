-- Sparring as this galaxy's own server fights, between players of it, in any Shared Space.
--
-- The server runs its real attacks on the doubles, which are never saved. This module says what a blow
-- counts, by the weapon table that the server runs with at that moment, and keeps the score.
--
-- What the server has to do for it, through `sg.server.capability.double_hooks.v1`:
--   the commands tagged `melee`      asks before it runs one, with the `weapon` in `args`
--   the trigger `sparring.knockdown` before a blow knocks a double down. It waits for the answer
--   the table `datatables/weapon/weapons.tab`, with `max_damage` in each row
--   the call `sparring.recover`      sets the health of a double back to full, and nothing else
--
-- For other packages:
--   the event `hit`                  with the `target`, the `weapon` and the `points`

local hooks = require("sg.server.capability.double_hooks.v1")
local display = require("sg.shared.capability.gameplay_display.v1")
local scene = require("sg.shared.capability.scene.v1")

local WEAPON_TABLE = "datatables/weapon/weapons.tab"
-- Points to win a bout.
local BOUT = 100
-- More than any weapon does. A row beyond it is broken.
local MAX_DAMAGE = 1e6

-- ---------------------------------------------------------------- Rules

-- The server applies these at once and by itself. What must not happen belongs here, since a question
-- that nobody answers in time lets the command through.
hooks.add_rules({
	{ tags = { "ranged" }, block = true, notice = "Blades only." },
	{ tags = { "melee" }, suppress = { "damage" } },
})

-- ---------------------------------------------------------------- Commands

-- Asked before the server runs a command: nil leaves it as it is, `false` stops it, and a table runs
-- something else in its place.
space.decide("visitor.command", function(input)
	if not table.find(input.data.tags, "melee") then
		return nil
	end
	local target = input.data.target and space.visitor(input.data.target)
	if not target or target.galaxy ~= input.visitor.galaxy then
		scene.tell(input.visitor, "Pick a sparring partner from your own galaxy.")
		return false
	end
	return nil
end)

local function show_points(visitor, points)
	visitor.state.points = points
	display.set_attribute(visitor, "sparring", points, BOUT, "Sparring points")
end

-- Has the server make a fighter whole again. It answers with a result, or with why it did not.
local function recover(visitor)
	hooks.call(visitor, "sparring.recover", {}, function(_, failed)
		if failed then
			scene.tell(visitor, `You stay as you are: {failed}.`)
		end
	end)
end

local function hit(visitor, target, weapon, points)
	show_points(visitor, (visitor.state.points or 0) + points)
	display.fly_text(target, `-{points}`, { color = 0xFFD24A })
	space.emit("hit", { visitor = visitor, target = target.id, weapon = weapon, points = points })
	if visitor.state.points >= BOUT then
		scene.tell(nil, `{visitor.name} wins the bout against {target.name}.`)
		for _, fighter in { visitor, target } do
			show_points(fighter, 0)
			recover(fighter)
		end
	end
end

-- The command went ahead, whatever other packages made of it.
space.on("visitor.command", function(event)
	local visitor = event.visitor
	local target = event.data.target and space.visitor(event.data.target)
	local weapon = event.data.args and event.data.args.weapon
	if not target or type(weapon) ~= "string" or not table.find(event.data.tags, "melee") then
		return
	elseif target.galaxy ~= visitor.galaxy then
		-- Another package can have picked the target after the question above.
		return
	end
	-- A change to the server's table counts here at once, without a new version of the module.
	hooks.table(visitor, WEAPON_TABLE, weapon, function(row, failed)
		-- Either of them can have left by now.
		if not space.visitor(visitor.id) or not space.visitor(target.id) then
			return
		end
		local damage = row and row.max_damage
		if type(damage) ~= "number" or not (damage > 0 and damage <= MAX_DAMAGE) then
			scene.tell(visitor, `Nobody can say what that blow counts: {failed or "the table has no damage for it"}.`)
			return
		end
		hit(visitor, target, weapon, math.clamp(math.ceil(damage / 10), 1, BOUT))
	end)
end)

-- ---------------------------------------------------------------- Triggers

-- Nobody goes down in a sparring match.
space.decide("galaxy/sparring.knockdown", function(input)
	scene.tell(input.visitor, "You keep your feet.")
	return false
end)

space.on("visitor.entered", function(event)
	show_points(event.visitor, 0)
end)
