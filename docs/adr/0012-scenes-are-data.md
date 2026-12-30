---
status: accepted
---

# Scenes are data validated by the Shared Core

A creator describes a scene as data (`scene.toml`): a terrain or space environment, sampled ground heights, buildings, objects from real client files, and attached scripts. The Shared Core validates the entire scene before hosting it and enforces movement and collision indoors and outdoors without requiring Origin Galaxies to install per-scene server files.

Live tests with SWG Restoration, SWG Source, and Core3 clients confirm that a client renders whatever terrain, environment table, buildings, and objects it is given as long as its local or streamed asset packs contain those files.

## Considered Options

- **Every galaxy installs each scene on its server (rejected):** Every new scene would wait for each galaxy's operator to install files and restart, coupling Space iteration to Origin server deployments.
- **Origin game servers validate outdoor movement (rejected):** Each fork would evaluate terrain differently and require the scene's terrain files on its own servers.
- **A custom world editor or proprietary format (rejected):** Existing SWG tools already build terrains, snapshots, and interiors. `scene.toml` composes those real files and adds scripts, data, arrival points, and solid bounds.
- **Evaluating procedural `.trn` layers inside Shared Core (rejected for now):** Procedural terrain heights follow engine-specific noise stacks where minor drift lifts visitors off the ground. Sampling heights once from a client or server into the scene package stays exact.
- **Data-driven scenes validated and simulated by Shared Core (chosen).**

## Consequences

- `sg.shared.capability.world.v1` is the capability to show a scene with a world of its own. Single-building indoor scenes do not require it.
- A client missing a scene's terrain closes on load, so terrain availability is checked before entry. An installed terrain maps to `sg.shared.assets.world.<name>.v1` with a content fingerprint; custom terrains require their pack manifest to list both terrain and environment table.
- A world requires a complete 25-column environment table for Pre-CU 14.1 client compatibility.
- Outdoor movement follows sampled ground heights, building `.pob`/`.flr` walls, and declared `solid` objects, extending [ADR-0003](0003-authoritative-mesh-collision-on-shared-core.md) beyond interiors.
- Scene time of day starts per visitor on arrival.
