# Cantina games

A Shared Space with two games for players from any galaxies, made of scripts alone. They use what [Scripting a Shared Space](../../docs/scripting.md) describes and nothing else, so they also show how a larger script can be put together.

| Folder | |
| --- | --- |
| `modules/sabacc` | `sg.server.script.sabacc.v1`: cards and chips at a table, for two to six |
| `modules/crossed_signals` | `sg.server.script.crossed_signals.v1`: a tune in pieces, a band's instruments and perhaps an informer, for two to eight |
| `scripts/doorman` | The Space's own script. It greets visitors and spreads the news from both games |

Both games use the platform's kit, `sg.server.script.kit.v1`, which is in [`modules/kit`](../../modules/kit), for questions that do not wait for ever, for parties who gather and play together, and for counting in words.

The rules that players see are in [sabacc/texts/rules.txt](modules/sabacc/texts/rules.txt) and [crossed_signals/texts/rules.txt](modules/crossed_signals/texts/rules.txt).

Chips and points are in `visitor.state`. They are gone when the visit ends, and are worth nothing at home ([ADR-0009](../../docs/adr/0009-visits-change-nothing-at-home.md)).

## Run it

Put the public key of your token issuer into `shared-core.toml`, then:

```sh
shared-core serve --config examples/cantina-games/shared-core.toml
```

The configurations use the built-in `classic-cantina`, which needs no game files but has other walls and floor heights than the building that players see. For real clients, [compile the interior](../../docs/mvp-runbook.md#2-compile-a-sgcol-collision-artifact) and put it in place of `builtin_fixture`, along with the asset pack that the built-in one brings by itself:

```toml
collision_path = "cantina.sgcol"
scene.asset_packs = ["sg.shared.assets.classic_base.v1"]
```

[The runbook](../../docs/mvp-runbook.md) says how galaxies connect. For this Space, their adapters also need:

- `sg.shared.capability.scene.v1` among [what they support](../../docs/mvp-runbook.md#connect-origin-adapters). The modules run on the Shared Core, so no galaxy has to list them.
- A `client-files.json` that lists the table, the jukebox and the four instruments. Any client of the classic game has them. A node vouches for the table and the jukebox under `[[asset_packs]]`, as they are not on the platform's starter list. An object that is not in the list is not shown, and nobody can use it.

## Let creators host it

`hosting.toml` has what a node adds to its configuration. Creators can then pick either game or both on the website, and set the table's name, the chips, the ante and the times, the length of the tune, and whether there is an informer.

## Put the games into another scene

Each game puts up its own objects where the classic cantina has room, on the gallery around the bar. A scene that places them itself gives them these ids, and the game uses those instead:

| `id` | |
| --- | --- |
| `sabacc_table` | The table |
| `signals_receiver` | Where players tune in |
| `signals_kloo_horn`, `signals_mandoviol`, `signals_slitherhorn`, `signals_nalargon` | The instruments |

A scene with a building other than the classic cantina has to do this, as the places are numbers in that building. For more tables, attach the script to each:

```toml
[[object]]
template = "object/tangible/gambling/table/shared_table_base.iff"
name = "The back table"
use_label = "Play sabacc"
at = [3, 0]

[[object.scripts]]
package = "sg.server.script.sabacc.v1"
script = "table"
```

Other scripts can listen to `sg.server.script.sabacc.v1/hand.won` (`visitor`, `chips`, `hand`) and `sg.server.script.crossed_signals.v1/round.over` (`worked`).
