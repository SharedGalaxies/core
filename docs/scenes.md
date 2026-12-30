# Describing a scene

A scene is the world of a Shared Space: its ground, buildings and objects, and the scripts attached to them. It is written down in a `scene.toml` and made of files that game clients already have, or that they install or stream. Why it works this way is in [ADR-0012](adr/0012-scenes-are-data.md).

## An example

```toml
scene = "test/village"
files = ["client"]                       # folders with client files, relative to this file
pack = "sg.shared.assets.test_village.v1"          # where everything is from that does not say otherwise

[world]
terrain = "terrain/test_village.trn"
time = "18:30"                           # when a visitor arrives. Noon if left out

[ground]
heights = "village.sgground"
area = [-100, -100, 100, 100]            # where visitors can go: lowest x and z, highest x and z

[[building]]
id = "hall"
template = "object/building/test/shared_hall.iff"
at = [30, 0]
yaw = 90

[[object]]
id = "stall"
template = "object/tangible/test/shared_stall.iff"
name = "A stall"
use_label = "Browse"                     # the entry in the radial menu, for whoever is near
use_range = 4                            # how near, in metres. 10 if left out
at = [12, -6]
solid = { size = [3, 2], height = 2.5 }  # nobody walks through it
data = { wares = ["melons"] }            # for scripts

[[object.scripts]]
package = "market"
script = "stall"

[[object]]
template = "object/static/test/shared_speeder.iff"
building = "hall"
cell = "room2"                           # or its number in the building
at = [2, 9]

[[spawn]]
at = [0, 0]
```

- **Lengths** are in metres. **Angles** are in degrees: 0 looks north, along z, and 90 east.
- **`at`** is `[x, y, z]`, or `[x, z]` for a place on the ground or floor there. In a cell it is relative to the building.
- **`use_label`** lets visitors use the object from up to 10 metres away, or from its `use_range`, which is above 0 and at most 64. Whoever is further off is told "You are too far away to use that.", and for whoever only watches nothing happens. No script hears of either.
- **`[[object.scripts]]`** attaches a script of a package: one of the Space's own `scripts`, or a Script Module. The scene does not load the module by itself. List it in the Space's `uses`, or have something there require it, or the node does not start.
- **`pack`** can also be set for the world, a building, an object or an include. The Space then requires that asset pack, so list it under `asset_packs` in the configuration unless it is `sg.shared.assets.classic_base.v1`.
- **Visitors arrive** at the `[[spawn]]` called `default`, or else at the first one. A spawn can be in a cell. Whoever finds somebody standing there arrives on the nearest free spot within 4.5 metres instead, on the same floor and with nothing in between, so leave some room around it.

`shared-core scene check scene.toml` says everything that is wrong with a scene at once, and what visitors need for it. The Shared Core makes the same check before it starts, so nobody's client ever loads a broken scene. With `--strict` it fails for warnings too. [`shared-core config check`](scripting.md#trying-it-out) goes further and runs the scripts as well.

### What clients have

`sg.shared.assets.classic_base.v1` stands for the files that all clients of the classic game share. The platform has a starter list of it, with furniture, terminals, scenery, buildings, sounds, effects and animations:

```sh
shared-core scene catalogue              # all of it
shared-core scene catalogue lamp         # only what has this in its name
```

