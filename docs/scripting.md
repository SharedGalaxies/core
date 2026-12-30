# Scripting a Shared Space

Scripts say what happens in a Shared Space. They are written in [Luau](https://luau.org), run on the Shared Core, and need no rebuild of it. Why it works this way is in [ADR-0011](adr/0011-scripts-are-sandboxed-luau.md). [`examples/duel-arena`](../examples/duel-arena/README.md) is a whole game made this way.

[The cantina games](../examples/cantina-games/README.md) are a whole example: two modules, and a Space that uses them.

## Packages

A package is a directory with a `module.toml`. All packages are made of the same parts and can use each other. The `id` says who publishes it:

| `id` | |
| --- | --- |
| `sg.server.script.<name>.v<N>`, `community.<author>.server.script.<name>.v<N>` | A **Community Module**, which any Space can load. `sg` is for those that come with the platform |
| `<galaxy>.server.script.<name>.v<N>` | A **First-party Module**, published by that Origin Galaxy. It can be [bound to the galaxy's server](#modules-of-a-galaxy) |
| A plain name such as `house_rules`, of lowercase letters, digits and `_` | The **own scripts of one Space**. They have no version, no galaxy ever has to support them, and no other Space can require them |

So whatever a Space, a module or a galaxy can require goes by a [full name](#names), and a plain name is only ever the name of a Space's own scripts. A Space's own scripts can go by a full name too, `space.server.script.<name>.v<N>`. A plain name cannot be the beginning of another kind of name: `visitor`, `object`, `flight`, `galaxy`, `space`, `script`, `sys`, `sg`, `community`, `client`, `server` and `shared` are taken.

```toml
id = "sg.server.script.lounge.v1"
main = "lounge.luau"             # what other packages get from require("sg.server.script.lounge.v1")
requires = ["sg.server.script.cards.v1"]   # needed only for what no script imports by name
uses_optional = []               # what it uses for the visitors who have it, and does without for others
asset_packs = ["sg.shared.assets.classic_base.v1"]
decides = ["visitor.say"]        # the questions that its scripts want to decide

[catalog]                        # the symbols of galaxies that its scripts use, see "Origin Runners"
restoration = ["buffs.ember_ward"]

[[attach]]
script = "house.luau"
to = "space"                     # one, for as long as the Space runs

[[attach]]
script = "guest.luau"
to = "visitors"                  # one for each visitor, for as long as the visit lasts
```

`require` takes a name in quotes:

| `require(...)` | Result |
| --- | --- |
| `"./lib/dice"`, `"../lib/dice"` | What another script of the package returns |
| `"./data/prices.json"`, `.toml`, `.tab` | A data table. `.tab` is the format of SWG servers |
| `"./texts/rules.txt"` | Any other file, as text |
| `"sg.server.script.cards.v1"` | What the `main` script of that module returns |
| `"sg.shared.capability.scene.v1"` | The functions under [The scene](#the-scene) |
| `"sg.server.capability.double_hooks.v1"` | Those under [Commands and hooks](#commands-and-hooks) |
| `"sg.shared.capability.gameplay_display.v1"` | Those under [Showing a game](#showing-a-game) |
| `"sg.shared.capability.flight.v1"` | Those under [Flight](#flight) |

Everything is read and checked when the Space starts. What scripts import counts as a requirement of the Space without being listed, unless it is in `uses_optional`. A module runs on the Shared Core, so it is no requirement itself; the Capabilities that it uses are.

## Configuration

```toml
[[modules]]
id = "sg.server.script.lounge.v1"
path = "modules/lounge"

[[spaces]]
space_id = "cantina"
builtin_fixture = "classic-cantina"
uses = ["sg.server.script.lounge.v1"]
decisions = { "visitor.say" = ["house_rules", "sg.server.script.lounge.v1"] }

[[spaces.scripts]]
name = "house_rules"
path = "scripts/house_rules"
```

Paths are relative to the configuration file. [Who can enter](#who-can-enter) explains `uses_optional` and `spectators`.

If more than one package lists the same question in `decides`, the Space does not start, and the message names the question and the packages. `decisions` settles it: those in the list are asked in that order, and those left out have no say.

### Options

A module that creators pick on the website can leave some things to them. Its package has an `options.json` with the defaults, and its scripts read it like any other data:

```json
{ "greeting": "Good evening." }
```

```lua
local options = require("./options.json")
```

The node's `[hosting]` table says [which of them creators can set](platform-runbook.md#let-creators-make-shared-spaces), and to what. In a creator's Space, the file has what they chose. Everywhere else it has the defaults. What is in it was checked, but text is still what somebody typed.

If two modules that a creator picked decide the same question, the scene's `decisions` go first and then the modules in the order in which they were picked. What comes with the scene and is left out of its `decisions` has no say there either.

## Scripts and what they are attached to

The scripts of a Space start with the Space, before anybody is there: when the node starts, or when a creator's Space is started or wakes up. They stop with it, when the node stops or when a creator's Space is stopped, changed, or [goes to sleep](platform-runbook.md#let-creators-make-shared-spaces) because nobody has been there for a while. Nothing that they know outlasts that, so a creator's Space that wakes up begins anew. A timer that a script sets as it starts runs with nobody there. Wait for `visitor.entered` with what somebody has to see.

A script runs from top to bottom when it starts, and lives on in the handlers it sets up. It stops with what it is attached to, and its handlers, timers, windows, objects and attached scripts go with it. A script started by `space.attach` or `scene.spawn` also stops with the script that started it. A [scene](scenes.md) can attach scripts to its objects as well, which then run from the start.

| `script.` | |
| --- | --- |
| `target` | The visitor or object it is attached to, or nil for the Space |
| `args` | What it was started with |
| `package`, `name` | Where it is from |
| `on_stop(function)` | Runs when it stops |
| `stop()` | Stops it |

## Events

```lua
space.on("visitor.entered", function(event)
    print(event.name, event.visitor.name, event.data.title)
end)
```

An event has a `name`, `data`, and the `visitor` and `object` that it is about, if any. In the name that `on` takes, a `*` stands for what may differ:

- **At the end**, it stands for whatever follows, or for nothing: `"galaxy/*"` is every event of a galaxy, and `"*"` is every event.
- **Anywhere else**, it stands for one or more characters without a `.` or `/`, so it stays within one part of the name. `"*.server.script.angling.*/catch"` hears the `catch` of any version of the module `angling` of any galaxy, `swg-source.server.script.angling.v2/catch` for one. It does not hear `community.ada.server.script.angling.v1/catch`, whose owner has two parts.

The names of questions in `decide` and `decides` are always whole.

| Name | `data` |
| --- | --- |
| `visitor.entered` | `name`, `galaxy`, `character`, `title`, `role`, `supports` |
| `visitor.left` | `reason`: `left`, `kicked` or `disconnected` |
| `visitor.moved` | `cell`, `x`, `y`, `z`, `yaw`, `speed` |
| `visitor.flew` | The pose of its ship, as `visitor:flight()` has it. Only in a scene for [flight](#flight) |
| `flight.fired` | `shot`, `weapon`, `mount`, `x`, `y`, `z`, `dx`, `dy`, `dz`, `target`, `data` |
| `visitor.said` | `text` |
| `visitor.emoted` | `emote`, `target` |
| `visitor.posture` | `posture`: `standing`, `crouched`, `prone`, `sitting` or `lying_down` |
| `visitor.command` | `command`, `tags`, `args`, `target` |
| `object.used` | Nothing. The visitor stood within the object's `use_range`, or 10 metres if it has none. Whoever is further away reads "You are too far away to use that.", and whoever [only watches](#who-can-enter) nothing. No script hears of either |
| `galaxy/<name>` | What the visitor's Origin Galaxy passes on, or what its server is about to do with the visitor's double. The galaxy chooses the name and the data. What it passes on takes `sg.server.capability.events.v1` in the Space's `uses` or `uses_optional` |
| `<package>/<name>` | What a package sends with `space.emit(name, data)` |

`visitor:on(...)` and `object:on(...)` hear only what is about that visitor or object. Each `on` returns a handle with `:cancel()`.

## Decisions

A question is asked before something happens. The package lists it in `decides`.

```lua
space.decide("visitor.say", function(input, next)
    if input.data.text == "secret" then
        return false                                   -- it does not happen
    end
    return { text = string.upper(input.data.text) }    -- it happens like this
end)
```

Returning nothing leaves it to the next one, and `next()` asks them and returns their answer. They are asked only once, so if they fail, `next()` raises the same error each time. The questions are `visitor.say`, `visitor.emote`, `visitor.posture`, `visitor.move`, [`visitor.command`](#commands-and-doubles), and `visitor.fly` and `flight.fire` in a scene for [flight](#flight), with the data of the event that follows. So is every `galaxy/<name>` for which the galaxy waits.

Packages can put questions to each other as well. `space.define(name, function)` answers `<package>/<name>` for `space.ask("<package>/<name>", data, default)`, and other packages can decide it before that. Each function gets the question as `question.data`.

A script that has not decided a quarter of a second after the visitor did something is not waited for, and what it decides later does not count. Until then, whatever else the visitor does waits as well, so it happens in the order in which they did it. Scripts are asked about the next thing once they have heard of everything before it. A game client shows its own player's speech and emotes at once, so a speaker sees what they typed even if a script refuses or changes it. Everyone else sees the result.

## The Space

| `space.` | |
| --- | --- |
| `id` | Name of the Space |
| `visitors()`, `visitor(id)` | Everyone who is there, or one of them |
| `emit(name, data)` | Sends an event to every package |
| `after(seconds, function)`, `every(seconds, function)` | Timers, with `:cancel()` |
| `attach(script, target, args)` | Starts a script of the package on a visitor, an object or, without a target, the Space. Returns a handle with `:stop()` |
| `distance(a, b)` | Metres between visitors, objects or places, also from one cell to another, or nil if one of them is gone |
| `time()`, `clock()` | Seconds since the scripts started, and since 1970 |

Visitors and objects have `kind`, `id`, `name`, `state` and `:position()`. Visitors also have `galaxy`, `character`, `title`, `role` (`participant` or `spectator`), `modules` (the ids of the Script Modules they have), `:supports(id)` and `:posture()`. Objects have

- `key`, the `id` that the scene gives them, or nil. Their own `id` is a number;
- `template`;
- `data`, which is what the scene says about them;
- `use_range`, or nil if visitors can use them from the usual 10 metres.

`state` is a table for the package's own notes about them. Nobody else sees it, and it goes when they do.

## Windows

```lua
visitor:open_window{
    kind = "list",             -- or "message", which it is if left out, or "input"
    title = "Bar",
    prompt = "What will it be?",
    items = { "Blue milk", "Water" },
    ok = "Order",              -- the buttons. "OK" and "Cancel" if left out
    cancel = "Not now",
    on_answer = function(answer)
        if answer.confirmed then
            print(visitor.name, "wants", answer.item)
        end
    end,
}
```

An answer has `confirmed`, the `index` and `item` of the chosen row, and the `text` of an input. It goes to the script that opened the window and nowhere else, however many windows are open. `max_length` is how many characters an `input` takes, 127 if left out. The window has `:close()`. It stays open until the player answers, so a question that must not wait for ever needs a timer that closes it, which `ask` in [`sg.server.script.kit.v1`](../modules/kit) has. For a visitor who has left, `open_window` returns nil.

## The scene

```lua
local scene = require("sg.shared.capability.scene.v1")
```

| `scene.` | |
| --- | --- |
| `spawn{ template, asset_pack, name, use_label, use_range, position, script, args }` | Puts an object into the scene. With a `use_label`, visitors can use it, from `use_range` metres away: above 0 and up to 64, or 10 if left out. `script` is attached to it |
| `find(id)` | The object that the scene describes under that `id`, or nil if it is gone |
| `objects()` | Every object that is there, from the scene and from scripts, in the order in which they came |
| `info()` | What the scene is, [below](#the-lay-of-the-land) |
| `ground(x, z)`, `water(x, z)` | The height of the ground and of the water at a place outdoors. `ground` is nil where visitors cannot go, `water` where it is dry, and both in a scene without an outdoors |
| `change(object, { template, asset_pack, name, use_label, use_range })` | Changes what is given and leaves the rest. An empty `use_label` ends its use |
| `move(object, place, speed)`, `remove(object)` | Without a speed, it is there at once |
| `say(object, text, { to })` | Only objects can be made to speak |
| `animate(who, animation, { to })` | `who` is a visitor or an object |
| `play_sound(path, { from, to })`, `play_effect(path, { from, to })` | `from` is a visitor, an object or a place |
| `tell(to, text)` | A system message |

`to` is a visitor or a list of them. Without it, everyone who is near enough sees or hears it, or everyone at all in a scene for [flight](#flight), and `tell(nil, text)` reaches everyone. Near enough is within 32 metres, unless the Space has a `spatial_chat_range` of its own. News that nobody should miss belongs in `tell`. A place is `{ cell, x, y, z, yaw }`. Without a `y` it is on the floor or the ground there, the lowest one if there are several, so furniture stands on the floor of whatever building the Space has. That fails where there is no floor, as between ships. Cell 0 is outdoors, and the others are [numbered through all buildings](scenes.md#hosting-it). A place in a cell is relative to its building.

`say`, `animate`, `play_sound`, `play_effect` and `tell` return whether it was done. See [who has just left](#who-has-just-left).

A package can move, change and remove its own objects and those that the scene describes. Whoever enters later sees the scene as it is then.

`visitor.entered` comes when the visitor's client has the scene, a few seconds after it began to load. The loading screen can cover it for 20 seconds, so do not start anything timed before that.

A client that lacks the template of an object does not show it. What it says then arrives as a system message.

### The lay of the land

A script that is meant for any scene can look around in it:

```lua
local info = scene.info()
print(info.kind)                       -- "indoor", "outdoor" or "space"
print(info.spawn.x, info.spawn.z)      -- where visitors arrive, a place like any other
if info.min then
    print(info.min.x, info.max.x)      -- the corners of where visitors can go, with x and z
end

for _, object in scene.objects() do
    if object.data and object.data.hides then
        object:on("object.used", search)
    end
end

-- Something on the ground, 5 metres north of where visitors arrive.
local x, z = info.spawn.x, info.spawn.z + 5
if info.kind == "outdoor" and scene.ground(x, z) then
    scene.spawn{ template = CRATE, position = { x = x, z = z } }
end
```

`min` and `max` go around all of the scene. Indoors, that is the ground that its buildings cover, so ask `info.kind` whether there is an outdoors. They are nil only if nobody knows how far the scene goes. They have a `y` only where the scene limits it, as in one for [flight](#flight).

### Who has just left

A visitor can leave at any moment, also before a script has heard `visitor.left`. What is shown, played or told then does nothing and returns `false`: `say`, `animate`, `play_sound`, `play_effect` and `tell` of the scene, everything under [Showing a game](#showing-a-game), and `place` and `show_shot` under [Flight](#flight). The same goes for something that is for certain visitors only, if none of them is there any more. If one of them is, it returns `true`. An empty list is for nobody, so `to = {}` shows, plays and tells nothing, and returns `true` as well: nobody it was for has left.

Everything else that is wrong is still an error, whoever has left: an argument that does not fit, an object that is gone, or [too much at once](#limits). So these calls need no `pcall`, which would hide such mistakes. `add_rules`, `call` and `table` under [Commands and hooks](#commands-and-hooks) do fail for a visitor who has left.

## Commands and hooks

On a visit, `sg.server.capability.double_hooks.v1` lets scripts intercept commands, register fast rules, and query visit-local character state without mutating saved Home data ([ADR-0013](adr/0013-layered-flexible-scripts-and-capabilities.md)). The platform knows no combat: names of commands, attributes and numbers are the galaxy's or the script's, and mean nothing to the Shared Core.

Each command that a player uses is a question first, and an event once it goes ahead:

```lua
local display = require("sg.shared.capability.gameplay_display.v1")

space.decide("visitor.command", function(input)
    local target = input.data.target and space.visitor(input.data.target)
    if target and table.find(input.data.tags, "melee") then
        display.act{ actor = input.visitor, target = target,
                     effect = "clienteffect/pl_force_lightning.cef" }
        display.fly_text(target, "-1", { color = 0x66CCFF })
        return false                                        -- the galaxy does not run its own
    end
    return { command = "slash", args = { power = 2 } }     -- it runs this instead
end)
```

`command` is in lowercase, `tags` are the kinds that the galaxy counts it to, such as `ranged`, and `args` is what comes with it. If the target is a visitor, `target` is its id. If it is an object, it is `input.object`.

| `hooks.` | |
| --- | --- |
| `add_rules(rules, visitor)` | Sets [rules](#rules) up for one visitor or, without one, for everyone. Returns a handle with `:cancel()` |
| `call(visitor, operation, args, function(result, failed))` | Has the visitor's galaxy do something with the double. The galaxy says which operations there are. A visitor or object as `args.target` is the target |
| `table(visitor, table, row, function(row, failed))` | Reads a row of a table that the visitor's galaxy runs with at that moment |

The function gets the result, or nil and the reason. That includes a galaxy that has not answered after 5 seconds. An answer that comes later, or after the visit, reaches nobody.

### Rules

A question takes the way to the Shared Core and back. A rule is applied by the galaxy at once, so that no player sees something that a script takes back a moment later.

```lua
hooks.add_rules{
    { tags = { "ranged" }, block = true, notice = "No blasters here." },
    { commands = { "melee*" }, suppress = { "damage" }, suppress_fly_text = true },
    { multiply = { run_speed = 1.5 }, set = { armor = 0 } },
}
```

A rule covers the `commands` it names, also by their beginning before a `*`, and those with one of its `tags`. Without either, it covers everything that the double does. Nobody is asked about a command that a rule blocks. `suppress` lists up to 16 kinds of outcome that the galaxy holds back, in lowercase: with `damage`, a blow lands and hurts nobody. A galaxy says which ones it knows, and passes over the others. `suppress_fly_text` keeps its own numbers from floating up. Of the numbers in `multiply` and `set`, a galaxy knows those that it says it does.

**What must not happen belongs in a rule.** If the Shared Core does not answer in time, a galaxy runs the command as it was. It runs none for a spectator, or in a Space without `sg.server.capability.double_hooks.v1`.

## Showing a game

`sg.shared.capability.gameplay_display.v1` changes what players see and nothing else. `who` is a visitor or an object. Of objects, a package can give attributes and states only to its own and those of the scene.

| `display.` | |
| --- | --- |
| `set_attribute(who, name, current, maximum, label)` | Shows a number. Its `name` is up to 64 lowercase letters, digits, `_`, `-`, `.` and `/`. The `label` is what players read instead of the name, as in "Catch in kg", in up to 127 characters. Without a `maximum` or a `label`, that stays as it was, and the label `""` takes it away |
| `clear_attribute(who, name)` | Shows it no longer |
| `set_state(who, name, { label, effect, seconds })` | Shows a buff or another condition, until `clear_state` if there are no `seconds` |
| `clear_state(who, name)` | |
| `fly_text(who, text, { color, to })` | Lets text float up. A `color` is a number such as `0xFF0000` |
| `act{ actor, target, animation, reaction, travel_effect, effect, to }` | Shows something that the `actor` does, perhaps to a `target`: a blow, a spell, a line cast into the water. The `reaction` is the target's animation, `travel_effect` goes from one to the other, and `effect` plays at the target, or at the actor if there is none. Only `actor` has to be there |

All of them return whether it was done. See [who has just left](#who-has-just-left).

Whoever enters later sees the attributes and states that still hold. How much of it a client shows depends on the Origin Adapter, as [below](#what-an-origin-galaxy-does).

## Flight

`sg.shared.capability.flight.v1` is for scenes [that ships fly through](scenes.md#flight). It tells where each ship is, which way it points, and what is fired. It knows neither hits nor damage: a race, a convoy or a dogfight is what scripts make of it.

```lua
local flight = require("sg.shared.capability.flight.v1")

space.on("flight.fired", function(event)
    local pose = event.visitor:flight()
    local x, y, z = flight.turn(pose, 0, 0, 1)             -- where the nose points
    print(event.data.weapon, pose.speed, x, y, z)
end)
```

`visitor:flight()` is the ship of a visitor, or nil for one who does not fly: `x`, `y`, `z`, `yaw`, the rotation as a quaternion `qx`, `qy`, `qz`, `qw`, the velocity `vx`, `vy`, `vz` along the axes of the world, `speed`, `throttle`, and the `template`, `asset_pack` and `ship_name` of the ship. In a scene, x is east, y up and z north.

| `flight.` | |
| --- | --- |
| `place(visitor, pose)` | Puts a ship somewhere at once. `pose` has a place, a rotation as a quaternion or as `yaw`, `pitch` and `roll` in radians, and perhaps a velocity. The SWG game client stops a ship that is put somewhere, so its pilot starts from a standstill |
| `show_shot{ from, target, weapon, mount, x, y, z, dx, dy, dz, to }` | Lets something be seen to fire, such as a turret. It hits nobody |
| `turn(pose, x, y, z)` | Where a direction of a ship points in the scene |
| `look(x, y, z)` | The rotation that points the nose in a direction |

- **Every shot is heard of once**, from the galaxy of the pilot who fired it. Other galaxies show it, and report no hit. So a script that works out who is hit decides it for everyone, and a hit counts once.
- **`weapon`** is the name that the pilot's galaxy has for it. `sg.server.script.dogfight.v1` asks what it does with its question `weapon`, whose data has the `galaxy`, so a Space can translate the weapons of one into those of another.
- **`flight.fire`** decides whether a shot is one. If it is refused, nobody else sees it. The pilot's own client has shown it by then.
- **`visitor.fly`** can refuse or change a pose, as `visitor.move` does. It is asked up to ten times a second for each pilot, so do little there.
- **Attributes** named `hull`, `shield_front` and `shield_back`, or `shield` for both, are what clients have gauges for.

[`spaces/sector`](../spaces/sector) has a dogfight with hull, shields and a new start for the defeated, a race, and two scripts that change the dogfight without touching it:

```lua
-- One hit is enough.
space.decide("sg.server.script.dogfight.v1/hit", function()
    return { damage = 1000000, pierces = true }
end)
```

## Origin Runners

An Origin Runner runs the scripts and tables of a galaxy on shadows of the visitors that nobody saves ([ADR-0014](adr/0014-origin-runners-catalogs-and-transformers.md)). It proposes effects, and the Space decides what becomes of them. A host that embeds the script engine connects Runners through `Host`; the Shared Core's gateway connects none.

### Symbols

`catalog.origin("restoration")` has the `buffs`, `commands`, `skills`, `states`, `templates`, `strings` and `tables` of a galaxy, as its engine exported them. A package lists those that it uses under `[catalog]` in its `module.toml`. If one of them is not in the Catalog that the Space pins, or if a Runner has loaded another Catalog, the Space does not start, and the message names the symbol and the digest. The same list holds for what a script hands on: an effect or a call takes a symbol only if the package lists it, or if the script was given it in the same proposal or transform. A `buff` is one of the `buffs`, and a `command` one of the `commands`.

A symbol has `origin`, `kind`, `name`, `crc` and what the galaxy's tables say about it, such as `duration`, `icon` and `display_name` of a buff, with all other columns in `native`. `crc` is 0 for what has none, such as a skill. Something that the engine does not export, such as the duration of a Core3 buff, is nil. Any other name is an error.

### Running something

```lua
local resto = catalog.origin("restoration")

space.invoke("restoration", {
    actor = visitor, kind = "command",
    command = resto.commands.ember_ward, target = visitor,
}, function(fx, failed)
    if not fx then return end           -- `failed` says why
    for _, effect in fx.effects do
        if effect.kind == "buff_applied" then effect.seconds = 6 end
    end
    fx:commit()
end)
```

| `kind` of call | Fields |
| --- | --- |
| `command` | `command`, `target`, `args` |
| `menu_select` | `object`, `item` |
| `sui_reply` | `window`, `confirmed`, `row` (from 0), `text` |
| `timers` | |
| `custom` | `name`, `data` |

| `kind` of effect | Fields besides `target` |
| --- | --- |
| `buff_applied`, `buff_removed` | `buff`, and `seconds` for the first, where 0 is until it is removed |
| `attribute_changed` | `attribute`, `amount`, which is added to what the Space shows |
| `fly_text`, `message` | `text`, and `color` for the first |
| `effect_played` | `effect` |
| `window_opened`, `window_closed` | `window`, and for the first `style` (`message`, `list` or `input`), `title`, `prompt`, `items`, `max_length`, `ok`, `cancel` |
| `custom` | `name`, `data`. The Space shows nothing for it |

`fx:commit()` applies all of `fx.effects` or, with an error, none. Every Runner is told what really changed: healing by 30 at 95 of 100 comes to 5. It applies what the transforms were shown or nothing: if the Space has changed so that something would come out differently, it is an error. A proposal that arrives after its time is undone, and `failed` says so. `fx:cancel(reason)` has the Runner undo everything, as does returning without a commit. Both return false if the proposal is settled already. A Runner runs no timers by itself: `fx.next_timer` is in how many seconds it has some, and a call of the kind `timers` runs them.

The answer to a window that a Runner opened is the event `visitor.sui_reply`, with `origin`, `window`, `confirmed`, `row` and `text`.

`space.project(origin, effect)` puts an effect on the shadows of a Runner without running anything there. It returns false if the Runner has no counterpart of it, or if a transform drops it. An effect without a symbol counts as one of the Runner's own galaxy, unless `{ from = "<galaxy>" }` follows it.

A proposal, what a script makes of it, what clients see of it and what every Runner is told come to 2048 effects and 960 KiB at most, taken together, and to 256 effects in each of these for one Runner or in the proposal. Everything counts as it is read or made, and what a transform replaces or drops still counts. What goes beyond that fails before anything applies.

If a Runner misses something that has been applied, nothing runs there until its shadows are told anew. The next `space.invoke` or `space.project` tries that, and fails if it cannot be done. It waits for a proposal of the Runner that is still open, so that the shadows are told what the proposal came to. A shadow then begins with what the Space knows: the template, attributes, posture and equipment of the character, and the buffs that still last. Runners get postures by the names of the engines, `upright` and `lyingDown` for `standing` and `lying_down`. Afterwards comes the event `runner.reconciled` with the `origin`, for a package to repeat what it has put there with `space.project`. Whatever waits for the Runner runs only once all packages are through with that event, on shadows that have what they repeated. If one of them is cut off by its limits before that, nothing runs there yet: the shadows are told anew once more, with the event, after the next thing that happens in the Space.

### Transforms

`space.transform(direction, { from = ..., to = ... }, function(it, way) ... end)` changes what passes between galaxies. Without a `from` or `to` it is for any. It changes `it`, or returns something in its place, or `false` for nothing. It applies as well where both are the same galaxy. One of a module that only some visitors bring applies only to those: to the viewer for a presentation, and otherwise to whom the effect is for. If a transform makes an effect about somebody else, the modules of that visitor decide about the transforms after it.

| `direction` | What passes |
| --- | --- |
| `"input"` | `visitor.command`, `object.used` and `visitor.sui_reply` of the visitors of `from`, before scripts hear of them. A new `name` starts with the package's id, as in `arena/shield` |
| `"projection"` | An effect, for the Runner of `to` |
| `"effects"` | An effect that the Runner of `from` proposes for a visitor of `to`, before `fx` has it |
| `"presentation"` | A buff, played effect or fly text, for the clients of `to`. It can change how it looks, and not whom it is about or how long it lasts |

Those of modules come first and those of the Space's own scripts after them, so that a Space can change what a module makes of something. `false` leaves something out on purpose, and the rest goes ahead. An error is not that: if any transform of a commit fails, nothing applies, neither in the Space nor on a Runner.

Clients never get a buff, icon, effect, sound or template that they are not known to have, whatever scripts say. A buff without a counterpart is shown by its label only. What clients were not sent is logged, with the visits that missed it. What a client has is settled for each visitor: the Catalog of its galaxy, if the Space pins it, and what is registered of the asset packs that it was let in with, that it has installed or that it streams. A pack counts only in a version that somebody has checked ([What clients are known to have](mvp-runbook.md#what-clients-are-known-to-have)).

So two players of one galaxy can differ. In a presentation, `way.can_show` says whether the client of the viewer can show the effect as it is:

```lua
space.transform("presentation", { from = "restoration", to = "core3" }, function(effect, way)
    if effect.kind == "buff_applied" and not way.can_show then
        effect.buff = core3.buffs.MEDIC_STEADY_HAND
    end
end)
```

A client with `sg.client.capability.supplemental_buffs.v1` shows buffs that its game never had, from the definitions in an asset pack.

## Modules of a galaxy

A First-party Module can hold two kinds of things, together or apart:

- **Scripts, tables and other files that any Space can use.** They run on the Shared Core for visitors from every galaxy, and other packages import them like those of any module.
- **What ties it to the galaxy's live server.** With `origin_bound = true` in its `module.toml`, the module is a requirement that only the galaxy in its name can support. Its scripts run for that galaxy's visitors alone: they hear of no others, and their rules, calls and lookups reach no others.

```toml
id = "restoration.server.script.mechanics.v1"
origin_bound = true
```

Damage that comes from `hooks.table(visitor, "datatables/weapon/weapons.tab", "rifle_e11", ...)` changes along with the galaxy's own table, without a new version of the module.

Other packages build on a module without changing it. They hear its events, ask it questions, and decide its questions before it does. So a Community Module can translate between the mechanics of several galaxies once, for every Space, with each of them in `uses_optional`, and a Space can still have the last word:

```lua
-- In community.smith.server.script.bridge.v1, which has asked the attacker's module how hard the hit is:
local share = space.ask("community.smith.server.script.bridge.v1/hit", { by = by, who = who, share = hit })

-- In the Space's own script, which lists that question in `decides`:
space.decide("community.smith.server.script.bridge.v1/hit", function(question, next)
    return next() / 2
end)
```

The scripts of a Space are for everyone in it, so an `origin_bound` module cannot be one of its `scripts`. List it in `[[modules]]`, and in `uses` or `uses_optional`.

A package that imports the code of an `origin_bound` module with `require` makes it a requirement as well. List it in `uses_optional` if it is not meant to be one.

## Who can enter

```toml
[[spaces]]
uses = ["community.smith.server.script.bridge.v1"]
uses_optional = ["restoration.server.script.mechanics.v1"]
spectators = ["sg.shared.capability.gameplay_display.v1"]
```

- **Required:** what the scene and scripts use, and what is in `uses`. A visitor who lacks any of it cannot take part, and is told exactly what is missing. No galaxy counts as supporting the `origin_bound` module of another.
- **Optional:** a module in `uses_optional` is there for the visitors whose galaxy supports it and everything it uses. The others take part without it, under whatever rules the scripts have for them. Such a module, and whatever only optional ones bring along, hears of the visitors who have it and no others, decides only about them, and its rules, calls and visitor scripts are for them alone. What packages send and ask each other counts as well if its data has a `visitor`: the module hears and answers it only for one who has it, and `space.ask` returns the default if nobody else answers. That goes for modules that run on the node alone as well.
- **Spectators:** if the Space has `spectators`, whoever lacks something that is required still enters if they have what the scene uses and what this list names. `sg.shared.capability.flight.v1` is not needed to watch, unless the list names it. They see the game, and every command of theirs is blocked. Of what scripts show, they get what the scene uses and the list cover: without `sg.shared.capability.scene.v1` in either, that is no message of `scene.tell` and no object that a script puts there. Scripts tell them apart by `visitor.role`, and hear neither what they use in the scene nor what their galaxies pass on about them. A Script Module in the list stands for everything that it uses in turn, and is not loaded because of it.

The Platform's lists of Spaces show both ahead of a visit. On entry, the Origin Adapter is told the role, the optional modules that are active, and what a visitor lacks. A participant can lack asset packs that only objects of scripts need, and is told that it may not be shown everything. If the packs that a client gets on its way in turn out to lack something that the scene is made of, the visitor watches instead and is told so, or is refused in a Space without spectators. One who has already taken part has to leave.

### Names

Capabilities, Script Modules and asset packs are all named `<owner>.<where>.<kind>.<name>.v<N>`:

| Part | |
| --- | --- |
| `<owner>` | `sg` for the platform, `community.<author>`, `space` for what belongs to one Space, or the id of an Origin Galaxy such as `restoration` |
| `<where>` | Who has to have it, as below |
| `<kind>` | `capability`, `script` or `assets` |
| `<name>` | One or more parts of lowercase letters, digits and `_`, with a `.` between them |
| `v<N>` | The version, from 1 |

| `<where>` | A visitor needs it from | For example |
| --- | --- | --- |
| `server` | The galaxy alone. Nothing is asked of the client | `sg.server.capability.double_hooks.v1`, and every Script Module |
| `shared` | The galaxy and the client | `sg.shared.capability.scene.v1` |
| `client` | The galaxy, whose Origin Adapter passes it on, and the client | `sg.client.capability.assets_stream.v1` |

A client that can stream asset packs does not need to have them installed.

## Trying it out

```sh
shared-core config check shared-core.toml
shared-core space try shared-core.toml <space-id> --script try.txt
```

`config check` starts every Space without a network, says what each needs of its visitors, and names all problems at once. `space try` runs one Space with simulated visitors who do what `try.txt` says, one action in each line:

```text
enter ana
walk ana to notice_board
use ana notice_board
expect Welcome
pick ana 1
wait 60
```

What visitors would notice is printed, along with what scripts print and where they fail. `expect` fails unless its text was part of what the last action brought. Time passes only with `wait` and `walk`, and `--seed` decides on the random numbers, so a trial goes the same way each time. Without `--script`, the actions are read as they are typed. `shared-core space actions` lists all of them, also those that stand in for a galaxy's server. The [templates](../templates/README.md) have a `try.txt` each.

A trial has no ships, so a scene for [flight](#flight) needs a node.

## Limits

A script cannot reach files, the network, the environment, another Space, or another package's variables. An error ends the call that caused it, is logged with the file and line, and leaves other handlers alone.

| For each package | |
| --- | --- |
| Memory | 32 MiB |
| CPU time of one call | 50 ms |
| CPU time overall | 20% of a core, with a second to spare. A package that uses more is stopped |
| Things done to the Space | 100 a second, with 400 to spare |
| Windows open for one visitor | 3 |
| Rules | 256, and 16 KiB |
| Calls and lookups that one visitor's galaxy has yet to answer | 16, and 64 for all packages |
| Attributes, and states, of one visitor or object | 32 for all packages |
| Data of one command, call or answer | 16 KiB |
| Text of one window | 60 KiB with all its rows, and 64 KiB for any other data passed on |
| `.tab` files | 262,144 cells, with those of comments, and 32 MiB in all |

One thing that happens can lead to 4096 calls of handlers and deciders and starts of scripts, or half a second of CPU time, over all packages. What packages send and ask each other because of it counts too. The rest is dropped and logged, and `space.ask` fails if there is nothing left for an answer. What a script does when it starts is one such thing, with the events that it sends.

Timers have less, so that visitors do not wait for them. Those that are due together share 50 ms with everything that comes of them, and a call that is still running then is ended. No timer begins in the second half of that time, but waits for the next turn. `on_stop` handlers always have the full time of a call.

## What an Origin Galaxy does

- **Scenes and events:** an Edge adapter shows the scene by itself, and one with a world of its own needs [a list of client files](scenes.md#what-an-origin-galaxy-does-once). `EdgeAdapter::pass_on` passes on an event, and takes `sg.server.capability.events.v1` in the adapter's configuration.
- **Commands and displays** take `sg.server.capability.double_hooks.v1` and `sg.shared.capability.gameplay_display.v1`. An Edge adapter asks about the commands in `EdgeConfig::commands` and leaves it to its galaxy to run them (`EdgeEvent::CommandAllowed`) and to answer calls. It shows `health`, `action` and `mind` as bars, other attributes as system messages with their label, or else their name, and up to two decimals, text that floats up as speech, and an effect that travels as one at the actor.
- **Flight** takes `sg.shared.capability.flight.v1`, `sg.shared.capability.scene.v1` and `sg.shared.capability.world.v1`. An Edge adapter does all of it, for ships with a single seat. The character's ship is in `EntryAdmission::ship`, and `EdgeConfig::ship` stands in for it.
- **A galaxy that publishes an `origin_bound` module** lists its id among what it supports. The Shared Core refuses the connection of any other galaxy that does.

An event tells a Space what already happened at home. A rule that has to stop something at home must be known there beforehand.
