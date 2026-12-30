# Shared Galaxies Architecture

**Shared Galaxies** is a federated platform and live-space runtime connecting independent Star Wars Galaxies servers (**Origin Galaxies**) around communities, portable identity, and shared live spaces — without merging worlds, economies, or game logins.

Canonical terms are defined in [GLOSSARY.md](../GLOSSARY.md). Major architectural trade-offs live in [docs/adr/](adr/).

---

## Two-Layer System Model

```mermaid
flowchart TB
  subgraph LayerA["Layer A: Social & Federation Platform (sg-platform)"]
    PA["Platform Accounts & Passports<br/>(sign-in methods, character linking, signed history)"]
    DIR["Communities & Holonet<br/>Guilds · Discords · Playgroups · News · Interests"]
    SDIR["Shared Space Registry<br/>(dates, compatibility, visit tokens)"]
  end

  subgraph LayerB["Layer B: Live Shared Spaces"]
    SC["Shared Core (Rust)<br/>Authoritative Mesh Collision · Spatial Fan-Out<br/>Scenes · Scripts · Requirements · Moderation"]
  end

  subgraph Resto["Origin Galaxy: SWG Restoration"]
    RC["Restoration Client"]
    RA["Restoration Origin Adapter<br/>(Hosted on Restoration)"]
    RS["Restoration Servers & DB"]
    RC <--> RA
    RA <--> RS
  end

  subgraph Source["Origin Galaxy: SWG Source Server"]
    SRC["SWG Source Client"]
    SA["SWG Source Origin Adapter<br/>(Hosted on Source)"]
    SS["SWG Source Servers & DB"]
    SRC <--> SA
    SA <--> SS
  end

  subgraph Future["Future Peers (SWGEmu / Web Client)"]
    FC["Other Clients / Browser"]
    FA["Origin Adapter or Web Codec"]
    FC <--> FA
  end

  RA <== "Canonical Protocol (sg-proto v1)" ==> SC
  SA <== "Canonical Protocol (sg-proto v1)" ==> SC
  FA <== "Canonical Protocol (sg-proto v1)" ==> SC

  RS -. "Consent, Character Shells, History Attestations" .-> PA
  SS -. "Consent, Character Shells, History Attestations" .-> PA
  RA -. "Visit tokens, in-game terminals" .-> SDIR
  SA -. "Visit tokens, in-game terminals" .-> SDIR
  SC -. "Signed heartbeats" .-> SDIR
  PA --- DIR
  DIR --- SDIR
```

### Core Boundaries

1. **Origin Galaxies own their worlds and clients.** Every Origin Galaxy keeps its own accounts, logins, rules, economy, database, and client IP. Clients never leave their Origin Galaxy's IP to join a Shared Space ([ADR-0001](adr/0001-origin-hosted-adapters.md)).
2. **Origin Galaxies host their own Origin Adapter.** Only the Origin Galaxy knows how to encode wire packets for its evolving client builds. The Shared Core speaks a single versioned, engine-neutral canonical protocol (`sg-proto`).
3. **Shared Core is stateless with respect to Origin databases.** A Shared Space holds live visit state and lightweight space configuration only. Nothing that happens inside a Shared Space changes a character or its items at home, and items and credits never cross ([ADR-0009](adr/0009-visits-change-nothing-at-home.md)).
4. **No top-level mega-community.** Layer A provides connective tissue — Platform Accounts, Character Shells, federated interest tags, and directories of guilds, community-added Discord servers, galaxies, and news — with no top-level Platform forum, Platform Discord, or central game server.

---

## Layer B: Live Shared Spaces

