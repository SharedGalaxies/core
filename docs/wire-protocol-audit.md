# Wire protocol audit

What an Origin Adapter must reproduce for a game client to accept a Shared Space, verified for SWG Restoration `4.1.0.0` against its server and client sources, and how to repeat the check for any Origin Galaxy of the SWG Source lineage.

Paths in this document are relative to the `src` directory of the server repository (`swg-main`) or client repository (`client-tools`). [`tools/sg-profile`](../tools/sg-profile/sg_profile.py) reads both and writes a **Galaxy Profile**, the machine-readable form of the tables below. Where the two disagree, the profile is right for the revision it names.

## Session layer: SOE UDP v2

Login and connection servers speak `UdpLibrary` protocol version 2 (`external/3rd/library/udplibrary`). A control packet is a zero byte followed by its type, with multi-byte integers in big-endian order:

| Type | Packet | Type | Packet |
|---|---|---|---|
| `0x00` | ZeroEscape | `0x11`–`0x14` | Ack 1–4 |
| `0x01` | Connect | `0x15`–`0x18` | AckAll 1–4 |
| `0x02` | Confirm | `0x19` | Group |
| `0x03` | Multi | `0x1A`, `0x1B` | Ordered, Ordered2 |
| `0x04` | Big | `0x1C` | PortAlive |
| `0x05` | Terminate | `0x1D` | UnreachableConnection |
| `0x06` | KeepAlive | `0x1E` | RequestRemap |
| `0x07`, `0x08` | ClockSync, ClockReflect | | |
| `0x09`–`0x0C` | Reliable 1–4 | | |
| `0x0D`–`0x10` | Fragment 1–4 | | |

- **Connect** carries the protocol version, the connect code and the sender's maximum packet size. **Confirm** returns the connect code, the encrypt code, the number of CRC bytes, two encryption methods and the packet size.
- The packet size is the smaller of what the two sides offer. A client offers 1500 and a server 496 by default, so a session with default settings uses 496.
- With compression on, the first encryption pass is zlib (`1`, user-supplied) and the second is XOR (`4`).

Defaults compiled into `ConfigSharedNetwork.cpp`, with times in milliseconds:

| Setting | Server | Client |
|---|---|---|
| `crcBytes` | 2 | 2 |
| `maxRawPacketSize`, `fragmentSize` | 496 | 1500 |
| `noDataTimeout` | 46000 | 46000 |
| `keepAliveDelay` | 15000 | 15000 |
| `oldestUnacknowledgedTimeout` | 90000 | 0 (off) |
| `resendDelayAdjust` | 500 | 2500 |
| `resendDelayPercent` | 125 | 125 |
| `maxOutstandingPackets`, `maxInstandingPackets` | 400 | 16000 |
| `maxOutstandingBytes` | 200 KiB | 4 MiB |
| `reliableOverflowBytes` | 2 MiB | 32 MiB |
| `congestionWindowMinimum` | 0 | 50000 |

A packet is resent after the average ping times `resendDelayPercent`, plus `resendDelayAdjust`, up to a cap of 5 seconds. Deployments override these settings in the `[SharedNetwork]` section of their configuration. A profile records the compiled defaults only.

## Encoding

Everything inside the session layer is little-endian and written by the `Archive` library:

| C++ type | On the wire |
|---|---|
| `long`, `unsigned long` | 4 bytes on every platform |
| `NetworkId`, `CachedNetworkId` | 8 bytes |
| `std::string` | `u16` length, then bytes; length `0xFFFF` is followed by a `u32` length |
| `Unicode::String` | `u32` count of UTF-16 units, then the units |
| `AutoArray`, `std::vector`, `std::set` | `u32` count, then the items |
| `AutoDeltaVector`, `AutoDeltaSet` | `u32` count, **`u32` change counter**, then the items |
| Change of one item of an `AutoDeltaVector` | `u32` number of commands, `u32` change counter, then `u8` 2 (set), `u16` index and the item. Not yet checked against a real client |
| `AutoDeltaMap` | `u32` count, `u32` change counter, then a command byte (0), key and value per entry |

A game message is a `u16` operand count, the CRC of its name, then its members. The operand count includes the CRC. `AutoByteStream::unpack` reads the count and does not compare it with the number of members.

The two list encodings differ by four bytes that no error message points to. `SuiEventNotification.m_subscribedProperties` is the message field where this matters: it is an `AutoDeltaVector<Unicode::String>`, unlike the `AutoArray` members of the login messages. A codec that treats it as a plain list takes the change counter for the length of the first string.

