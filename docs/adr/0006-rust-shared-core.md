---
status: accepted
---

# Rust Shared Core with dual entry modes

The Shared Core is written in Rust as a standalone, open server binary, and supports two Origin Galaxy entry modes: character-select entry as the universal baseline, and in-world entry (parking/despawning the home character and restoring a return checkpoint) as an optional Origin-side server addon.

## Considered Options

- **C++ Shared Core (rejected for v1):** Matches `swg-main` / `SWG-Source` tooling, but carries slower prototyping and heavier cross-platform build/packaging overhead for an open self-hostable binary.
- **Go / TypeScript Shared Core (rejected for v1):** Fast protocol iteration, but less predictable latency and memory profile once authoritative mesh collision and high-density spatial ticks scale up.
- **In-world entry only (rejected):** Forces every Origin Galaxy to wire mid-session character parking/despawning before joining its first Shared Space.
- **Rust Shared Core + dual entry modes (chosen):** Delivers a fast, self-hostable binary suited to authoritative mesh collision while letting Origin Galaxies onboard via character-select first and add seamless in-world portals as an optional module.

## Consequences

- The canonical Shared Core ↔ Origin Adapter protocol must be language-neutral (so C++ Origin Adapters on Restoration and SWG Source talk cleanly to the Rust Shared Core).
- Entry lifecycle in the canonical protocol treats a visit uniformly regardless of whether the Origin Adapter launched it from character select or parked an in-world character.
