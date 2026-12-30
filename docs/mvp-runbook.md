# Shared Galaxies MVP Operator Runbook

This runbook covers building the workspace, compiling interior `.sgcol` collision artifacts, minting the Ed25519 tokens that Origin Adapters and visitors present, running the standalone `shared-core` server, and running the verification suite and the demo network.

## Prerequisites

- Rust toolchain (Edition 2021)
- Workspace dependencies cached locally (all commands below work offline with `--offline`)

## 1. Build Binaries

Build all workspace crates and operator binaries (`shared-core`, `sg-collision-compile`, `sg-platform` and `platform-demo`):

```sh
cargo build --workspace --offline
```

## 2. Compile a `.sgcol` Collision Artifact

`sg-collision-compile` turns SWG `.pob`/`.flr` interior geometry (or the built-in classic Tatooine cantina fixture) into a deterministic `.sgcol` collision mesh for `Shared Core`.

From the built-in classic cantina fixture:

```sh
cargo run --bin sg-collision-compile --offline -- \
  --fixture classic-cantina \
  --out ./classic-cantina.sgcol \
  --dump-json ./classic-cantina.sgcol.json
```

From extracted SWG `.pob` and `.flr` files:

```sh
cargo run --bin sg-collision-compile --offline -- \
  --pob /path/to/ply_tato_cantina_s01.pob \
  --flr /path/to/flr-dir \
  --scene-id classic/tatooine_cantina_s01 \
  --out ./cantina.sgcol
```

`ply_tato_cantina_s01.pob` is the interior of the player-city cantina, `object/building/player/city/shared_cantina_tatooine.iff`. The Origin Adapters show clients that building, so the collision artifact must come from the same interior.

An artifact carries the movement limits that it was compiled with. The step height is 1 metre, which the 0.77 m stairs between the pit and the stage of this cantina need, so an artifact that holds a lower one stops visitors on them and has to be compiled again.

The built-in `classic-cantina` stands in for the building where no client is involved. Its cells and doors have the same numbers, but its walls and floor heights are its own: the hall is level at y 0, whereas in the real one the gallery is at 0.75, the pit at -0.25 and the stage at 0.52. A Shared Space that real clients visit needs the compiled interior as its `collision_path`, and `scene.asset_packs = ["sg.shared.assets.classic_base.v1"]`, which the built-in one brings by itself.

Visitors arrive on the first floor triangle inside the building whose middle they can walk away from. `--spawn CELL,X,Y,Z,YAW` puts them somewhere else, in the cell's coordinates and radians. The place must be on the floor of that cell, to within 0.1 m, and somewhere a visitor can step away from, so not on an edge inside the floor that blocks movement, such as a railing. The cell is never 0, the ground around the building. Otherwise, or if nothing inside the building has a floor, the compiler fails and writes no artifact.

## 3. Generate Issuer Keys and Mint Tokens

`Shared Core` trusts two kinds of Ed25519-signed token, both checked against `issuer_public_keys`:

| Token | Command | Presented | Says |
| --- | --- | --- | --- |
| Adapter token (`sg-adapter-v1:<claims>.<sig>`, or `sg-adapter-v2:<claims>.<sig>` with `--audience`) | `mint-adapter-token` | In `AdapterHello`, on every connect and reconnect | The holder may connect as this Origin Galaxy |
| Visit token (`sgvt2.<claims>.<sig>`, single-use) | `mint-token` | In every `EnterSpaceRequest` | This character of this Origin Galaxy may enter this Shared Space once |

A token that is single-use or bound to an audience has a `v2` prefix, so that a verifier that does not know these claims rejects it. `mint-token` prints the older `sgvt1.<claims>.<sig>` form only with `--reusable` and without `--audience`.

Generate a base64 Ed25519 issuer keypair:

```sh
cargo run --bin shared-core --offline -- keygen
```

Output:

```text
public_key=<BASE64_PUBLIC_KEY>
private_key=<BASE64_PRIVATE_KEY>
```

### Adapter token

Mint one for each Origin Galaxy:

```sh
cargo run --bin shared-core --offline -- mint-adapter-token \
  --private-key "<BASE64_PRIVATE_KEY>" \
  --origin restoration \
  --ttl-secs 86400
```

Pass the output to the adapter as the last argument of `AdapterClientConfig::new(url, origin_galaxy_id, adapter_name, auth_token)`. `Shared Core` closes the handshake with `ERROR_CODE_INVALID_ADAPTER_TOKEN` if the token is missing, expired, signed by an untrusted key, or minted for another Origin Galaxy.