## From login to a playable scene

1. The client sends `LoginClientId` to the login server. The answer is `LoginClientToken`, `LoginEnumCluster` and `LoginClusterStatus`, followed by `EnumerateCharacterId` once the character list is read.
2. The client connects to the connection server and sends `ClientIdMsg` with the token and its `NetworkVersionId`. The answer is `ClientPermissionsMessage`.
3. The client sends `SelectCharacter`. `CmdStartScene` starts the loading screen and names the scene, the player's object and its template.
4. The server creates objects: `SceneCreateObjectByCrc`, `BaselinesMessage` for each package, `UpdateContainmentMessage`, and `SceneEndBaselines` for each object.
5. The client sends `CmdSceneReady` when loading is complete. `SwgGameServer` answers with a `CmdSceneReady` of its own.

Step 5 depends on `GroundScene::isFinishedLoading()` (`engine/client/library/clientGame/src/shared/scene/GroundScene.cpp`), which requires all of these:

- `CachedFileManager`, `SpacePreloadedAssetManager` and `WorldSnapshot` have finished preloading.
- `AsynchronousLoader` is idle.
- Terrain generation has stabilized.
- `Game::getPlayerObject()` is not null.

The adapter controls the last one. It finds the `PLAY` object in the creature's `ghost` slot, so a player object with the wrong slot arrangement leaves the client on its loading screen without an error.

## Slot arrangements

The arrangement number in `UpdateContainmentMessage` and `WearableEntry` is not the index within the object's template:

```text
wire arrangement = anything_slot_count + index in the template's arrangement file
```

`SlottedContainmentProperty` first adds one arrangement for every slot declared with `DEFINE_ANYTHING_SLOT`. Server and client then append those of the template. `slot_definitions.mif` declares four such slots: `anythingNoMod1`, `anythingNoMod2`, `anythingCanMod1` and `anythingCanMod2`.

| Object | Arrangement file | Wire arrangement |
|---|---|---|
| Player object | `arrangement_player_object` (`ghost`) | 4 |
| Shirt | `wearables/shirt` (`chest1`) | 4 |
| Trousers | `wearables/pants` (`pants1`) | 4 |
| Boots | `wearables/shoe` (`shoes`) | 4 |
| Jacket | `wearables/jacket_longsleeve` (`chest2`, `bicep_*`, `bracer_*`) | 4 |
| Ring, bracelet, earring for either side | `wearables/ring_either`, `wrist_either`, `ear_either` | 4 or 5 |

An object in a container without slots, such as a cell, has arrangement -1.

The adapters send the same number for the player object and every wearable. `check-rust` compares it with the number of `anything` slots, and with the place of the `ghost` slot and of the main slot of the shirt, trousers, boots, jacket and robe in their arrangement files.

## Baseline packages

A client reads the fields of a package by position. A field's place is the sum of three sources, in this order along the class hierarchy:

1. `engine/server/library/codegen/package_data.txt`, from which the build generates `Packager.cpp`.
2. Calls such as `addSharedVariable_np` that a class makes itself, after its generated ones.
3. The same calls in the game layer (`game/server/application/SwgGameServer`), such as `m_jediState` in `SwgPlayerObject`.

These 14 packages matter to a Shared Space. In all of them, the Restoration server and client agree on the number, order and width of the fields.

| Package | Fields | Audience | Notable fields |
|---|---|---|---|
| `TANO` 3, 6 | 13, 8 | everyone | `m_condition` is `int64` |
| `CREO` 1 | 3 | owner | bank, cash, skills |
| `CREO` 3 | 19 | everyone | `TANO` 3, then posture, rank, master, scale, shock wounds, states |
| `CREO` 4 | 16 | owner | movement parameters; `m_attribWounds` is a Restoration addition |
| `CREO` 6 | 40 | everyone | `TANO` 6, then `m_movementPercent` first; `m_wearableData`; ends with `m_defenderDefenseMods`, `m_defenderDefenseBonusPenaltyMods`, `m_pt_team` |
| `PLAY` 3, 6 | 20, 17 | everyone | profile and title; faction rank and citizenship |
| `PLAY` 8, 9 | 9, 30 | owner | quests and waypoints; crafting, friends, `m_jediState` last |
| `BUIO` 3, 6 | 13, 8 | everyone | same as `TANO` |
| `SCLT` 3, 6 | 6, 4 | everyone | public flag, cell number; label |

