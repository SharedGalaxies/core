---
status: accepted
---

# Origin-hosted adapters over a canonical Shared Core protocol

Players stay connected to their Origin Galaxy's IP and game client when entering a Shared Space, and each Origin Galaxy hosts its own Origin Adapter speaking a single versioned canonical protocol to the Shared Core. Because custom SWG forks diverge continuously in client wire schemas (`CREO`/`PLAY` baselines, transform types, version strings), pushing wire translation to the Origin Galaxy keeps the Shared Core engine-neutral, stateless with respect to Origin character databases, and decoupled from downstream client patches.

## Considered Options

- **Platform-hosted multi-client codecs (rejected):** The Shared Core would directly accept raw SOE UDP connections from every fork's client. Every fork's client update would risk breaking the Shared Core, and players would have to reconnect to a separate IP or login flow.
- **Origin-hosted adapter (chosen):** The Shared Core defines one canonical protocol and leaves internal adapter wiring to each Origin Galaxy, keeping wire-protocol maintenance and client updates on the Origin side.

## Consequences

- Each participating Origin Galaxy owns maintaining its Origin Adapter whenever its client protocol changes.
- Shared Core holds no Origin character persistence, and nothing that happens in a Shared Space changes an Origin character ([ADR-0009](0009-visits-change-nothing-at-home.md)).
- The canonical protocol must be semantic and versioned (presence, movement, speech, emotes, appearance, SUI, capabilities) rather than raw SOE wire packets.