### Shared Core (Rust)
A standalone, open server binary ([ADR-0006](adr/0006-rust-shared-core.md)) — Platform-hosted first, self-hostable later — that runs one or more live **Shared Spaces**:
- **Scenes ([ADR-0012](adr/0012-scenes-are-data.md)):** A scene is a `scene.toml` that puts terrain, buildings, layouts and objects from real client files together, with or without ground, and attaches scripts and data. It is checked as a whole before the Shared Core hosts it, and needs no work from any galaxy. [Describing a scene](scenes.md) is the reference for creators.
- **Authoritative Mesh Collision ([ADR-0003](adr/0003-authoritative-mesh-collision-on-shared-core.md)):** Validates movement against the floors, walls and doors of every building (`.pob`/`.flr`), sampled ground heights and solid objects outdoors, so clients and adapters cannot clip through walls or float.
- **Spatial Interest & Messaging:** Broadcasts arrivals, departures, movement, spatial chat, emotes, SUI prompts/responses, and space-scoped moderation actions.
- **Requirements ([ADR-0008](adr/0008-spaces-state-requirements.md)):** A Shared Space is a scene plus zero or more capability (`<owner>.<where>.capability.*`) or script module (`<owner>.server.script.*`) requirements. An Origin Galaxy and the player's client state what they support, and a player can enter when that covers everything. `sg-modules` works the requirements and asset packs (`<owner>.shared.assets.*`) out from the scene, the Space's own scripts and its modules, through every dependency, when the Space starts. A refusal names everything missing, apart for the galaxy and for the client.
- **Scripts ([ADR-0011](adr/0011-scripts-are-sandboxed-luau.md)):** A Space's own scripts and its script modules run in a Luau sandbox (`sg-script`) on a thread of their own. They react to named events from the Space, from visitors' galaxies and from each other, and show windows, objects, animations, sounds and speech. Limits on time, memory and output keep one script from holding up anything else. [Scripting a Shared Space](scripting.md) is the reference for creators.
- **Gameplay ([ADR-0013](adr/0013-layered-flexible-scripts-and-capabilities.md), [ADR-0014](adr/0014-origin-runners-catalogs-and-transformers.md)):** The Shared Core has no built-in combat system. `sg.server.capability.double_hooks.v1` and Origin Runners expose an Origin Galaxy's real commands, rules, and mechanics safely without mutating Home saves, while `sg.shared.capability.gameplay_display.v1` drives client-safe attributes, states, floating text, and effects. Scripts, community modules, Transformers, and optional first-party modules compose them into complete gameplay.
- **Flight:** A scene can be a piece of space, where visitors fly with six degrees of freedom (`sg.shared.capability.flight.v1`). The Shared Core checks speed, bounds and solid objects, and passes on poses and shots. It has no notion of a hit. Each shot is reported by the galaxy of the pilot who fires it and by no other, so scripts can resolve it once for everyone.
- **Roles:** A Space can have optional modules, for the visitors whose galaxy supports them, and spectators, who lack something that taking part requires. Every entry is answered with the role, the active modules and what is missing. Only the galaxy in the name of a first-party module can support it, which the Shared Core checks against the adapter's token.

### Origin Adapters
The Shared Core does not dictate *how* an Origin Galaxy wires its Origin Adapter internally ([ADR-0001](adr/0001-origin-hosted-adapters.md)). Every adapter drives the same Shared Core link, which holds one authenticated connection, the visits on it and the way home of each visitor:

```mermaid
flowchart LR
  C1["Game Client / Simulator"] <--> A1["UDP Edge Adapter<br/>(SOE UDP v2 + dialect synthesis)"]
  A1 <==> SC1["Shared Core"]
```

- **The UDP Edge adapter** speaks the game client's own protocol, without a game server. It has dialects for SWG Restoration and SWG Source, and serves the lab, CI and demos.
- **Live servers:** [ADR-0014](adr/0014-origin-runners-catalogs-and-transformers.md) pairs a thin session handoff at home with isolated, database-free Origin Runners, Origin Catalogs, and Luau Transformers behind the Shared Core. The open Tier 2 protocol design work (spatial state/AoE/LoS, NPC shadows, batched/direct concurrency, mTLS + strict allowlisting, and reproducible public acceptance criteria) is specified in [Tier 2 Origin Runner Protocol Design](runner-protocol-design.md).

### Dual Entry Modes
- **Character-select entry (universal baseline):** Works for any Origin Galaxy without mid-session character parking.
- **In-world entry (optional Origin addon):** A player enters from an in-world portal/terminal; the Origin Galaxy saves and despawns their home body until they exit or disconnect, then restores them at their saved checkpoint ([ADR-0006](adr/0006-rust-shared-core.md)).

### Custom Asset Streaming (`sg.client.capability.assets_stream.v1`)
An optional client capability ([ADR-0004](adr/0004-asset-streaming-load-screen-mount.md)):
- Origin Galaxies and creators publish signed manifests mapping custom template CRCs to bundle URLs, SHA-256 hashes, and transitive dependency graphs.
- Streaming-capable clients download and mount the bundles a Shared Space needs into a namespaced virtual layer (`shared/<publisher>/...`) with dynamic CRC registration during the `CmdStartScene` loading screen, using content-addressed caching and dependency-graph settling (`settle()`).
- Packs hold every type of file a client loads, terrain, buildings and sound included. Clients that cannot stream can install the same files as a mod ([ADR-0010](adr/0010-real-files-streamed-or-installed.md)). How to build, publish and install them is in [Asset packs](asset-packs.md).
- What a Shared Space requires is there before a player enters, or the player learns what to install. What other visitors wear is optional: an Origin Adapter names the packs its galaxy publishes when it connects, and the Shared Core passes them on to whoever enters. An adapter sends each client only templates that this client has, so an item without its pack is left out and nothing else changes.

