-- Puts up the sabacc table, unless the scene has an object `sabacc_table` to play at. A scene with more
-- tables attaches `table` to the others itself.

local kit = require("sg.server.script.kit.v1")
local options = require("./options.json")

local table_name = if string.match(options.table_name or "", "%S") then options.table_name else "Sabacc table"

kit.furnish("sabacc_table", {
	template = "object/tangible/gambling/table/shared_table_base.iff",
	name = table_name,
	use_label = "Play sabacc",
	position = { cell = 2, x = -6, z = 3 },
	script = "table",
})

space.on("visitor.entered", function(event)
	kit.tell(event.visitor, "There is a sabacc table here. Use it to sit down.")
end)
