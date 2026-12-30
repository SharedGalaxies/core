-- Combat between ships, whichever galaxies their pilots are from.
--
-- This is the only place that says what is a hit. Galaxies report what their own pilots fire, once, and
-- take part in nothing else. Hull and shields exist only here, for as long as the visit lasts.
--
-- Other packages change the rules by deciding these questions, each with this `data`:
--   sg.server.script.dogfight.v1/weapon  { by, galaxy, weapon }: what a weapon does, or false to forbid
--   it sg.server.script.dogfight.v1/ship    { who, galaxy, template }: what a ship can take
--   sg.server.script.dogfight.v1/hit     { by, who, weapon, kind, side, damage, pierces }: { damage,
--   pierces },
--                              or false if nothing happens
--   sg.server.script.dogfight.v1/return  { who }: the pose where a pilot starts again
-- and hear of `sg.server.script.dogfight.v1/landed` and `sg.server.script.dogfight.v1/defeated`.

local flight = require("sg.shared.capability.flight.v1")
local display = require("sg.shared.capability.gameplay_display.v1")
local scene = require("sg.shared.capability.scene.v1")
local options = require("./options.json")
local weapons = require("./weapons.json")

local TICK = 0.1
-- Clients keep to the time between shots less exactly than a clock does.
local EARLY = 0.05
-- Where the defeated can start again: so many places around the middle, this part of the way to the edge.
local STARTS = 8
local START_APART = 0.2

-- What a hit sounds like in the cockpit.
local HIT_SOUNDS = { shield = "sound/cbt_hit_shield_xwing.snd", chassis = "sound/shp_hit_chassis.snd" }

local shots = {}
local ticking = nil

space.define("weapon", function(question)
	local spec = table.clone(weapons.default)
	for _, known in weapons.by_part_of_name do
		if string.find(question.data.weapon, known.part, 1, true) then
			for name, value in known do
				spec[name] = value
			end
			break
		end
	end
	return spec
end)

-- Does something that the fight has to go on without. It fails if too much happens at once, or if
-- another package decides wrongly, and then this returns nil.
local function try(action, ...)
	local is_done, result = pcall(action, ...)
	if is_done then
		return result
	end
	pcall(print, result)
	return nil
end

local function plain_ship()
	return {
		hull = options.hull,
		shield = options.shield,
		shield_regen = options.shield_regen,
		shield_delay = options.shield_delay,
	}
end

space.define("ship", plain_ship)

space.define("hit", function(question)
	return { damage = question.data.damage, pierces = question.data.pierces }
end)

-- How far the nearest of `rivals` is from a place.
local function room_at(place, rivals)
	local least = math.huge
	for _, rival in rivals do
		local x, y, z = place.x - rival.x, place.y - rival.y, place.z - rival.z
		least = math.min(least, math.sqrt(x * x + y * y + z * z))
	end
	return least
end

-- Places all around the middle of the scene, facing it and with nobody's speed.
local function starts()
	local info = scene.info()
	if not info.min or not info.min.y then
		return {}
	end
	local low, high = info.min, info.max
	local x, y, z = (low.x + high.x) / 2, (low.y + high.y) / 2, (low.z + high.z) / 2
	local apart = START_APART * math.min(high.x - low.x, high.z - low.z) / 2
	local places = {}
	for number = 1, STARTS do
		local angle = number / STARTS * 2 * math.pi
		table.insert(places, {
			x = x - apart * math.sin(angle),
			y = y,
			z = z - apart * math.cos(angle),
			yaw = angle,
		})
	end
	return places
end

-- Where the pilot began, or whichever start is farthest from everyone who is still up.
space.define("return", function(question)
	local pilot = question.data.who
	local best = pilot.state.arrival or pilot:flight()
	local rivals = {}
	for _, other in space.visitors() do
		local ship = other.state.ship
		local pose = other ~= pilot and ship and not ship.down and other:flight()
		if pose then
			table.insert(rivals, pose)
		end
	end
	if best and #rivals > 0 then
		local most = room_at(best, rivals)
		for _, place in starts() do
			local room = room_at(place, rivals)
			if room > most then
				best, most = place, room
			end
		end
	end
	return best
end)

