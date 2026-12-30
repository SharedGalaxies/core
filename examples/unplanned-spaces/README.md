# Unplanned Spaces

Two Shared Spaces that nobody designed the tools for: a dig and a fishing pond. They are made of a scene and scripts alone, with what [Scripting a Shared Space](../../docs/scripting.md) and [Scenes](../../docs/scenes.md) describe.

| Space | What happens there |
| --- | --- |
| `relic-survey` | Visitors dig up the pieces of a relic from three trenches, layer by layer, sort them in the field lab, and write the relic's label for the catalogue. Deep layers need a second visitor who braces the wall |
| `angling-derby` | Anglers fish heats at a pond, and whoever lands the most weight wins. SWG Restoration's players fish as their own server does, and everyone else takes a rod from the rack |

| Folder | |
| --- | --- |
| `scenes/dig_site` | A field with a field lab, three trenches, a spoil heap and a plinth |
| `scenes/derby_pond` | A field with a pond in it, from `samples.txt`. The pond has shallows and deeps around a buoy |
| `modules/relic_survey` | `sg.server.script.relic_survey.v1`: the dig. Its layers and relics are in `data/strata.tab` and `data/relics.tab` |
| `modules/angling_derby` | `sg.server.script.angling_derby.v1`: heats, the scales and the rod rack. Its fish are in `data/fish.tab` |
| `modules/restoration_angling` | `restoration.server.script.angling.v1`: fishing as SWG Restoration's server runs it. It is bound to that galaxy, and knows nothing of derbies |
| `scripts/site_office` | The dig's own script. It greets visitors and numbers the catalogue's entries |
| `scripts/warden` | The pond's own script. It changes how both fishing modules work there, without a change to either |
| `client` | Stand-in client files for the field: see [The field](#the-field) |

The dig and the derby use the platform's kit, `sg.server.script.kit.v1`, which is in [`modules/kit`](../../modules/kit), for questions that do not wait for ever and for parties.

Nothing that a visitor finds, catches or wins goes home with them ([ADR-0009](../../docs/adr/0009-visits-change-nothing-at-home.md)).

## Run it

Put the public key of your token issuer into `shared-core.toml`, then:

```sh
shared-core serve --config examples/unplanned-spaces/shared-core.toml
```

`shared-core config check` on the same file says what each Space needs, and `shared-core space try` plays one without a node. [The runbook](../../docs/mvp-runbook.md) says how galaxies connect. For these Spaces, their adapters also need:

- `sg.shared.capability.scene.v1` and `sg.shared.capability.world.v1` among [what they support](../../docs/mvp-runbook.md#connect-origin-adapters). The modules run on the Shared Core, so no galaxy has to list them.
- A `client-files.json` that lists the field and the object templates that the scenes and scripts name. `shared-core scene client-files` makes it from a client's files.
- For the pond, `sg.server.capability.double_hooks.v1`. Players of a galaxy without it watch from the shore.
- For Restoration's own fishing, `restoration.server.script.angling.v1` among what Restoration supports, and what the head of `modules/restoration_angling/angling.luau` asks of its server.

## The field

A scene outdoors needs a terrain file and its environment table from a client, and no client of the classic game has an empty field. `client/` has a small made-up one, `example_field`, with the hut that is the field lab. It is enough for `shared-core scene check` and for the tests, and no real client can load it. No galaxy has `sg.shared.assets.world.example_field.v1` among its asset packs either, so both Spaces are missing from every terminal until they have another world. To run the Spaces for players, change `[world]` and `files` in both `scene.toml` files to a world that their clients have, and move the objects to where its ground is flat. `scenes/derby_pond/samples.txt` is the ground of the pond: `shared-core scene ground` makes `pond.sgground` of it.

Nobody checked the object templates, sounds, effects and animations that the scenes and scripts name against a client. They are the names of the classic game as far as its builder remembers them. One that a client lacks is not shown or played there, and the Spaces work without.

## Let creators host them

`hosting.toml` has what a node adds to its configuration. Creators can then pick either scene and any of the three modules on the website, and set the site's name, the number of relics and the times of a dig, or the derby's name and the times of a heat.

A creator can make the whole pond of `shared-core.toml` with the derby and Restoration's fishing. The website suggests the fishing for players whose galaxy can use it, since it is bound to that galaxy. Restoration's players then fish as at home, everyone else takes a rod from the rack, and players of a galaxy without `sg.server.capability.double_hooks.v1` watch.

## Put the modules into another scene

**The dig** works in any scene. Trenches are objects with the script `trench` of the module, as many as the scene likes:

```toml
[[object]]
template = "object/tangible/camp/shared_camp_light_s1.iff"
name = "East trench"
use_label = "Work the trench"
at = [12, 4]

[[object.scripts]]
package = "sg.server.script.relic_survey.v1"
script = "trench"
```

| `id` | |
| --- | --- |
| `relic_sorting_table` | Where pieces are laid out |
| `relic_spoil_heap` | Where pieces turn up that nobody carries: those of visitors who left, and those lifted with full hands |
| `relic_plinth` | Where a restored relic is shown |
| `relic_survey_beacon` | Speaks the news of the survey, if the scene has one |

A scene without the first three gets them around the first visitor who arrives, and three trenches if it has none. What has no room there, beyond the edge of the scene for one, stands where that visitor arrived.

**The derby** needs a pond. The scene marks it with an object `derby_buoy` in the middle of the water, and says in its `data` how far from it the shore and the deep water are, in metres:

```toml
[[object]]
id = "derby_buoy"
template = "object/tangible/fishing/shared_marker.iff"
name = "Derby buoy"
at = [20, 4, 15]
data = { shore = 21, deep = 9 }
```

`derby_scales` and `derby_rods` are the scales and the rod rack. The derby puts them up beside the pond if the scene has none.

## What other scripts can do with them

| Event | Data |
| --- | --- |
| `sg.server.script.relic_survey.v1/piece.found` | `visitor`, `object` (the trench), `relic`, `piece`, `chipped` |
| `sg.server.script.relic_survey.v1/relic.restored` | `visitor`, `relic`, `label`, `chipped` |
| `sg.server.script.relic_survey.v1/survey.complete` | `relics` |
| `sg.server.script.angling_derby.v1/heat.begun` | `anglers` |
| `sg.server.script.angling_derby.v1/heat.over` | `visitor` (the winner, if any), `kilos` |
| `restoration.server.script.angling.v1/catch` | `visitor`, `fish`, `kilos`, `rarity` |
| `restoration.server.script.angling.v1/title` | `visitor`, `title` |

The derby counts a `catch` from the angling module of any galaxy, `<galaxy>.server.script.angling.v<N>`. A galaxy that writes one for its own fishing needs no change to the derby.

| Question | Asked | Answer |
| --- | --- | --- |
| `sg.server.script.relic_survey.v1/label` | Before a label goes into the catalogue, with `relic`, `era` and `text` | The label |
| `sg.server.script.angling_derby.v1/weigh` | For every fish that is landed in a heat, with `visitor`, `galaxy`, `fish`, `kilos` and `rarity` | What it counts, in kilos |
| `sg.server.script.angling_derby.v1/bite` | When a fish would bite on a rod from the rack, a while after the cast, with `visitor` and `zone` | `false` if nothing bites |
| `sg.server.script.angling_derby.v1/zone` | By other scripts, with `visitor` | `"deeps"`, `"shallows"` or `"none"` |
| `restoration.server.script.angling.v1/water` | Before Restoration casts for a player, with `visitor` | The water there, or `"none"` |

The warden answers four of them. That is all it takes to give the pond a measure of its own (small fry counts for nothing, a rare fish counts double), quiet hours after somebody rings the bell, and Restoration's fishing a pond to cast into.

## Tests

`crates/sg-platform-demo/tests/unplanned_spaces.rs` runs both Spaces on a real node, with players from SWG Restoration, SWG Source and a galaxy that plays no doubles. Galaxies crash and players vanish in the middle, and a creator makes both Spaces on the website.