An expired token does not end a running connection, but the adapter can no longer reconnect with it. Restart the adapter with a fresh token before `--ttl-secs` (default one day) runs out. The token is a credential: keep it out of logs and version control.

### Visit token

Mint a visit token bound to one Origin Galaxy, character, and Shared Space:

```sh
cargo run --bin shared-core --offline -- mint-token \
  --private-key "<BASE64_PRIVATE_KEY>" \
  --origin restoration \
  --character han \
  --space classic-cantina \
  --ttl-secs 300
```

The token is single-use by default: `mint-token` puts a random `admission_id` into it, and `Shared Core` refuses a second entry with the same one. Accepting the token uses it up even if the entry then fails, for example because the space is full, so mint a new one for every attempt. Two options change this:

- `--admission-id <ID>` sets the identifier instead of a random one. It must be unique for each entry from an Origin Galaxy and at most 128 bytes long.
- `--reusable` leaves it out. The token then admits the character any number of times until it expires, so use it only for local tests.

`Shared Core` refuses a single-use token that is valid for more than a day, so keep `--ttl-secs` (default 300) at or below 86400. It remembers used identifiers in memory only: after a restart, a used token works again until it expires.

`--character` and `--origin` must match the Character Shell the adapter sends. The adapter refuses an admission whose shell belongs to another character before it parks anyone. It passes the token on unread: `Shared Core` checks it against the shell and the space, and the character returns home if it is refused.

### Audience binding

`--audience <NODE_AUDIENCE>` binds a token of either kind to one `Shared Core` node, so that another node with the same issuer key does not accept it:

```sh
cargo run --bin shared-core --offline -- mint-token \
  --private-key "<BASE64_PRIVATE_KEY>" \
  --origin restoration \
  --character han \
  --space classic-cantina \
  --audience cantina-node-1
```

The value must equal `node_audience` in the node's `shared-core.toml`. A node with `node_audience` accepts only adapter and visit tokens with that audience, and a node without it, such as one in `--dev-demo` mode, accepts only tokens without an audience. Set the option on both commands or on neither.

### Signing key

Both commands also read the key from `SG_PRIVATE_KEY` in the environment or from `--private-key-file <PATH>`, which keeps it out of the shell history.

## 4. Run `shared-core`

### Quick local `--dev-demo` mode

Boots `classic-cantina` on `127.0.0.1:7700` with an ephemeral Ed25519 issuer keypair (or pass `--dev-public-key` / `--dev-private-key`). It prints the generated keypair, to mint both kinds of token with:

```sh
cargo run --bin shared-core --offline -- serve --dev-demo --bind 127.0.0.1:7700
```

### Configured mode (`--config`)

Create a `shared-core.toml` referencing the compiled `.sgcol` artifact and trusted issuer public keys:

```toml
bind = "127.0.0.1:7700"
issuer_public_keys = ["<BASE64_PUBLIC_KEY>"]
# Optional. Requires tokens minted with the same `--audience`.
# node_audience = "cantina-node-1"

[[spaces]]
space_id = "classic-cantina"
scene_id = "classic/tatooine_cantina_s01"
collision_path = "classic-cantina.sgcol"
max_visitors = 64
spatial_chat_range = 32.0
scene = { asset_packs = ["sg.shared.assets.classic_base.v1"] }

[[spaces.moderators]]
origin_galaxy_id = "restoration"
canonical_character_id = "han"
```

Start the server:

```sh
cargo run --bin shared-core --offline -- serve --config ./shared-core.toml
```

`shared-core config check ./shared-core.toml` finds what is wrong with a configuration without starting a node, and `shared-core space try` plays a Space with simulated visitors. [Self-hosting](self-hosting.md) goes through both.

#### What a Shared Space requires

Nobody lists requirements. The configuration says what a Shared Space is made of, and `shared-core` works out from that what visitors need, through every module that another one uses:

```toml
[[asset_packs]]
id = "sg.shared.assets.stage.v1"

[[modules]]
id = "sg.server.script.revue.v1"
requires = ["sg.server.script.dance.v1"]

[[modules]]
id = "sg.server.script.dance.v1"
requires = ["sg.shared.capability.entertain.v1"]

[[spaces]]
space_id = "revue"
builtin_fixture = "classic-cantina"
uses = ["sg.server.script.revue.v1"]
scene = { asset_packs = ["sg.shared.assets.stage.v1"] }

[[spaces.scripts]]
name = "opening_night"
requires = ["sg.shared.capability.entertain.v1"]
```

