-- No fists tonight, a bolt counts double, and a parry makes the attacker dance instead of hurting.
local hooks = require("sg.server.capability.double_hooks.v1")

hooks.add_rules{ { tags = { "unarmed" }, block = true, notice = "No fists tonight." } }

space.decide("sg.server.script.lightning_duel.v1/hit", function(question, next)
    local hit = next()
    if question.data.is_parried then
        hit.damage, hit.text, hit.reaction = 0, "Dance!", "celebrate"
    else
        hit.damage, hit.text = 2, "-2"
    end
    return hit
end)
