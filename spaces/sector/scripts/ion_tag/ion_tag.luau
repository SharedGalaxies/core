-- Ion tag: every weapon is a slow ion cannon, and one hit is enough.

space.decide("sg.server.script.dogfight.v1/weapon", function(_, next)
	local spec = next()
	if not spec then
		return false
	end
	spec.kind = "ion"
	spec.cooldown = 1
	return spec
end)

space.decide("sg.server.script.dogfight.v1/hit", function()
	return { damage = 1000000, pierces = true }
end)