local function weapon_of(visitor, weapon)
	return space.ask("sg.server.script.dogfight.v1/weapon", {
		by = visitor,
		galaxy = visitor.galaxy,
		weapon = weapon,
	}, false)
end

local function show(visitor)
	local ship = visitor.state.ship
	try(display.set_attribute, visitor, "hull", ship.hull, ship.can.hull)
	try(display.set_attribute, visitor, "shield_front", ship.front, ship.can.shield)
	try(display.set_attribute, visitor, "shield_back", ship.back, ship.can.shield)
end

-- A ship as good as new.
local function launch(visitor)
	local now = visitor:flight()
	if not now then
		return
	end
	local can = try(space.ask, "sg.server.script.dogfight.v1/ship", {
		who = visitor,
		galaxy = visitor.galaxy,
		template = now.template,
	}) or plain_ship()
	visitor.state.ship = {
		can = can,
		hull = can.hull,
		front = can.shield,
		back = can.shield,
		ready = {},
		hit_at = 0,
		safe_until = space.time() + options.safe_seconds,
	}
	show(visitor)
end

space.on("visitor.entered", function(event)
	if event.visitor.role == "participant" then
		launch(event.visitor)
	end
end)

-- Where a pilot first flies, wherever the scene or another package has put the ship before.
space.on("visitor.flew", function(event)
	local pilot = event.visitor
	pilot.state.arrival = pilot.state.arrival or pilot:flight()
end)

local function defeat(visitor, by)
	local id = visitor.id
	-- First of all, so that nobody is down who does not come back.
	space.after(options.respawn_seconds, function()
		local pilot = space.visitor(id)
		if pilot then
			local is_placed = try(function()
				return flight.place(pilot, space.ask("sg.server.script.dogfight.v1/return", { who = pilot }))
			end)
			if not is_placed and pilot.state.arrival then
				-- Something solid can be in the way there.
				try(flight.place, pilot, pilot.state.arrival)
			end
			launch(pilot)
		end
	end)
	visitor.state.ship.down = true
	try(space.emit, "defeated", { who = id, by = by.id })
	try(scene.play_effect, "clienteffect/combat_ship_hit_death.cef", { from = visitor })
	try(scene.tell, nil, `{by.name} shot down {visitor.name}.`)
end

local function land(shot, visitor, pose)
	local ship = visitor.state.ship
	local nose_x, nose_y, nose_z = flight.turn(pose, 0, 0, 1)
	local ahead = nose_x * shot.dx + nose_y * shot.dy + nose_z * shot.dz
	local side = if ahead < 0 then "front" else "back"
	local hit = space.ask("sg.server.script.dogfight.v1/hit", {
		by = shot.by,
		who = visitor,
		weapon = shot.weapon,
		kind = shot.spec.kind,
		side = side,
		damage = shot.spec.damage,
		pierces = shot.spec.pierces,
	}, false)
	if not hit or hit.damage <= 0 then
		return
	end
	local absorbed = if hit.pierces then 0 else math.min(ship[side], hit.damage)
	ship[side] -= absorbed
	ship.hull = math.max(0, ship.hull - (hit.damage - absorbed))
	ship.hit_at = space.time()
	show(visitor)
	local struck = if absorbed == hit.damage then "shield" else "chassis"
	-- The effect is an explosion around the ship, which would blind whoever sits in it.
	local others = {}
	for _, other in space.visitors() do
		if other ~= visitor then
			table.insert(others, other)
		end
	end
	try(scene.play_effect, `clienteffect/combat_ship_hit_{struck}.cef`, { from = visitor, to = others })
	try(scene.play_sound, HIT_SOUNDS[struck], { from = visitor, to = visitor })
	local color = if struck == "shield" then 0x66CCFF else 0xFF5533
	try(display.fly_text, visitor, `-{math.round(hit.damage)}`, { color = color })
	try(space.emit, "landed", { who = visitor.id, by = shot.by.id, side = side, damage = hit.damage })
	if ship.hull == 0 then
		defeat(visitor, shot.by)
	end
end