### Nothing changes at home
A visit never changes a saved character or its items ([ADR-0009](adr/0009-visits-change-nothing-at-home.md)). Each layer holds this on its own:
- **Protocol:** `sg-proto` has no message or field for an item, credits, experience or a command to a home server. A test lists every field of every message, so a new one has to be added there on purpose. The Shared Core refuses a payload from an Origin Adapter that it does not know or that only it may send.
- **Shared Core and Platform:** a module acts through `ModuleContext`, and the Platform through a fixed list of routes. Neither has a function that reaches a galaxy's saved data. What scripts ask of a galaxy (`sg.server.capability.double_hooks.v1` and Origin Runners) operates strictly on visit-local state and read-only tables. Tests list the functions of the host of a Space and of its scripts as well.
- **Origin Adapter:** the link has no call that writes at home. Every character that leaves for a visit comes back exactly once, to the checkpoint it left from, whatever ended the visit. What the galaxy itself runs for a visitor has to stay clear of its saves, for which [ADR-0014](adr/0014-origin-runners-catalogs-and-transformers.md) proposes Origin Runners without a database.

A module can tell a galaxy what happened to one of its own visitors with a **Space Notification**: the name of an event, the time, and a few facts. It reaches that visitor's galaxy only. An Origin Adapter reads it from its link, as with `EdgeAdapter::notifications()`. What the galaxy does with it is up to its own code. Nothing waits for it and there is no reply: a notification that is ignored, or that finds the connection busy or gone, is dropped, and the visit goes on.

What a notification can say is declared in advance. A module lists its kinds of events with `ModuleHandler::event_kinds()`, and each fact of one is a number up to a limit or one of a few given words, never free text. The galaxy lists the kinds it has reviewed in the configuration of its Origin Adapter. The Shared Core checks each notification against the first list before it sends it, and the adapter against the second when it arrives, so an undeclared one passes neither. The name of an event has to say that something happened. No name of an event or a fact, and no given word, can be a command, such as `player.kill`, or speak of value or of writes, such as `grant.credits`.

Notifications have budgets, for each call of a module and for each second in a Space, by number and by bytes. They wait in a short queue of their own at the Shared Core. It is emptied only while nothing else waits, so they never cost another message its place or an adapter its connection.

---

## Layer A: Social & Federation Platform

One service, `sg-platform`: an HTTP API, a web app and a SQLite database in a single binary. It helps players find each other and get into a Shared Space. It is not in the path of anything that happens there. The [Platform runbook](platform-runbook.md) covers operating it and what an Origin Galaxy implements.

```mermaid
flowchart LR
  W["Browser"] -->|"session cookie"| P
  subgraph P["sg-platform"]
    UI["Web app"] --> API["/api/v1"]
    API --> DB[("SQLite")]
    API --- LIVE["Live rooms<br/>(memory only)"]
  end
  P -->|"sign-in"| M["Discord, Google, mail"]
  P -->|"OAuth 2 + PKCE"| O["A galaxy's website,<br/>if it has one"]
  A["Origin Adapter"] -->|"visits and Link Codes,<br/>with an adapter token<br/>signed by its galaxy"| P
  C["Node<br/>(Shared Core)"] -->|"signed heartbeat"| P
  A <-->|"sg-proto v1<br/>visit token"| C
  G["Game client"] <--> A
```

| Crate | Holds |
| --- | --- |
| `sg-platform-api` | The contract: types, signed records, in-game windows, the terminal's state machine, an HTTP client |
| `sg-platform` | Storage, API, the web app under `web/`, the `sg-platform` command |
| `sg-mock-origin` | A mock Origin Galaxy, which is also the reference for the consent and character endpoints and for handing over a Link Code, and a mock Discord or Google |
| `sg-platform-demo` | The whole network on loopback, and the end-to-end proof |

### Accounts and Passports

