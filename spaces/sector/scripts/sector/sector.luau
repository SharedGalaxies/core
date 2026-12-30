-- What happens in the sector whatever is played there: beacons mark how far one can fly, an asteroid
-- drifts and tumbles, and pilots arrive apart from each other.

local flight = require("sg.shared.capability.flight.v1")
local scene = require("sg.shared.capability.scene.v1")

local MARKED = 3500
local DRIFT = 8
local EVERY = 5

for _, side in { { 1, 0, 0 }, { -1, 0, 0 }, { 0, 1, 0 }, { 0, -1, 0 }, { 0, 0, 1 }, { 0, 0, -1 } } do
	scene.spawn{
		template = "object/static/space/beacon/shared_hyperspace_route_beacon_01.iff",
		asset_pack = "sg.shared.assets.classic_base.v1",
		name = "Edge of the sector",
		position = { x = side[1] * MARKED, y = side[2] * MARKED, z = side[3] * MARKED },
	}
end

local drifter = scene.spawn{
	template = "object/static/space/asteroid/shared_asteroid_iron_small_01.iff",
	asset_pack = "sg.shared.assets.classic_base.v1",
	position = { x = -900, y = 150, z = 900 },
}
local turns = 0
space.every(EVERY, function()
	turns += 1
	local to = {
		x = -900 + 600 * math.sin(turns / 20),
		y = 150,
		z = 900 - 600 * (1 - math.cos(turns / 20)),
		yaw = turns * 0.2,
		pitch = turns * 0.35,
		roll = turns * 0.1,
	}
	scene.move(drifter, to, DRIFT)
end)

-- Around the middle and facing it, so that the first two are opposite each other and in range.
local ANGLES = { 90, 270, 0, 180, 45, 225, 135, 315 }
local APART = 200

space.on("visitor.entered", function(event)
	local pilot = event.visitor
	-- Whoever only watches takes no place from those who play.
	if pilot.role ~= "participant" or not pilot:flight() then
		return
	end
	local taken = {}
	for _, other in space.visitors() do
		if other.state.slot then
			taken[other.state.slot] = true
		end
	end
	for slot, degrees in ANGLES do
		if not taken[slot] then
			local angle = math.rad(degrees)
			flight.place(pilot, {
				x = -APART * math.sin(angle),
				y = 0,
				z = -APART * math.cos(angle),
				yaw = angle,
			})
			pilot.state.slot = slot
			return
		end
	end
end)
