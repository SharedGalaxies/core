---
status: accepted
---

# Loading-screen bundle mount for custom asset streaming

Asset streaming is a client capability built around loading-screen bundle mounting (`CmdStartScene` transition) rather than live mid-frame hot-swapping of newly discovered custom templates. Participating Origin Galaxies publish signed manifests mapping their custom template CRCs to bundle URLs, checksums, and dependency graphs so players do not have to pre-download every galaxy's full archive stack.

## Considered Options

- **Live mid-frame streaming via `Akilleez-QA/swg-web-client`'s HD streaming approach (evaluated and partially adopted):** Inspection of `Akilleez-QA/swg-web-client` (`lib/hd-stream.js`, `public/native/hd-files.mjs`, `ArchiveVfs.h`, `OsFile.cpp`) confirms a lock-free pattern—replacing `OsFile` with HTTP Range reads, a ready-bitset, and full dependency-graph settling (`settle()`) so the game thread never blocks and falls back to stock assets until a file and its dependencies are checksum-verified. However, its `ArchiveVfs` seals its archive list at boot and overrides known stock paths rather than dynamically registering new template CRCs or hot-swapping already-instantiated wearables mid-frame.
- **Loading-screen bundle mount with `hd-stream`-style dependency settling (chosen):** Mount the bundles a Shared Space needs into a namespaced virtual layer (`shared/<galaxy_id>/...`) with dynamic CRC registration during the `CmdStartScene` loading transition, while borrowing the content-addressed cache, checksum verification, and dependency-graph settling pattern from `swg-web-client`.

## Consequences

- Avoids multithreaded mid-frame mesh/skeleton hot-swap crashes and `CreatureObject` wearable-loop aborts on unknown CRCs in native C++ clients (`client-tools`).
- Each Origin Galaxy can serve its own custom bundles (or publish them through shared storage) indexed by content hash and manifest.
- Web clients can stream the same manifests seamlessly on demand, and the namespaced layer plus dynamic CRC registry provides a direct upgrade path if mid-frame hot-swap is added to native clients later.
