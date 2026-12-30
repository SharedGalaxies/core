---
status: accepted
---

# Spaces state requirements, galaxies state support

A Shared Space is a scene plus zero or more capability or script module requirements. An Origin Galaxy, and each player's client, states what it supports. A player can enter when that support covers every requirement. This replaces the split into Capability Modules and Content Modules in [ADR-0002](0002-composable-all-or-nothing-modules.md) and keeps its all-or-nothing admission.

- **Capabilities** (`sys.*`) are defined by Shared Galaxies and built into the platform.
- **Script modules** (`script.*`) are bodies of code and data that a Space loads. First-party modules are published by an Origin Galaxy and carry its real mechanics, tied to its own code. Community modules can be published by anyone.
- **A Space's own scripts** come with it. They are not a requirement on a galaxy, though the capabilities and modules they use are.

## Considered Options

- **Capability and Content Modules (superseded):** art catalogs are not something a creator should choose or a galaxy should support by name. Files follow from what a Space uses ([ADR-0010](0010-real-files-streamed-or-installed.md)).
- **One shared gameplay system in the platform (rejected):** the engines share almost no abilities, attributes or scales, and creators should be able to change or replace any mechanic.
- **Community scripts only (rejected):** scripts without a tie to a galaxy's own code cannot reach its real abilities, triggers and data.
- **Requirements and support, with first-party modules (chosen).**

## Consequences

- Requirements are worked out from a Space's scene, scripts and modules, through every dependency.
- Asset packs (`assets.*`) follow from the scene, scripts and modules that use them, and are checked with the requirements ([ADR-0010](0010-real-files-streamed-or-installed.md)).
- Support alone lets nobody in. Each Origin Galaxy chooses whether a Space it has no rule for is open to its players (default-allow with blocks, or default-deny with an allowlist). What its terminals show is a second choice, and what the website lists is the Platform operator's.
- Discovery shows what is missing when a player cannot enter, to the player, the creator and the galaxy's owner, and whether the galaxy or the client lacks it.
- A running Space keeps the requirements it started with. A new version of a module reaches it when it starts again.
- The platform holds no gameplay of its own. Missing building blocks are added as general capabilities.
- Where a first-party module's code runs is decided by the implementation, engine by engine if needed.