-- Whom a shot comes close enough to on its way during the last `seconds`, and who is first.
local function struck_by(shot, pilots, seconds, metres)
	local nearest, first = nil, 2
	for _, pilot in pilots do
		if pilot.visitor == shot.by or pilot.visitor.state.ship.down then
			continue
		end
		local pose = pilot.pose
		-- Both move, so this is the way of the shot as the pilot sees it.
		local x = shot.x - (pose.x - pose.vx * seconds)
		local y = shot.y - (pose.y - pose.vy * seconds)
		local z = shot.z - (pose.z - pose.vz * seconds)
		local to_x = shot.dx * metres - pose.vx * seconds
		local to_y = shot.dy * metres - pose.vy * seconds
		local to_z = shot.dz * metres - pose.vz * seconds
		local length = to_x * to_x + to_y * to_y + to_z * to_z
		local at = 0
		if length > 0 then
			at = math.clamp(-(x * to_x + y * to_y + z * to_z) / length, 0, 1)
		end
		x, y, z = x + at * to_x, y + at * to_y, z + at * to_z
		local is_close = x * x + y * y + z * z <= options.hit_radius * options.hit_radius
		if is_close and at < first then
			nearest, first = pilot, at
		end
	end
	return nearest
end

-- Takes a shot on its way until `now`, and returns whether it goes on after that.
local function advance(shot, pilots, now)
	local seconds = now - shot.at
	local metres = math.min(shot.spec.speed * seconds, shot.left)
	local struck = struck_by(shot, pilots, seconds, metres)
	if struck then
		land(shot, struck.visitor, struck.pose)
		return false
	end
	shot.at = now
	shot.left -= metres
	shot.x += shot.dx * metres
	shot.y += shot.dy * metres
	shot.z += shot.dz * metres
	return shot.left > 0
end

local function tick()
	local now = space.time()
	local pilots = {}
	for _, visitor in space.visitors() do
		local ship = visitor.state.ship
		local pose = ship and visitor:flight()
		if pose and now >= ship.safe_until then
			table.insert(pilots, { visitor = visitor, pose = pose })
		end
	end
	local flying = shots
	shots = {}
	for _, shot in flying do
		-- One that fails takes no other with it.
		if try(advance, shot, pilots, now) then
			table.insert(shots, shot)
		end
	end
	if #shots == 0 then
		ticking:cancel()
		ticking = nil
	end
end

space.decide("flight.fire", function(shot)
	local ship = shot.visitor.state.ship
	if not ship or ship.down or not weapon_of(shot.visitor, shot.data.weapon) then
		return false
	end
	local ready = ship.ready[shot.data.mount]
	if ready and space.time() < ready - EARLY then
		return false
	end
	return nil
end)

space.on("flight.fired", function(event)
	local visitor, data = event.visitor, event.data
	local ship = visitor.state.ship
	local spec = ship and weapon_of(visitor, data.weapon)
	if not spec then
		return
	end
	ship.ready[data.mount] = space.time() + spec.cooldown
	-- Nobody shoots from safety.
	ship.safe_until = 0
	table.insert(shots, {
		by = visitor,
		weapon = data.weapon,
		spec = spec,
		at = space.time(),
		left = spec.range,
		x = data.x,
		y = data.y,
		z = data.z,
		dx = data.dx,
		dy = data.dy,
		dz = data.dz,
	})
	ticking = ticking or space.every(TICK, tick)
end)

space.on("visitor.left", function(event)
	-- What someone fired who is gone hits nobody.
	for index = #shots, 1, -1 do
		if shots[index].by == event.visitor then
			table.remove(shots, index)
		end
	end
end)

space.every(1, function()
	local now = space.time()
	for _, visitor in space.visitors() do
		local ship = visitor.state.ship
		if not ship or ship.down or now - ship.hit_at < ship.can.shield_delay then
			continue
		end
		local full = ship.can.shield
		if ship.front < full or ship.back < full then
			ship.front = math.min(full, ship.front + ship.can.shield_regen)
			ship.back = math.min(full, ship.back + ship.can.shield_regen)
			show(visitor)
		end
	end
end)
