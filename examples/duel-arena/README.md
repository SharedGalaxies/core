# Duel arena

Two visitors at a time fight in a ring in a cantina, whichever galaxies they come from. The ring is a Script Module that knows nothing of fighting. The rules are modules of their own, and swapping them gives the same room another game:

| Space in `arena.toml` | Rules | What a duel is |
| --- | --- | --- |
| `duel-native` | `native_duel` | Each fighter's own abilities. Restoration's server runs the ability and rolls its damage. A Core3 galaxy has health, action and mind, and the module reads what an ability does from the galaxy's live table. A tenth of one fighter is a tenth of the other |
| `duel-lightning` | `lightning_duel` | Whatever the ability is at home, a strike is a bolt of lightning that takes one point. Ranged attacks do nothing, while melee strikes work up to 6 metres. A crouch at the right moment throws it back |
| `duel-relic` | `relic_duel` | Nobody is hurt. Whoever stands at the relic alone scores, a hit only staggers, and the relic bursts and moves. A crystal shields from one of those |
| `duel-house-rules` | `lightning_duel` and `scripts/house_rules` | Lightning as one house plays it |

Nobody dies, and nothing of a duel follows anyone home. It lives in scripts and in doubles that are never saved.

## Run it

Put a public key of `shared-core keygen` in place of `<BASE64_PUBLIC_KEY>` in `arena.toml`, and start the node:

```sh
cargo run --release --bin shared-core -- serve --config examples/duel-arena/arena.toml
```

The [MVP runbook](../../docs/mvp-runbook.md) shows how adapters connect to it. `hosting.toml` offers the same modules to creators on the Platform's website, once it has the keys that the [Platform runbook](../../docs/platform-runbook.md#connect-a-node) describes.

Use the terminal, choose an opponent, and step into the ring together when they accept. It begins after a countdown. Whoever gives up at the terminal, stays out of the ring, leaves or loses the connection loses. If both stay out at the same time, it is a draw. When time runs out, whoever is ahead wins. Whoever lacks `sg.server.capability.double_hooks.v1` watches.

A scene of your own can place the terminal and the ring as objects with the ids `duel_terminal` and `duel_ring`. Without them, `modules/duel_arena/options.json` says where they are: on the gallery of the classic cantina, to the right of the bar as seen from the pit. They stand on the floor there, whatever its height.

The configurations use the built-in `classic-cantina`, which needs no game files but has other walls and floor heights than the building that players see. For real clients, [compile the interior](../../docs/mvp-runbook.md#2-compile-a-sgcol-collision-artifact) and put it in place of `builtin_fixture`, along with the asset pack that the built-in one brings by itself:

```toml
collision_path = "cantina.sgcol"
scene.asset_packs = ["sg.shared.assets.classic_base.v1"]
```

## Change a rule

`scripts/house_rules` is all of it, and no module changes:

```lua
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
```

`sg.server.script.native_duel.v1/hit` works the same way. Its answer is the share of the opponent that a hit takes, from 0 to 1.

## Make rules of your own

A module offers rules to the ring, and several of them can be in one Space:

```lua
local duel = require("sg.server.script.duel_arena.v1")

local match = nil

duel.offer{
    id = script.package,
    name = "First blood",
    start = function(started)
        match = started
        match:rules{ { suppress = { "damage" }, suppress_fly_text = true } }
    end,
    command = function(_, by, input)
        if input.target then
            match:finish(by, "First blood.")
        end
        return false    -- the galaxy does not run its own
    end,
    leader = function() return nil end,
}
```

What a script sets up through `match` ends with the duel: `:rules`, `:bar`, `:state`, `:spawn`, `:after` and `:every`. `duel.strike` shows a blow. What only shows or says something goes through `duel.try(action, ...)`, so that the duel goes on if it fails. `modules/duel_arena/duel.luau` has the rest.

## What a galaxy needs

- For lightning and the relic, `sg.shared.capability.scene.v1`, `sg.server.capability.double_hooks.v1` and `sg.shared.capability.gameplay_display.v1`, and nothing that knows of duels.
- For its own abilities, a First-party Module such as `restoration_combat` or `core3_combat`, whose `module.toml` lists the operations, triggers and table that its server has to have. Another galaxy takes a module of its own and a file in `modules/native_duel/galaxies`.
- Its abilities have the tags `combat`, `ranged`, and `unarmed` where they apply, since rules go by those.

`crates/sg-platform-demo/tests/player_duel.rs` plays all of it.
