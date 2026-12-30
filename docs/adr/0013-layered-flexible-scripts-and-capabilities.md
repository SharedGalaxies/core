---
status: accepted
---

# Flexible layered scripts, composable modules, and unified naming

Shared Spaces support arbitrary gameplay — from pure Space-side mini-games and custom rulesets to single-galaxy native mechanics and cross-galaxy combinations — without baking any gameplay system into the Shared Core or mutating saved home state.

## Decision

### 1. Composable layers

1. **General platform capabilities (`<owner>.{client,shared,server}.*`)** provide thin, game-agnostic building blocks rather than a built-in combat or game system:
   - **Client capabilities (`client`):** asset streaming, supplemental CRCs, dynamic slot/customization registries, custom renderers.
   - **Shared capabilities (`shared`):** scene and world loading, spatial movement and collision, 6-DOF spaceflight transforms, gameplay display primitives (attribute bars, buffs/states, animations, effects, projectiles, fly-text), and shared templates/datatables read by both sides.
   - **Server capabilities (`server`):** command/ability hooks, event/trigger forwarding, and Origin Runner execution ([ADR-0014](0014-origin-runners-catalogs-and-transformers.md)).
2. **Composable Script Modules** share one package layout (scripts attached to objects, visitors, or the Space; shared libraries; datatables; server text; and optional client/shared assets):
   - **Space and Community Modules** run in sandboxed Luau on the Shared Core ([ADR-0011](0011-scripts-are-sandboxed-luau.md)). Their requirements are simply the capabilities, modules, and assets they import.
   - **First-party Modules** are optional Luau modules published by an Origin Galaxy (such as reusable Transformers or custom rulesets). Origin Galaxies bring their real server mechanics and definitions into Spaces via Origin Runners and Origin Catalogs ([ADR-0014](0014-origin-runners-catalogs-and-transformers.md)) without having to hand-port rules into a wrapper module.
   - **Space Scripts** ship with one Space and never become a requirement on any galaxy; only what they import becomes a requirement.
3. **Truthful admission (required vs. optional/role-scoped):**
   - A **required** capability, module, or asset must be supported by the entering visitor's galaxy and client for their role (such as participant vs. spectator). No galaxy ever claims support for another galaxy's private module.
   - Cross-galaxy Spaces declare required baseline capabilities and optional per-galaxy bindings or Transformers, showing each player their exact role and any missing requirements before entry.

### 2. Unified naming scope

Identifiers follow `<owner>.<where>.<kind>.<name>[.v<N>]`:

- `<owner>`: `sg` (Shared Galaxies platform), `<galaxy>` (Origin Galaxy id), `community.<author>`, or `space` (Space-local).
- `<where>`: `client` (client-only), `server` (server-only), or `shared` (needed by both client and server).
- `<kind>`: `capability`, `script`, `assets`, `data`, etc.

## Considered Options

- **Hard-coding a platform combat or game system in Shared Core (rejected):** Locks Spaces into one opinionated ruleset and fights SWG's divergent Pre-CU/CU/NGE forks.
- **Automatic foreign-module support (rejected):** Violates explicit requirement matching ([ADR-0008](0008-spaces-state-requirements.md)) by admitting visitors whose galaxy cannot fulfill a module's contract.
- **Layered capabilities, composable Luau Script Modules, truthful role-scoped admission, and unified naming (chosen).**

## Consequences

- `sg-script` provides general gameplay hooks, display primitives, event dispatch, and Origin Runner/Catalog/Transformer APIs rather than special-casing any single game mode.
- Structural home isolation ([ADR-0009](0009-visits-change-nothing-at-home.md)) and real Origin server mechanics execution are handled cleanly by isolated, database-free Origin Runners ([ADR-0014](0014-origin-runners-catalogs-and-transformers.md)).