Restoration has 13 attributes, so its attribute lists have 13 entries.

### Where lineages differ

| | Restoration `4.1.0.0` | SWG Source `20100225-17:43` |
|---|---|---|
| Attributes | 13 | 6 |
| `m_condition` (`TANO`, `CREO` and `BUIO` 3) | `int64`, 8 bytes | `int`, 4 bytes |
| `m_movementPercent` | `CREO` 6 | `CREO` 4 |
| `m_maxAttributes` | `CREO` 6 | `CREO` 1 |
| `m_attribWounds` | `CREO` 4 | absent |
| `ClientPermissionsMessage` | 4 flags | 5 flags, ending with `isAdmin` |
| Transform messages | `float` | fixed-point `i16` and `i8` |

The version string alone does not identify a layout. An older server tree with version `4.1.0.0` still has the 4-byte `m_condition` and `m_movementPercent` in `CREO` 4. The SWG Source column describes the public lineage and the [dialect](../crates/sg-adapter-swg-source/src/dialect.rs) written for it; extract a profile from the galaxy's own checkout before relying on it.

### `CREO` 4 movement constants

The client predicts its own movement from this package. `CreatureObject`'s constructor sets the scale and percentage fields to 1.0 and takes the rest from the shared template, for players `object/creature/player/base/shared_base_player.tpf`:

| Field | Template | Wire value |
|---|---|---|
| `m_runSpeed` | 5.876 | 5.876 m/s |
| `m_walkSpeed` | 1.549 | 1.549 m/s |
| `m_slopeModAngle` | 26 degrees | 0.4538 radians |
| `m_slopeModPercent` | 0.0125 | 1.0 from the constructor, then the template's value raised by slope skills whenever it is recomputed |
| `m_waterModPercent` | 0.75 | 0.75 |

`PlayerCreatureController` uses the water and slope values to slow the player down. Different values do not break the client, but its idea of where the player is drifts from the server's.

## Ships

Flight has messages of its own, besides `ObjControllerMessage`. They were read in the server and client sources of Restoration and are written by [`wire/ship.rs`](../crates/sg-adapter-restoration/src/wire/ship.rs). A real client has yet to fly with them.

| Message | Direction | Members |
|---|---|---|
| `ShipUpdateTransformMessage` | both | `u16` ship id, packed transform (`i8` w, x, y, z of the rotation, then `i16` x, y, z), packed velocity (`i16` speed, `u16` direction), `i8` yaw, pitch and roll rate, `u32` sync stamp |
| `CreateProjectileMessage` | both | `u16` ship id, `i8` weapon, `i8` projectile, `i8` targeted component, packed position of the start, the direction packed like a position 7,800 m away, `u32` sync stamp |

- **Ranges.** A packed position reaches 8,000 m on each axis in steps of 0.24 m, a packed speed 512 m/s, and a packed rate a quarter turn a second. The direction of a velocity has 6 bits for each of x and y, so it can be off by a few degrees. A quaternion in 8-bit parts is off by about a degree.
- **Ship ids.** The client sends 0 for its own ship. Others are named by the `u16` in `SHIP` 6.
- **Its own ship** is moved by the client alone. It ignores a `ShipUpdateTransformMessage` about it unless it is docking, and follows a `ShipUpdateTransformCollisionMessage` only to a place that is farther away than the ship is large. A `CM_netUpdateTransform` for the ship in an `ObjControllerMessage` always moves it there, stops it, and is answered with a `CM_teleportAck` for the ship. The Edge adapter uses that one alone, and ignores what the client says of its flight until the answer.
- **Pilots** are contained by the ship in the slot `ship_pilot`, arrangement 16 on the wire. In ships that one can walk through, the pilot sits in an object inside, which the Edge adapter does not support.
- **`SHIP` baselines** have 41, 24, 6 and 29 fields in packages 1, 3, 4 and 6. Package 3 continues `TANO` 3, so it has the 4-byte `m_condition` on SWG Source.
- **The sync stamp** is the time of the client. A client draws other ships ahead of what it was told by their velocity and rates since then.

## Adapter Factory

Four stages prove an adapter for a galaxy. Each one catches what the previous cannot see.