- **An account of its own ([ADR-0005](adr/0005-oauth-account-linking-and-space-scoped-moderation.md)):** a Platform Account depends on no galaxy, and no galaxy depends on it. Entering a Shared Space from the game takes none.
- **Any Sign-in Method:** Discord, Google, a passkey, a link sent by email, or an Origin Galaxy that offers its website for it. Each is a row in `identity_links` with the kind of provider, the provider and its own ID for the person, so another provider is configuration and not a new schema. A player can attach several, and the last one that works cannot be removed. Nothing is merged because two email addresses are equal.
- **Two ways to link a character:** the player enters a Link Code in the game, and the galaxy passes it on with the character's ID and its adapter token. Or the player ticks characters on the galaxy's website, if it has one, and the Platform reads them once and keeps no game credential. Both lead to the same `(origin_galaxy_id, canonical_character_id)`.
- **Unlinking hides, and linking brings back.** The records, memberships and choices of an unlinked character stay in the database, and the same account finds them again. What decides is the order in which galaxies were asked and codes entered, never the order in which answers arrive. If somebody else proves that the character is theirs, it moves to them in one step with its signed records. Nothing that the earlier player wrote or chose goes with it. If it comes back to them, it is hidden and in no guild, as a new one is.
- **Signing in with a galaxy is a choice of its own.** Whoever runs a galaxy could sign in as the players who use it for that, and the page says so. Linking a character never turns it on.
- **Hidden until shown:** a linked Character Shell is visible to its owner only. No public answer and no answer to a galaxy differs because of a hidden one, not even by a count. Hidden rows are filtered in the database query, and the owner shows characters one at a time.
- **Found by interest, and only by choice:** a player can put up to five interests on their Passport, from the network and from galaxies they linked. `GET /api/v1/people` lists those who also chose to be found and show at least one character. A galaxy's own interest is public only while a character on that galaxy is, since it would otherwise give a hidden one away. That includes a galaxy's own name for an interest of the network: whoever looks for either finds the player, but only while the character shows.
- **History that outlives its source:** a galaxy signs each History Attestation with its own key. The Platform stores the signed text, and the player can export it. Anyone who has the galaxy's public key can check it after the galaxy, or the Platform, is gone. A Passport draws what is signed or recorded with a solid border and what the player wrote with a dashed one.

### Communities and Holonet

- **Listings** of guilds, Discord servers, playgroups and people looking for each other, found by interest tags. The vocabulary of the network is small and shared, and each galaxy can add tags of its own.
- **Whoever knows vouches:** a guild's Chapter counts only once its Origin Galaxy has confirmed it, with its own count of members. A galaxy can also confirm a Discord listing. The galaxies that a Discord names for itself are shown apart from those that confirm it.
- **The Holonet** holds what galaxies and guilds publish. News about Shared Spaces is worked out from their state when it is read, so a cancelled date leaves no stale story.

### Shared Space registry

- **A room is open because its Node says so.** Every Shared Core sends a signed report of its rooms and visitors every 15 seconds, and at once when a room empties or fills. A Node whose report could outgrow what the Platform reads does not start. 45 seconds without one, and its rooms are no longer listed as open. Live room occupancy stays in memory only, while heartbeat replay watermarks and ended boot IDs are persisted in SQLite so replayed heartbeats cannot reopen a stopped room across restarts.
- **A night counts for whoever was there to host it.** It takes two visitors, one of them a character that its scheduler shows on their Passport. For this a report carries a mark for each character present: an HMAC of that report, room, galaxy and character under a secret that only this Node and the Platform have. The Platform compares the marks with the scheduler's public characters, for the date that was on when the Node made the report, and drops them. A node learns nothing about accounts, and a hidden character never earns credit, because the credit would reveal it.
- **Entry is decided twice.** For an Origin Adapter whose galaxy lets its players in, the Platform checks requirements, guild access, opening and free places, and signs a visit token for one character, one room, one Node and one use, valid for two minutes. The Shared Core then has the last word at the door.
- **Each galaxy has its own entry policy.** It either opens every room it did not block, or only those it allowed. Which rooms its terminals show is a separate choice among the ones its players may enter, and which rooms the website lists is up to the Platform's operator.
- **What is missing is known before anyone tries.** The Platform keeps what each room required when its Node last ran it. The player sees what their galaxy lacks on the website, `GET /api/v1/spaces/{space_id}/galaxies` tells a creator how every galaxy stands, and `GET /api/v1/origin/spaces` tells a galaxy's owner about every room. For a room that is unlisted or for one guild, only its schedulers, the operator and members of that guild get the second answer, the members for an hour after their galaxy confirmed the guild in a link, and the website says nothing about the way in.
- **A list may hope, a door may not.** A list says that players can enter if their client may turn out to have what it takes. A visit token and the Shared Core go by what the adapter says about this one client. If it says nothing, the client can do `sg.shared.capability.spatial.v1` and has the galaxy's asset packs without proof of their version, so it neither streams nor passes for a pinned catalog.
- **One key per galaxy** signs the visit tokens, and nodes trust those keys for nothing else. A leaked one affects one galaxy.
- **The web page and the game show the same window.** `sg_platform_api::sui` turns directory data into the windows of in-game terminals. The Origin Adapter shows them to players, and the web app draws its previews from the same answer.

