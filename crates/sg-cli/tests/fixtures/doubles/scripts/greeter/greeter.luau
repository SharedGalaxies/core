-- Puts one object where visitors arrive. If players see it, can use it and read the answer, the galaxy
-- handles `sg.shared.capability.scene.v1`.

local scene = require("sg.shared.capability.scene.v1")

local place = scene.info().spawn
place.x += 2
local terminal = scene.spawn({
	template = "object/tangible/furniture/all/shared_frn_all_data_terminal_free_s1.iff",
	asset_pack = "sg.shared.assets.classic_base.v1",
	name = "Test terminal",
	use_label = "Use",
	position = place,
})

terminal:on("object.used", function(event)
	scene.tell(event.visitor, `It works, {event.visitor.name} of {event.visitor.galaxy}.`)
end)