1. **Extract.** `sg_profile.py extract` turns the galaxy's sources into a Galaxy Profile and compares server and client. It fails if it cannot resolve a field, so a profile without unresolved entries is complete.
2. **Check drift.** `sg_profile.py diff` compares the profile with the last one that was proven, and `check-rust` compares it with the Edge codecs. This is the `sg-diff` step.
3. **Compare bytes.** Encode the same values with the galaxy's own C++ `Archive` code to get golden fixtures, or record a real session with a passive UDP tap, and compare them with the adapter's output. This covers what a layout does not say, such as values, message order and conditional parts.
4. **Conform.** Run the scripted scenario (`sg-conform`) against the adapter: entry, outfits, movement, chat, SUI and return. Then repeat it by hand with the galaxy's real client. Only this stage shows that the client leaves its loading screen and draws the outfit.

`tools/sg-profile` implements stages 1 and 2. Stages 3 and 4 are procedures without a tool in this repository so far.

A profile covers the layout of baselines and messages. The payloads of `ObjControllerMessage` and the emote table are outside it.

### Running the tool

It needs Python 3.9 or later and nothing else.

```sh
python3 tools/sg-profile/sg_profile.py extract \
  --server ../swg-main --client ../client-tools --out profile.json
python3 tools/sg-profile/sg_profile.py diff proven.json profile.json --fail-on-drift
python3 tools/sg-profile/sg_profile.py check-rust profile.json --core . --fail-on-mismatch
python3 tools/sg-profile/sg_profile.py needs profile.json --galaxy yourgalaxy --client-files client-files.json
python3 -m unittest discover -s tools/sg-profile -v
```

`--client` adds the parity check, and lets `diff` and `check-rust` compare the client's layouts as well as the server's. `--dsrc` names the shared game data directory if it is not in the server repository at `dsrc/sku.0/sys.shared/compiled/game`. Without game data, slots and movement constants are left out of the profile.

`extract` exits with 2 if anything is unresolved, such as a network version behind an unknown `#if`, and still writes the profile so that the entries can be inspected. `diff` and `check-rust` refuse such a profile. They exit with 1 only with `--fail-on-drift` or `--fail-on-mismatch`. Both print JSON with `--json`.

`needs` puts what a galaxy still lacks in order: blockers, gaps, things to check by hand, and the next steps. It reads the profile, a list from `shared-core scene client-files`, and the template tables of client and server (`--client-table`, `--server-table`). Each of them is optional, and `--supports` names a capability that works already. With `--engine core3` it does without a profile. [Joining as a galaxy](joining-as-a-galaxy.md#2-see-what-your-server-needs) explains the report.

### Reading a diff

| Class | Meaning | Examples |
|---|---|---|
| `NO_IMPACT` | nothing to do | field or struct member renamed in place, another C++ type with the same layout, added slot |
| `RECOMPILE` | code that is built with the server only needs a rebuild; Edge codecs need an edit | baseline field added, moved, reordered or retyped, on the server or only on the client; members of its struct reordered; server and client disagree; attribute count |
| `SHIM_CHANGE` | adapter code must change, native or not | network version, message layout, what a sending constructor of a message registers, controller message number, slot arrangement |
| `CONTENT_GAP` | game data that a visitor needs is missing | slot, arrangement or player template removed |

A difference that only the client has starts with `client`. `client_parity` entries say where server and client of one of the two profiles disagree, even if both profiles have the same disagreement.

Members that trade places are drift even if they have the same width, such as `x` and `y` of a `Vector`. A name counts as renamed only if neither the old nor the new name has another place in the same struct.

### Sending and receiving constructors

A message class registers its members in every constructor, so the one that sends a message can disagree with the one that receives it, even within one codebase. The profile takes the layout of a message from the receiving constructor and lists every other constructor that differs from it, in members or order, under `constructor_variants`. Such a difference on either side is a parity mismatch: `diff` reports it as `SHIM_CHANGE` and `check-rust` as `MISMATCH`.

The one exception is `LoginClientId`. A client without a GUID sends it without the last member, `guid`. `SHORT_FORMS` in [`parity.py`](../tools/sg-profile/sgprofile/parity.py) lists this form, and the parity notes of a profile mention it.

### Reading a codec check

The names of the Rust fields must match the C++ members in order, because two values of the same width can trade places without a trace in their types. Case, underscores and a `m_` or `get` prefix do not matter. `RUST_NAMES` in [`rustcheck.py`](../tools/sg-profile/sgprofile/rustcheck.py) lists the members that a codec renames on purpose; a new one needs an entry there.

- `MISMATCH`: the client would misread or reject what the adapter sends, a name is not accounted for, or server and client disagree with each other or with themselves.
- `WARNING`: the client accepts it, but the galaxy's own server sends something else.
- `INFO`: not checked, or not implemented by the adapter.