- `uses` holds the Script Modules (`<owner>.server.script.*`) that the space loads and the capabilities (`sg.*.capability.*`) that it turns on. Every space has `sg.shared.capability.spatial.v1`.
- `scene` holds what the scene uses. The `classic-cantina` fixture adds `sg.shared.assets.classic_base.v1` itself. A scene from `collision_path` has to name its packs.
- `[[spaces.scripts]]` are the space's own scripts. What they use is required, and the scripts themselves are not.
- `path` on a module or script is the directory with its files. What these import is required as well, without being listed. [Scripting a Shared Space](scripting.md) describes them, and `decisions`.
- `[[modules]]` and `[[asset_packs]]` define what can be used. The node refuses to start if something is used that has no entry. Only `sg.shared.assets.classic_base.v1` needs none, other than to add to what [clients are known to have](#what-clients-are-known-to-have).

The node logs each space's requirements at startup, with what needs them. They stay the same until it is started again, whatever happens to a module in the meantime.

#### Listening beyond loopback

The gateway speaks plaintext WebSocket, so it refuses to start on a `bind` address outside loopback. For Origin Adapters on other hosts, terminate TLS in front of it and leave `bind` on loopback. If the TLS terminator runs on another host or in another container, set:

```toml
bind = "10.0.0.5:7700"
allow_non_loopback_plaintext = true
```

Set this only when the TLS terminator is the one thing that can reach the address. Anyone who can read the traffic can take adapter and visit tokens from it.

#### Streamable asset packs

An asset pack with nothing but an `id` must be installed on every visitor's client. To let clients that can stream fetch it instead, pin the signer's Ed25519 public key in `[manifest_signing_keys]` and give the pack its signed manifest:

```toml
[manifest_signing_keys]
festival = ["<BASE64_ED25519_PUBLIC_KEY>"]

[[asset_packs]]
id = "sg.shared.assets.festival.v1"
stream_manifest_url = "https://cdn.example.org/festival/manifest.json"
stream_manifest_signature = "ed25519:<SIGNATURE>"
stream_manifest_origin = "festival"

[[spaces]]
# ...
scene = { asset_packs = ["sg.shared.assets.classic_base.v1", "sg.shared.assets.festival.v1"] }
```

`stream_manifest_url` must be an `https://` URL (or loopback `http://` when explicitly running in local dev mode). `stream_manifest_signature` is required with it, and the publisher that signs it, an Origin Galaxy or a creator, must have at least one pinned key array in `[manifest_signing_keys]`. The expected signer is resolved in order: (1) explicit `stream_manifest_origin` (or `stream_manifest_publisher`), (2) the `<origin>` segment inferred from a pack id of four or more dot-separated segments (`assets.<origin>.<name>[...].v<N>`), or (3) when neither is present, the verified signer inside `stream_manifest_path`. `shared-core` binds that expected signer origin onto the pack's manifest descriptor and refuses to start if no key is pinned for it or if a local `stream_manifest_path` disagrees with it. If `stream_manifest_path` points to a local copy of `manifest.json`, `shared-core` also verifies the manifest signature, expiry, pack id, signer origin, and catalog hash at startup before serving.

`Shared Core` admits a visitor that lacks the pack when the pack has a stream manifest and both the galaxy and the visitor's client support `sg.client.capability.assets_stream.v1`, delivering the manifest descriptor in `EnterSpaceResponse.scene_descriptor.stream_manifests`. Origin Adapters with `sg.client.capability.assets_stream.v1` enabled verify the manifest against their pinned trust store and instruct the client to settle and mount the `.tre` v5 chunks during the `defer_ready` loading window before entering the space.

A visitor whose client has the pack installed as a mod is admitted too, if the space pins its `catalog_hash` and the adapter claims that hash and the `files_hash` for the client. [Asset packs](asset-packs.md) explains how to build packs and mods.

#### What clients are known to have

The Shared Core shows a client only the effects, sounds, templates and buffs that it is known to have, and logs what it withholds. For `sg.shared.assets.classic_base.v1` it knows a [starter list](scenes.md). For a pack with a `stream_manifest_path` it knows the files of the manifest, in exactly that version. Everything else is for you to vouch for:

```toml
[[asset_packs]]
id = "sg.shared.assets.classic_base.v1"
files = ["clienteffect/fishing_splash.cef", "sound/item_bell_ring.snd"]

[[asset_packs]]
id = "sg.shared.assets.festival.v1"
files_hash = "sha256:<HASH>"
buffs = [{ name = "lantern_glow", crc = 1724399863, icon = "buffs.lantern_glow" }]
```

- `files` are paths that you have checked to be in the pack, object templates among them. An object whose template no list has is not shown, even to clients that have its pack. If the scene itself has such an object, it is a requirement that nobody meets: players are let in only as spectators, or are refused in a Space without these, and hear which pack they lack.
- `buffs` are what the pack adds for clients with `sg.client.capability.supplemental_buffs.v1`. The `crc` is the one that these clients look the buff up by.
- `files_hash` is the version of the pack that you have checked. It changes with every file, while a `catalog_hash` changes only with the list of templates and so says nothing about other files or buffs. Both `files` and `buffs` need a `files_hash` or a manifest, except for `sg.shared.assets.classic_base.v1` as long as no Space pins or streams it, and hold only for clients that have that version.
- A pack that is streamed counts for a visitor who gets in only with it, as entering takes mounting it. One that the Space merely offers counts from when the adapter names it, with its `files_hash`, in `VisitReady.acquired_packs`. Until then the visitor sees the Space without it. A pack that is named there takes the place of the version that the client had.
- An object counts as shown only if its template is known to be in the pack that the object names. Another pack with the same path does not do. What a client is not shown on entry is in `missing_from_client` of the answer.
- A galaxy whose adapter does not list a capability keeps its clients from it, whatever they say they support.

`shared-core config check` lists the client files in scripts, and the templates of objects in scenes, that no list has.

### Connect Origin Adapters

Origin Adapters connect to `ws://<bind>` (Protobuf binary frames by default, or `ws://<bind>?format=json` for JSON debug inspection).

Adapters use plaintext `ws://` only for `localhost` and loopback addresses. For a `Shared Core` on another host, use the `wss://` URL of its TLS terminator, whose certificate must chain to a public (Mozilla) root. `AdapterClientConfig::allow_non_loopback_plaintext` lifts the restriction for a network that is protected in another way, such as a VPN.

What an adapter says it supports must match what it does:

- **Capabilities:** every adapter translates `sg.shared.capability.spatial.v1`. `sg.shared.capability.scene.v1`, `sg.server.capability.events.v1`, `sg.server.capability.double_hooks.v1`, `sg.shared.capability.gameplay_display.v1`, [`sg.shared.capability.flight.v1`](scenes.md#flight) and [`sg.shared.capability.world.v1`](scenes.md#what-an-origin-galaxy-does-once) are added in its configuration. An adapter that has clients mount packs, as [`streaming`](../crates/sg-adapter-restoration/src/streaming/mod.rs) helps with, also supports `sg.client.capability.assets_stream.v1`. The Edge adapter does not. Adapters refuse to start if their configuration names a capability that they do not support.
- **Script Modules:** a galaxy that runs one adds its id to what its adapter supports. A player's client has no part in that.
- **Asset packs:** `Shared Core` sends the packs that a space uses with every entry, and adapters hide wearables from any other pack, even installed ones, except those that Origin Galaxies publish for everyone. A space must use the pack of the adapter's fallback species, normally `sg.shared.assets.classic_base.v1`, or its visitors are sent home.
- **Shared Spaces:** `EdgeConfig.spaces` lists the spaces characters may enter. An entry to any other space is refused.
- **Galaxy badges:** the object name of a visitor from another galaxy has a second line with a colored badge, such as `[SWG Source]`. Its label comes from the galaxy's id. `Presenter::with_badges` in the adapter's configuration chooses other labels and colors. Adapters send the name alone in chat messages, windows and moderation. The game client still writes the object name, badge included, before speech and emotes in its chat window.

## 5. Run the Demo Network

```sh
cargo run -p sg-platform-demo --offline
```

It starts four mock Origin Galaxies, a Platform and a Shared Core with the classic cantina on this machine, where visitors come and go. The [Platform runbook](platform-runbook.md#1-try-it-the-demo) has a tour.

## 6. Run the Full Workspace Verification Suite

```sh
RUSTFLAGS="-D warnings" cargo test --workspace --offline
```

To run only the SWG Source wire tests and cross-codebase MVP integration suite:

```sh
RUSTFLAGS="-D warnings" cargo test -p sg-adapter-swg-source --offline
```

They bring simulated clients of both forks into one cantina, and check appearance without stripped outfits, movement and walls, chat, emotes, postures, windows, moderation, and the way home after a kick or a crash.

To print the scorecard of the Edge adapter, with its latencies:

```sh
cargo test -p sg-adapter-restoration --test scorecard --offline -- --nocapture
```
