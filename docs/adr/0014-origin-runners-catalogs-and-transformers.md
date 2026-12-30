---
status: proposed
---

# Proposed Four-Layer Space Architecture: Home Handoff, Shared Core World, Origin Runners, and Catalogs & Transformers

> **Status: Proposed.** This document captures the architectural direction currently under active feasibility investigation. Earlier live-production Embassy approaches are retired; the unproven execution, catalog, and transformer layers below remain subject to spike verification before acceptance.

## Context

Three findings from our earlier spikes and cross-codebase audits motivate this proposal:

1. **Live-production Embassy isolation did not scale:** Hosting visits inside a live production `SwgGameServer` required an invasive multi-dozen-file guard patch and disabling Origin scripts, which broke real Origin mechanics while creating unsustainable merge debt.
2. **Single-engine Sandboxes with embedded Luau were overfit:** Routing game clients directly to a single-engine Restoration `SwgGameServer` with an embedded C++ Luau VM prevented cross-galaxy Spaces (other engines' clients cannot connect to a Restoration game server) and forced narrow combat-only C++ hooks rather than general Space authority.
3. **Real game logic spans scripts, data, and C++ differently across engines:**
   - On SOE-lineage servers (SWG Restoration and SWG Source), substantial gameplay lives in Java scripts and datatables, while stateful engine subsystems (buff timers, skillmod aggregation, command queues, crafting sessions, ship controllers, and C++ commands) remain in C++, with ABI and behavioral differences between Restoration and SWG Source.
   - On SWGEmu Core3, most `.lua` files are declarative data tables (`screenplays/` holds Lua logic for quests, events, and conversations), while core mechanics (combat, healing, entertaining, buffs, crafting, AI, and space combat) live in C++.

### What Is Demonstrated vs. Proposed

- **Demonstrated in earlier spikes (per engine):**
  - *SWG Restoration:* Thin Home `ConnectionServer` session handoff with zero relog across hops, live Home chat/mail, and no tested Space gameplay consequences persisted to Home visitor/item records while visiting a separate process (`ornj/sg-handoff-spike`, `ornj/sg-combat-spike`).
  - *SWGEmu Core3:* Stateful Rust SOE UDP front relay with minimal Home Core3 changes, zero relog across hops, live Home chat/mail, and no tested Space gameplay consequences persisted to Home character, item, buff, or credit records (`spike-3-core3`; normal server housekeeping/clock records continued).
  - *SWG Source:* Real client protocol compatibility demonstrated separately; full two-cluster zero-relog handoff remains to be verified.
- **Proposed & unproven (subject to active feasibility spikes):**
  - Running real Origin engines as database-free Origin Runners behind a single Shared Core world.
  - Engine-emitted Origin Catalogs and general composable Transformers across all three engines.
  - Cross-engine state convergence, speculative rollback, and partial-effect consistency.

## Proposed Architecture

### Layer 1 — Thin Origin-Controlled Home Handoff
- Each Origin Galaxy retains control over its client integration ([ADR-0001](0001-origin-hosted-adapters.md)) and provides a thin session handoff (such as a Home `ConnectionServer` dialer on SOE-lineage servers or a UDP front relay on Core3) that keeps Home social services alive, unloads or isolates Home persistence for the visit, and connects the player's existing client session to the Shared Space without relaunching.

### Layer 2 — Shared Core as the Authoritative Space World
- Shared Core owns the Scene, authoritative visit state, collision ([ADR-0003](0003-authoritative-mesh-collision-on-shared-core.md)), and bounded Luau Space scripts and **Script Modules** ([ADR-0011](0011-scripts-are-sandboxed-luau.md)).
- Space scripts and Script Modules can handle any event from scratch, invoke real Origin mechanics, or intercept and modify proposed outcomes before commit.

### Layer 3 — Isolated Origin Runners
- Real upstream Origin code runs inside isolated, database-free **Origin Runners** with no write path to Home persistence. Together with its **Origin Catalog**, an Origin Runner is how an Origin Galaxy brings its real code and definitions into Shared Spaces — without requiring a hand-written first-party wrapper module. This lets Origin teams ship routine upstream updates without rewriting game logic in a second language while retaining control over what code or data they disclose.
- **Illustrative design under investigation:** Running real DB-free engine workers (`SwgGameServer`, `core3`) behind a uniform Runner contract (`Handshake`, silent shadow sync, speculative `Invoke` returning proposed effects, silent authoritative commit back-sync, and rollback on cancel), keeping visit-private state (`scriptVars`, local timers) inside the Runner for the duration of the visit.
- **Future optimization option:** A lighter standalone JVM or Lua worker may later sit behind the same contract for proven script-only capabilities if warranted.

### Layer 4 — Origin Catalogs & Composable Transformers
- **Origin Catalogs** expose the real definitions and metadata an Origin chooses to disclose for reuse so creators, Spaces, and Transformers reference real symbols instead of brittle hardcoded strings and catch incompatible upstream changes early.
- **Transformers** are reusable, composable Luau translations — packaged as Script Modules on Shared Core (or registered locally by a Space Script) — wherever gameplay, content, state, or presentation crosses a compatibility boundary, covering any supported data, behavior, or presentation (characters, items, attributes, templates, buffs, commands, animations, effects, UI, etc.).
- A Transformer may preserve an existing representation, construct a supported new one, or translate between representations. Presentation depends on the receiving client's actual **Capabilities** and available assets (streaming, supplemental CRCs, installed packs/mods, or transformed equivalents), while honoring [ADR-0010](0010-real-files-streamed-or-installed.md) where real files are required.
- Specific catalog generation mechanics, binding formats, registration APIs, and execution ordering remain open to spike verification.

### Concept Boundaries
- **Capabilities** declare what clients and Origin Galaxies support (such as scenes, flight, gameplay display, asset streaming, or supplemental buffs).
- **Origin Runner + Origin Catalog** is how an Origin Galaxy brings its real server code and definitions into Shared Spaces, with no mandatory hand-written first-party wrapper module.
- **Script Modules** are reusable Luau packages running on Shared Core — covering minigames, composable Transformers, and optional origin-published wrappers or rulesets.

## Open Questions & Feasibility Risks

Before accepting this ADR, our spikes must resolve:

1. **DB-free engine boot & diff footprint:** Can Restoration's `SwgGameServer` and Core3's `core3` boot cleanly without production databases or cluster services with a small, maintainable additive diff?
2. **Partial effect modification & private state consistency:** When a Space script modifies or rejects *part* of a Runner's proposed effects (e.g., halving a heal or dropping one effect while keeping another), what happens to Runner-private state (`scriptVars`, delayed callbacks, immediate read-after-write side effects like `healing.java`)?
3. **Silent reconciliation vs. trigger loops:** Can committed Space state sync back into Runners without re-firing `On*` gameplay triggers?
4. **Interaction with ADR-0011 timeouts:** Clarify which Space script decisions retain allow-by-default timeout behavior versus aborting speculative Runner transactions.
5. **Cross-engine proof:** Demonstrate real cross-server gameplay (both combat and non-combat, with live Space modification, state continuity, Home isolation, upstream maintainability, and capability-aware client presentation) with real clients.

## Relationship to Existing ADRs

- **[ADR-0007](0007-origin-adapter-seam.md):** Retired for live production servers; this ADR is its proposed replacement.
- **[ADR-0013](0013-layered-flexible-scripts-and-unsaved-doubles.md):** Live-server unsaved doubles and live-server double hooks are retired across ADR-0013; its layered scripting, composition, and truthful admission principles remain active.
- **[ADR-0012](0012-scenes-are-data-played-on-a-stage.md):** General Scenes, custom terrain, real client files, and authoritative collision remain active; the Embassy game-server Stage mechanism is historical/conditional.
- **[ADR-0001](0001-origin-hosted-adapters.md), [ADR-0003](0003-authoritative-mesh-collision-on-shared-core.md), [ADR-0004](0004-asset-streaming-load-screen-mount.md), [ADR-0005](0005-oauth-account-linking-and-space-scoped-moderation.md), [ADR-0006](0006-rust-shared-core.md), [ADR-0008](0008-spaces-state-requirements.md), [ADR-0009](0009-visits-change-nothing-at-home.md), [ADR-0010](0010-real-files-streamed-or-installed.md), [ADR-0011](0011-scripts-are-sandboxed-luau.md):** Remain active and guide this proposal.
- **Stop rule ([REQUIREMENTS.md](../REQUIREMENTS.md) §7):** If candidate spikes show DB-free execution, shadow convergence, or rollback are infeasible or require unacceptable maintenance debt, stop and revise before scaling.
