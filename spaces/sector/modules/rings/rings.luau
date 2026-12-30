-- A race through the objects `ring1`, `ring2` and so on of a scene, in that order. It needs flight and
-- nothing else: no weapons and no hits.

local scene = require("sg.shared.capability.scene.v1")
-- Pilots, not walkers.
require("sg.shared.capability.flight.v1")

local RADIUS = 50

local course = {}
while true do
	local ring = scene.find(`ring{#course + 1}`)
	if not ring then
		break
	end
	table.insert(course, ring)
end

local best = nil

space.on("visitor.flew", function(event)
	local pilot = event.visitor
	-- Whoever only watches can fly along, but does not race.
	if pilot.role ~= "participant" then
		return
	end
	local race, now = pilot.state, event.data
	local last = race.last or now
	race.last = now
	local ring = course[race.next or 1]
	if not ring then
		return
	end
	-- How close the pilot came to the middle of the ring since it was last heard of.
	local at = ring:position()
	local x, y, z = last.x - at.x, last.y - at.y, last.z - at.z
	local to_x, to_y, to_z = now.x - last.x, now.y - last.y, now.z - last.z
	local length = to_x * to_x + to_y * to_y + to_z * to_z
	local way = 0
	if length > 0 then
		way = math.clamp(-(x * to_x + y * to_y + z * to_z) / length, 0, 1)
	end
	x, y, z = x + way * to_x, y + way * to_y, z + way * to_z
	local radius = (ring.data and ring.data.radius) or RADIUS
	if x * x + y * y + z * z > radius * radius then
		return
	end

	local passed = race.next or 1
	if passed == 1 then
		race.started = space.time()
	end
	-- What is told of it can fail if too much happens at once, so the race goes on before that.
	race.next = if passed < #course then passed + 1 else 1
	local seconds = space.time() - race.started
	local has_finished = passed == #course
	if has_finished and (not best or seconds < best) then
		best = seconds
	end
	space.emit("passed", { who = pilot.id, ring = passed })
	if not has_finished then
		scene.tell(pilot, `{passed} of {#course}`)
		return
	end
	space.emit("finished", { who = pilot.id, seconds = seconds })
	scene.tell(nil, string.format("%s finished in %.1f seconds. Best: %.1f", pilot.name, seconds, best))
end)
