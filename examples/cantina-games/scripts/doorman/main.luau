-- Greets visitors and passes on what goes on at the games. It needs neither of them: a game that is not
-- here has no news.

local scene = require("sg.shared.capability.scene.v1")

-- From how many chips on everyone hears of a win.
local BIG_WIN = 60

space.on("visitor.entered", function(event)
	scene.tell(event.visitor, `Welcome, {event.visitor.name}. What you win or lose here stays here.`)
end)

space.on("sg.server.script.sabacc.v1/hand.won", function(event)
	if event.visitor and event.data.chips >= BIG_WIN then
		scene.tell(nil, `{event.visitor.name} cleans out the sabacc table with {event.data.hand}!`)
	end
end)

space.on("sg.server.script.crossed_signals.v1/round.over", function(event)
	if event.data.worked then
		scene.tell(nil, "Somewhere far away, somebody got the message.")
	end
end)