### Spaces that creators make

- **The Platform says what should run, and the node makes it so.** An invited creator picks a scene and Script Modules on the website. The Platform stores that, and the node that hosts creators' Spaces asks every second which ones to run, with a signed report of how they are doing. It closes what is not wanted and starts what is new. A new Space goes to the first node that offers what it is made of and has room, and stays there. The node opens every connection itself, and it builds a Space only from the scenes and modules in its own configuration, so the Platform can send it no files and no code.
- **The preview is the requirement.** The Platform and the node work out what a pick requires with the same code from the same offer. The creator sees how every galaxy stands before the Space exists, and what a Space requires is fixed when it starts, like its scene and how many visitors it takes. Changes to its scene or modules wait for the next start. If the node itself starts again with other modules, the Platform works out what its open Spaces require from the new offer before the node runs them, and nobody gets a visit token by the old one.
- **An unused Space sleeps.** When nobody has been there for a while, the node drops it with its scripts. It stays listed as open. The next visitor whose galaxy lets them in and who meets its requirements wakes it, and their visit token waits until the node says that it runs. A Space never sleeps while someone with a token may still arrive.
- **A link names a Space and grants nothing.** `/enter?space=<id>` explains the way in, and `sharedgalaxies://enter?platform=<url>&space=<id>` is the same for a launcher or character select. `sg_platform_api::EntryLink` reads both. Whoever has the link still needs a visit token from their galaxy. A Space that only its link leads to is on no list and no terminal.

### When a part is missing

| What stops | What goes on |
| --- | --- |
| The Platform | Every Origin Galaxy, and every visit that is under way. New visits wait |
| A Node | The directory, which lists its rooms as closed, and all other Nodes |
| An Origin Galaxy | Its players' Passports, and the proof of its signed history. Players who sign in with that galaxy need a second Sign-in Method |
| Discord, Google or the mail | Every session that is open, and every other Sign-in Method |

### Web app

Static pages, one stylesheet and small ES modules, with no build step and nothing from another host. A page is the same bytes for everyone and fills itself from the public API. What people write is only ever set as text, and the Content Security Policy forbids inline scripts and styles as a second line of defence.

### Moderation

- **In a Shared Space**, its owners and moderators can mute, kick or ban visitors. Shared Core enforces it at once and returns the visitor home. No Shared Space ban ever bans an Origin Galaxy account.
- **An Origin Galaxy** decides which Shared Spaces its own players may enter, and keeps an independent kill-switch: it can disconnect its adapter at any time.
- **The Platform's operator** can take a Passport, listing, story or date out of the directory, and take down any Shared Space that a creator made: no more visit tokens, and its node closes it within seconds. Configured rooms are the operator's own.

---

## Build Sequence

1. **MVP (Layer B):** Canonical protocol (`sg-proto v1`) + Rust Shared Core (base spatial presence + authoritative mesh collision + SUI + stub auth) + Restoration Origin Adapter (UDP Edge) + SWG Source Origin Adapter proving cross-codebase play in one classic interior.
2. **Asset Streaming:** `sg.client.capability.assets_stream.v1` capability + signed Origin manifests + loading-screen namespaced mount in `client-tools`.
3. **Layer A Platform:** Platform Accounts and Passports, sign-in methods, character linking, signed history, federated interest tags, Communities, Holonet, and the Shared Space registry with visit tokens and in-game terminals. Built: `cargo run -p sg-platform-demo` shows it, and `milestone_e2e` proves it.
4. **Modules, scenes and creating Spaces:** arbitrary scenes, script modules, first-party modules tied to each galaxy's mechanics, real files for every client, creation from the website, and a kit for joining and self-hosting.
