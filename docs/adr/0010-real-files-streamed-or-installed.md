---
status: accepted
---

# Real files, streamed or installed, with safe fallback

Space and module assets reach players as the real files, delivered through client asset streaming and dynamic template registration ([ADR-0004](0004-asset-streaming-load-screen-mount.md)) or via installable mod archives for clients that cannot stream (such as 14.1). Origin Galaxies may also publish asset packs for their custom clothing and appearance items so streaming or modded clients almost never need fallback.

At the same time, safe fallback/omission remains in place as a safety net whenever a client lacks an unfamiliar visitor's personal item—whether due to an unpatched client, a mid-visit late arrival, or an Origin Galaxy choosing not to publish its custom art packs openly. A missing visitor wearable must never crash a client, strip an entire outfit, or block entry unnecessarily.

## Considered Options

- **Stand-ins for Space and module assets (rejected):** creators' custom worlds and props should appear as the real files.
- **Ban fallback completely even for visitor gear (rejected):** blocks or reloads rooms on mid-visit late arrivals, breaks 14.1 visitors when Origins ship new custom clothes, and assumes every Origin is willing to publish its custom art openly.
- **Real files first, Origin asset packs optional, safe fallback preserved as a safety net (chosen).**

## Consequences

- Required Space/module files are checked before entry and satisfied by streaming or installed mods.
- Streaming covers every client file type needed by scenes and modules, including terrain, buildings, models, textures, sounds, and client text.
- The presenter's safety filter remains active as a backstop when a client genuinely lacks a visitor's personal template, while streaming and Origin packs aim to make hitting that fallback rare.
