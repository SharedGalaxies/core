-- One of the instruments. It can always be played, and what that means is up to the conductor.

local kit = require("sg.server.script.kit.v1")

-- Between two times that it sounds, in seconds.
local REST = 0.3

local instrument, note = script.target, script.args
local ready = 0

instrument:on("object.used", function(event)
	if space.time() < ready then
		return
	end
	ready = space.time() + REST
	kit.sound(note.sound, { from = instrument })
	kit.emit("note.played", { visitor = event.visitor, object = instrument, key = note.key })
end)