The check accepts templates that are on this list or among the scene's own `files`, and warns of any other, since nobody looked whether it exists. The list is far from complete, so such a template may well be good. A scene's own `files` do not say which clients have them: visitors are shown an object only once its template is on the list or [vouched for](mvp-runbook.md#what-clients-are-known-to-have) in the node's configuration, and `shared-core config check` names those that are missing. What one galaxy took out of its client is not known here either: [`sg_profile.py needs`](joining-as-a-galaxy.md#2-see-what-your-server-needs) tells its team.

## Where visitors can go

| | |
| --- | --- |
| `[ground]` with `heights` | They walk on ground of any shape |
| `[ground]` with `flat = 5` and an `area` | They walk on level ground |
| `[open]` with `area`, `low` and `high` | They move freely through empty space |
| `[flight]` | They fly ships, see [Flight](#flight) |
| None of these | They stay in the buildings |

`[ground]` also takes `max_slope`, the steepest ground in degrees that visitors can walk up, and `water`, the height of the water if it is not that of the terrain. Visitors swim on its surface. `[movement]` takes `run_speed` in metres per second and `step_height`, the highest step in metres that one move can take, 1 if left out. It holds indoors as well.

The Shared Core checks every step: speed, the edge of the area, slopes, floors, walls and doors. Outdoors, buildings stop visitors by themselves. Anything else that should do so needs a `solid`, either on its `[[object]]` or as a `[[solid]]` of its own, with a `height` and either a `radius` or a `size`. The `solid` of an object goes where a script moves the object, and is gone when the object is.

Everything has to be on the map of the terrain: whole buildings, and the places in them.

### Flight

```toml
[world]
terrain = "terrain/space_light1.trn"

[flight]
speed = 200                              # the fastest that any ship flies, in metres per second
radius = 4000                            # or an area with low and high
clearance = 10                           # how close the middle of a ship gets to anything solid

[[object]]
id = "rock"
template = "object/static/space/asteroid/shared_asteroid_iron_large_01.iff"
at = [250, 60, 700]
yaw = 40
pitch = 15
roll = 80
solid = { sphere = 60 }
```

A scene with `[flight]` requires `sg.shared.capability.flight.v1`, and its terrain is one of those that begin with `space_`, which clients take for a world that ships fly through. No other scene can have one. Visitors arrive in ships, which turn in every direction and stay where they are flown: nothing here has a floor. How they fight or race, if they do, is [up to scripts](scripting.md#flight).

It ends at a `radius` around its `center`, or at an `area` with `low` and `high`, at most 8,000 m from the middle. A ship that leaves it, gets faster than `speed`, or comes too close to a `solid` is put back to where it last was. Nose down is a positive `pitch`, and the right wing up a positive `roll`.

[`spaces/sector`](../spaces/sector) is such a scene, with three Spaces that differ in their rules only.

### Heights

A terrain file describes its heights as layers of noise, which only a game engine works out. Have a game client or server write down the height at every point of a square grid, one `x z height` per line, with a `1` at the end of the line where nobody can walk. Then:

```sh
shared-core scene ground samples.txt village.sgground
```

## The world

Every client needs a terrain file, even for a scene without ground: one that lacks the file closes. So a visitor whose client does not have the terrain is refused before it loads anything.

- **A terrain that clients have already** needs no `pack`. The scene then requires `sg.shared.assets.world.<name>.v1` with a fingerprint of the terrain file, and only clients with exactly that file can enter.
- **A new terrain** belongs to an asset pack like any other file, and is named with `pack` under `[world]`. `sg.shared.assets.classic_base.v1` and the packs of installed worlds cannot be named there, since neither says that a client has this terrain.

An adapter tells its client of the terrain only if it knows that both the terrain and its environment table are there. It knows that

- of a terrain that clients have already, if the client claims the world with the fingerprint of this terrain;
- of a pack that the client streamed, if the manifest of the pack lists both files;
- of a pack that is installed with the client, if the client claims it with the same `catalog_hash` that the adapter has for it, and both files are among the templates of the pack, since the hash covers nothing else. A claim without a hash is not enough.

A scene outdoors for real players therefore has one of these two. To begin without either, make a field for trials:

```sh
shared-core scene test-field my-field
shared-core scene check my-field/scene.toml
```

It is level, 120 m across, and has a hut with two rooms. Its files are made up, so only simulated visitors can enter it, as in `shared-core space try`. The marker `SIMULATED-ONLY.txt` among them makes every check say so. Change `[world]` and `files` before you invite players, and give the ground its [heights](#heights).

A terrain can be used if

- its file has everything that clients read: all of its `DATA`, every group and layer in `TGEN`, the families and heights that active layers use, and the map of its water and slopes. Clients close if a part is missing;
- its environment table, `datatables/environment/<name>.iff`, is there, complete, and has all 25 columns that clients read, in their order and of their types. Clients of game version 14.1 close if a column is missing, and show a magenta sky if there is no table;
- its name begins with `space_` if the scene has [`[flight]`](#flight), and only then;
- it has no rocks and trees of its own. Clients scatter those differently, so visitors would see each other walk through them. This is refused for a new terrain, and a warning for one that clients have already. Add rocks and trees as objects.

## Files from the game's tools

Buildings and objects can come from files that the game's own tools make:

```toml
[[include]]
file = "snapshot/test_village.ws"        # a world snapshot
area = [-50, -50, 50, 50]                # only this part of it

[[include]]
file = "interiorlayout/hall.ilf"         # the furniture of a building
building = "hall"
```

What cannot be in a scene is left out with a warning.

## Hosting it

```toml
asset_packs = [{ id = "sg.shared.assets.test_village.v1" }]

[[spaces]]
space_id = "village"
scene_path = "scenes/village/scene.toml"
scripts = [{ name = "market", path = "scripts/market" }]
```

Scripts find objects by their `id` with `scene.find`, read their `data`, and add, move, change and remove objects while the Space runs. [Scripting a Shared Space](scripting.md) has the details. Cells are numbered through all buildings in the order in which they are listed: if the first has two, the cells of the second begin at 3. Cell 0 is outdoors.

A scene has at most 20 buildings with 1,000 cells, and 500 objects to begin with.

## What an Origin Galaxy does, once

A galaxy does nothing for a new scene. Its adapter knows which files its clients have and takes part in every scene made of them:

```sh
shared-core scene client-files <folder with client files>... --out client-files.json
```

The list holds a fingerprint of every world that the client can load safely, and every object template. It changes only with the client. A galaxy that lists its asset packs on the Platform adds the `worlds` from there, such as `sg.shared.assets.world.space_light1.v1` for the sector in [`spaces/sector`](../spaces/sector): under `asset_packs` in its `[[galaxies]]` table, or with `PUT /api/v1/origin/support`. Until then, its terminals leave out every Shared Space with that world, and say which ones.

An Origin Adapter takes the same list with `AdapterClientConfig::with_installed`, and `sg.shared.capability.scene.v1` and `sg.shared.capability.world.v1` with `with_handler`. An Edge adapter then shows the scene by itself.

An object whose template a client lacks is not shown to it. A terrain or building that it lacks keeps the visitor out, since others would seem to walk through walls or on air.
