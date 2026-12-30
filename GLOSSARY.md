# Shared Galaxies

A federated platform and runtime layer that connects independent Star Wars Galaxies servers so players can share identity, communities, and live spaces without merging worlds or economies.

## Language

**Origin Galaxy**:
An independent Star Wars Galaxies server with its own rules, database, accounts, and game clients.
_Avoid_: Home server, shard, source server

**Shared Space**:
A hosted live place that players from one or more Origin Galaxies enter together, made of a Scene and its Requirements.
_Avoid_: Shared galaxy, shared scene, cross-server room

**Shared Core**:
The lightweight, engine-neutral game server software that simulates a Shared Space.
_Avoid_: Common engine, central server, neutral host

**Origin Adapter**:
The Origin-controlled integration between an Origin Galaxy's clients and systems and Shared Galaxies.
_Avoid_: Bridge, proxy, connector, relay

**Space Notification**:
A short factual statement from a Shared Space to a visitor's Origin Galaxy about something that happened during the visit, carrying no value or instructions to mutate Home state, which the galaxy may ignore.
_Avoid_: Reward, callback, webhook, command

**Character Shell**:
A read-only representation of a character's identity, appearance, and history used for Passports and cross-galaxy identity import (distinct from the richer visit-local gameplay state used inside a Shared Space).
_Avoid_: Toon, import, clone

**Scene**:
The world of a Shared Space: its terrain or space environment, buildings, objects, and attached scripts.
_Avoid_: Map, level, room

**Requirement**:
A Capability, Script Module, or asset requirement that a Shared Space needs from a visitor's Origin Galaxy or client.
_Avoid_: Dependency list, tier, profile

**Capability**:
What clients and Origin Galaxies support: a named, versioned ability (`<owner>.<where>.capability.<name>.v<N>`, such as `sg.shared.capability.scene.v1`) that an Origin Galaxy or client either supports completely or does not (`server` capabilities apply only to galaxies).
_Avoid_: Capability Module, tier, feature flag

**Script Module**:
A reusable Luau package that runs on Shared Core (`<owner>.server.script.<name>.v<N>`), such as minigames, Transformers, or optional origin-published wrappers and rulesets.
_Avoid_: Plugin, content module

**First-party Module**:
A Script Module published by an Origin Galaxy on Shared Core (such as an origin-authored wrapper, Transformer, or ruleset). Publishing one is optional for Origin integration — an Origin Runner and Origin Catalog bring the galaxy's real code and definitions into Shared Spaces without a mandatory wrapper module — though a Space may still require a published First-party Module for a role.
_Avoid_: Ruleset, combat kit, official pack

**Rule**:
A reusable condition or behavior applied during a visit (for example, blocking or modifying an action before it runs).
_Avoid_: Filter, policy, guard

**Placement**:
Where a Shared Space puts a visitor's ship, counted so that whatever the pilot's client said of its flight before that is told apart from what it says afterwards.
_Avoid_: Teleport, correction, spawn

**Spectator**:
A visitor who lacks something that taking part in a Shared Space requires, and watches.
_Avoid_: Guest, observer, limited visitor

**Community Module**:
A Script Module published by anyone else.
_Avoid_: Third-party plugin, user mod

**Space Script**:
A script that belongs to one Shared Space and comes with it, so nobody has to support it.
_Avoid_: Built-in module, local module

**Event**:
Something that happened in a Shared Space or that a visitor's Origin Galaxy passes on to it, as a name and data that scripts react to.
_Avoid_: Trigger, hook, intent

**Decision**:
What scripts answer when something is about to happen, in the order that the Shared Space's creator chose.
_Avoid_: Override, veto, priority

**Support**:
What an Origin Galaxy provides (Capabilities, Script Modules, and Asset Packs included in its client distribution) and what a player's client provides (Capabilities and available Asset Packs), which together have to cover every Requirement for a player's chosen role before they can take part.
_Avoid_: Declaration, compatibility profile

**Asset Pack**:
A named, versioned set of real client files, named `<owner>.shared.assets.<name>.v<N>`, that scenes, scripts, Script Modules, or a galaxy's characters use and that a client streams or has installed.
_Avoid_: Content module, skin pack, stand-in

**Entry Policy**:
An Origin Galaxy's own choice of whether a Shared Space it has no rule for is open to its players, with rules that allow or block single Spaces.
_Avoid_: Approval, whitelist, network ban

**Platform Account**:
A player's own identity on the Platform, which depends on no Origin Galaxy. Its player signs in with any Sign-in Method they attached, and can link characters of any Origin Galaxy to it. Each Origin Galaxy keeps its own game login.
_Avoid_: Global login, master account, station account

**Sign-in Method**:
One way for a player to prove that a Platform Account is theirs, such as a Discord account, a passkey or an email address. An account can have several, and always keeps one that works.
_Avoid_: Sign-in key, credential, SSO

**Link Code**:
A short code that a signed-in player gets from the Platform and enters in the game, once, to link the character they are playing to their Platform Account.
_Avoid_: Pairing key, activation code, recovery code

**Community**:
A player-organized group listed on the Platform — such as a cross-galaxy guild, a Discord server, or an interest-tagged playgroup — independent of any top-level Platform forum or chat.
_Avoid_: Global guild, official forum, platform server

**Passport**:
The profile a Platform Account shows: who the player is across galaxies, with the Character Shells and history they chose to show.
_Avoid_: Profile page, global character, resume

**Holonet**:
The news feed of all galaxies: what Origin Galaxies and guilds publish, and which Shared Spaces are open or about to be.
_Avoid_: Forum, blog, timeline

**Chapter**:
A guild's part on one Origin Galaxy, confirmed by that galaxy.
_Avoid_: Branch, sub-guild, guild link

**History Attestation**:
A record signed by an Origin Galaxy about one of its characters, which anyone with the galaxy's public key can check without asking it.
_Avoid_: Achievement, badge, certificate

**Creator**:
A player who creates or manages a Shared Space.
_Avoid_: Owner, builder, host

**Node**:
One running Shared Core, as the Platform knows it.
_Avoid_: Server, host, instance

**Origin Runner** *(proposed)*:
How an Origin Galaxy brings its real server code into Shared Spaces: an isolated, database-free execution environment that runs the galaxy's real functionality during visits without mutating Home state and without requiring a hand-written first-party wrapper module.
_Avoid_: Sandbox server, sidecar engine

**Origin Catalog** *(proposed)*:
How an Origin Galaxy brings its real definitions and metadata into Shared Spaces alongside its Origin Runner, so creators, Spaces, and Transformers can reference real symbols reliably and detect incompatible upstream changes early.
_Avoid_: Scraped table dump, hardcoded ID list

**Transformer** *(proposed)*:
Reusable, composable Luau logic — packaged as a Script Module on Shared Core (or registered locally by a Space Script) — that translates data, behavior, or presentation between compatible representations across Origins, Spaces, and clients.
_Avoid_: Inline glue code, ad-hoc mapper
