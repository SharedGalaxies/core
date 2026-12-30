-- No ordnance, and shields that come back twice as fast.

space.decide("sg.server.script.dogfight.v1/weapon", function(_, next)
	local spec = next()
	if spec and spec.kind == "ordnance" then
		return false
	end
	return spec
end)

space.decide("sg.server.script.dogfight.v1/ship", function(_, next)
	local ship = next()
	ship.shield_regen *= 2
	return ship
end)
