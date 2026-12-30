# Origin Runner Protocol Design (Pre-Implementation RFC)

**Status:** Draft specification — settles open Origin Runner protocol and execution requirements on paper before engine-side implementation. `ADR-0014` remains `status: proposed` until the two-stage acceptance gates in §7 pass.

## Purpose & scope

Origin Runners execute an Origin Galaxy's real server logic inside a database-free, visit-local process behind Shared Core ([REQUIREMENTS.md](REQUIREMENTS.md) §§3–5). To support full multiplayer Spaces — including native range/AoE/line-of-sight mechanics, NPC encounters, concurrent multi-player fights over WAN links, and non-combat or 6-DOF spaceflight mechanics — the Runner protocol must specify:

1. Bounded spatial state, query coverage, and collision/LoS feasibility (§1).
2. Non-visitor shadows (NPCs, creatures, and targetable objects) with full materialization and lifecycle rules (§2).
3. One authoritative speculative batching state machine with conservative rollback, timer semantics, and measured throughput budgets (§3).
4. Mutual transport authentication, capability-admitted command allowlists, and worker resource bounds (§4).
5. Explicit payload budgets and compact encoding (§5).
6. Companion Tier 1 platform gaps tracked independently of Runners (§6).
7. Reproducible public acceptance gates before promoting `ADR-0014` (§7).

---

## 1. Spatial State, Query Coverage, and Line of Sight

### Problem
Streaming 10 Hz movement updates to WAN Runners wastes bandwidth and still lags behind the tick an action fires. Requiring Origin Runners to load custom Space `.trn`/`.pob`/`.flr` files breaks Scene independence (`ADR-0012`) and duplicates Shared Core's authoritative collision engine (`ADR-0003`).

### Contract

1. **Unified `SpatialState` representation:**
   ```rust
   pub struct SpatialState {
       /// 0 for outdoor world or space coordinates; nonzero cell id for interior cells.
       pub cell_id: u64,
       pub x: f32,
       pub y: f32,
       pub z: f32,
       /// Facing in radians (ground/interior).
       pub yaw_rad: f32,
       /// Optional full 3D orientation quaternion for 6-DOF flight scenes.
       pub orientation: Option<[f32; 4]>,
       /// Collision / targeting radius in meters.
       pub radius: f32,
       /// Vertical targeting/eye-height extent in meters.
       pub height: f32,
   }
   ```
   `SpatialState` lives in one canonical place: `Snapshot.spatial: Option<SpatialState>` on `ShadowPatch::Enter` (initial placement), and per-batch spatial snapshots on `InvokeBatch`.

2. **Explicit bounded spatial coverage (no silent "omitted = clear"):**
   Every `InvokeBatch` carries a `SpatialContext` sampled at the exact Shared Core dispatch tick (`collision_revision: u64`):
   - `subjects: Vec<IndexedSpatial>` — snapshot-local dense indices (`0..N`) mapping each included `Subject` to its authoritative `SpatialState`, covering every batch actor, every explicit target, and every runner-visible subject inside the computed union coverage region (actor positions, explicit target positions, and declared maximum ability/splash radius per call, e.g. actor-to-target range plus AoE splash radius).
   - `origins: Vec<QueryOrigin>` — explicit visibility/distance query origins needed by the batch, supporting both `Subject(idx)` and arbitrary world/cell points `Point { cell_id, x, y, z }` (for target-centered grenades, ground-targeted AoE, cones, or chained origin points).
   - `visibility: VisibilityMatrix` — compact bitset/run-length encoding over `(origin_idx, subject_idx)` pairs with **three explicit states**: `Clear`, `Blocked`, and `Uncomputed`.
   - **Fail-closed coverage rule:** If a native engine query requires an origin, point, or radius outside the batch's computed `SpatialContext` or encounters `Uncomputed` visibility, the Runner must **not** treat it as clear LoS. It returns either an explicit `needs_spatial_query` / `unsupported_spatial_query` result or rejects the call cleanly so Shared Core can retry with an expanded query or surface the capability gap.
   - **Distance semantics:** Capabilities declare whether each supported mechanic uses horizontal (2D) or full 3D distance (accounting for elevation and stacked interior floors) and whether 6-DOF `orientation` is required.

3. **Native spatial-index maintenance (mandatory Runner invariant):**
   Simply setting coordinates on a shadow object is insufficient when an engine's `getObjectsInRange` queries a spatial index (quadtree, sphere-tree, zone grid, or cell container). Runners must silently update zone membership, cell relationships, and spatial indexes from `SpatialContext` before executing a batch, and remove or quarantine any shadow omitted from `SpatialContext` so omitted shadows never participate using stale coordinates.

4. **Displacement as a batch boundary:**
   `Effect::Displaced { target: Subject, mode: Sweep | Teleport, cell_id: u64, x: f32, y: f32, z: f32, yaw_rad: Option<f32> }` moves an entity via knockback, pull, or warp.
   - Shared Core validates every proposed displacement against `.sgcol`/`.sgground` and expands its Space rollback snapshot (`sg-space`) to cover movement atomically alongside gameplay state.
   - **Batch boundary rule:** Any call proposing `Effect::Displaced` ends the valid speculative prefix for that batch; Shared Core validates and commits the movement, refreshes `SpatialContext`, and dispatches subsequent calls against the updated positions.

5. **Collision & 3D LoS feasibility spike (prerequisite):**
   `sg-collision` currently implements interior floor triangles, wall segments, portals, and horizontal movement sweeps — not general 3D line-of-sight raycasting. Before promising native LoS in Tier 2, a dedicated collision spike must prove LoS raycasting across walls, terrain ridges, stacked floors, portals, rotated buildings, and solid props, documenting exactly which geometry and dynamic door states are supported and disclosing any unsupported cases via capabilities.

---

## 2. Non-Visitor Shadows (NPCs, Creatures, Targetable Objects)

`Subject::Object(u64)` is already a wire-level subject, while `sg-script` currently emits Runner shadows only for visitors. This section defines full non-visitor shadow materialization and lifecycle.

### Contract

1. **Consistent `ShadowPatch::Enter` schema:**
   ```rust
   pub enum SubjectKind {
       Visitor,
       Npc,
       Object,
   }
   ```
   - Valid combinations: `Subject::Visitor(_)` pairs only with `SubjectKind::Visitor` (`home: Some(origin_id)`); `Subject::Object(_)` pairs with `SubjectKind::Npc` or `SubjectKind::Object` (`home: Option<String>` — `Some(origin_id)` for origin-native creatures/objects, `None` for Space-authored neutral entities).
   - `ShadowPatch::Enter { subject, kind, name, home, snapshot: Option<Snapshot> }` uses `Snapshot.spatial` for initial placement and `Snapshot.native` for structured engine metadata.
   - Visitor-only effects (`Effect::WindowOpened`, `Effect::WindowClosed`, `Effect::Message`) are refused if targeting `Subject::Object(_)`.

2. **Native materialization & input transformation:**
   - Space-authored neutral NPCs cannot enter an Origin Runner with empty metadata and silently receive fabricated engine defaults. `sg-script` adds an explicit NPC/object input-Transformer registration path (`space.transform_entity` / input projection) so each Origin maps neutral Space entities to valid catalog-declared templates, combat attributes, faction, attackability/PvP flags, level, and species before `ShadowPatch::Enter`.
   - If an Origin cannot materialize an NPC with the required combat/interaction capabilities, the Runner rejects materialization explicitly and Shared Core discloses the gap instead of inventing defaults.

3. **Ownership & lifecycle rules:**
   - **AI, movement, and threat ownership:** Shared Core and Space scripts own NPC spawning, movement, waypoint/AI decisions, and respawn scheduling. When a Space invokes an Origin command on behalf of an NPC (`actor: Subject::Object(id)`), the Runner evaluates that command natively; any Origin-side aggro/defender/combat state maintained privately in the Runner is visit-local and governed by §3 rollback/resync rules.
   - **Incapacitation, death, and recovery:** Shared Core is authoritative for entity lifecycle state (`Alive`, `Incapacitated`, `Dead`, `Despawned`). Native combat effects that reduce an NPC's HAM/health to 0 propose the attribute delta and state transition; Shared Core commits the transition and drives despawn/respawn timers.
   - **Corpses & loot:** Visit-local only (never mutating Home inventories or economies). Native death triggers that attempt persistent loot generation or Home persistence remain structurally isolated (zero DB FDs, no item transfer across `sg-proto`).
   - **Stable identity:** Entity IDs (`Subject::Object(id)`) are monotonically allocated per Space session and never reused after despawn, preventing stale timers or queued calls from hitting a newly spawned entity.
   - **Reconnect & reconciliation:** `SyncShadow { resync: true }` restores all active runner-visible `Subject::Object` shadows (including current attributes, buffs, states, and spatial state) alongside visitors.

---

## 3. Authoritative Speculative Batching, State Machine & Timers

### Why single-transaction execution fails at scale
With at most one open transaction per galaxy per Space, two WAN round-trips at 50 ms RTT plus engine execution cap an entire galaxy in a Space to ~9–16 actions/sec — insufficient for multiplayer skirmishes or raids.

### Single authoritative commit model (`Direct` deferred)
Shared Core remains the **sole authoritative commit point** for all gameplay effects, clamps, displacements, and rejections. An unmediated Runner-side `Direct` commit mode is **not** included in the initial contract because Shared Core performs clamping, subject validation, world-change checks, and collision validation on commit (and `sg-gateway` already delivers client updates before waiting for `CommitAck`, keeping visible latency near ~1 RTT while preserving the acknowledgment barrier between batches). Revisit a strictly scoped fast path only if measured end-to-end benchmarks prove speculative batching insufficient.

### Speculative batching with conservative ordered-prefix invalidation

1. **Coalescing & dispatch (`InvokeBatch`):**
   - When no batch is in flight for an Origin, the first arriving call dispatches immediately (zero added coalescing latency).
   - Calls arriving while a batch is in flight (or within an optional short tick window `batch_window_ms`) coalesce into the next `InvokeBatch` up to `max_batch_calls` (bounded by §5 payload budgets).
   - `InvokeBatch` carries: `batch_id: u64`, `revision: u64`, `spatial: SpatialContext`, and ordered `calls: Vec<BatchCall>` (each with unique `call_id: u64`, `actor: Subject`, `call: Call`, and `deadline_ms: u64`).
   - **Sampling instant:** All calls in one `InvokeBatch` are evaluated against the single authoritative `SpatialContext` sampled at batch dispatch time (not stale per-keystroke positions).

2. **Conservative ordered-prefix rollback (exact private-state safety):**
   Externally visible effect targets cannot capture hidden engine-internal dependencies (group buffs, shared cooldowns, `scriptVar` mutations, RNG state, incapacitation thresholds, or pending timers). Therefore:
   - The Runner executes calls `0..k` sequentially, taking a recoverable CoW checkpoint before each call `i`, and returns `ProposedBatch { batch_id, results: Vec<ProposedCall> }` in the same order.
   - Shared Core processes `results` in order `0, 1, ..., k-1`:
     - If call `i` is **accepted unchanged** (and contains no `Effect::Displaced` boundary), Shared Core advances to `i + 1`.
     - At the **first call `i`** that is **aborted**, **materially modified** by Luau/Transformers/Shared Core clamping, or proposes a **displacement boundary**, Shared Core marks all subsequent calls `i+1..k` in the batch as `Invalidated` (do **not** invoke their Luau callbacks yet), includes the exact decision vector in `CommitBatch { batch_id, epoch, decisions }`, and automatically requeues `i+1..k` (preserving order and checking per-call deadlines/retry caps) for the next batch against fresh post-commit state.
     - For a materially modified call `i`, the Runner applies only explicitly supported partial edits (proving exact private-state reconciliation, including cooldowns, timers, RNG, and combat state) and rejects unsupported partial edits cleanly so Shared Core aborts `i` rather than drifting.
   - **Starvation & fairness bounds:** Each call has a bounded retry count (e.g., max 2 invalidation retries) and deadline (`deadline_ms`); expired calls fail cleanly with a timeout/conflict notice. Fair per-actor queueing (bounded per visitor, plus reserved fair slots for NPCs and `Call::Timers`) prevents one spammer from starving other players or scheduled timers.

3. **Normative state machine & disconnect recovery:**
   - **States per Origin session:** `Handshaking` → `Idle` → `AwaitingProposal(batch_id)` → `AwaitingCommitAck(batch_id, committed_epoch)` → `Idle` (or `Resyncing` on reconnect).
   - **Epoch advancement:**
     - Incoming `SyncShadow` increments `epoch` by 1 only while `Idle` (queued while a batch is open, preserving strict linear order with joins, departures, and cross-Runner projections).
     - `CommitBatch` advances `epoch` by 1 if at least one call commits; an all-aborted batch does **not** advance `epoch` (Runner rolls back to pre-batch checkpoint and acknowledges with `CommitBatchAck`).
   - **Duplicates & stale frames:** Duplicate `InvokeBatch`/`CommitBatch` with an already-completed `batch_id` are idempotently ignored/re-acked or treated as protocol errors per strict sequence checks; stale proposals for superseded epochs are rejected.
   - **Disconnect recovery & private state honesty:**
     - Disconnect during `AwaitingProposal`: Shared Core has not committed; pending calls fail or requeue cleanly, and reconnect runs `SyncShadow { resync: true }`.
     - Disconnect during `AwaitingCommitAck`: Shared Core already committed; reconnect runs `SyncShadow { resync: true }` with the post-commit authoritative state.
     - **Private state disclosure:** Because `resync: true` rebuilds shadows from Shared Core's authoritative snapshot, purely engine-private state not reflected in `Snapshot` (such as internal `scriptVar` caches, unexposed cooldowns, or Runner-local aggro tables) is lost on Runner crash/restart. Spaces receive a `runner.reconciled` event so scripts can reset or disclose the interruption rather than silently assuming continuous private state.

4. **Authoritative timer semantics:**
   - **Clock & anchor:** `next_timer_ms` is a relative duration from the Runner's authoritative visit clock anchored when the Runner finishes applying `CommitBatch` (or `SyncShadow`). Speculative `ProposedBatch.next_timer_ms` is advisory only; **`CommitBatchAck.next_timer_ms` is the sole authoritative wakeup deadline** and reports the earliest remaining committed timer across all shadows (including private callbacks and timers affected by `SyncShadow`).
   - **Ordering & spatial context:** Due timers dispatch via `Call::Timers {}` inside the same fair batch scheduler with a fresh `SpatialContext`, so overdue timers execute cleanly in order alongside player actions and can trigger spatial effects (e.g., delayed bombs or DoT ticks).
   - **Departed initiator:** Timers attached to a surviving `Subject::Object` (NPC) or another visitor continue executing after the initiating visitor departs; timers owned solely by a departed visitor cancel cleanly on `ShadowPatch::Leave`.

5. **Throughput & existing budget constraints (no unmeasured promises):**
   - Throughput under speculative batching depends heavily on edit frequency (a Transformer that mutates every attack triggers prefix invalidation and degrades toward serialized latency) and on existing Shared Core script limits: **`sg-script`'s default package budget is 100 effects/sec** (`crates/sg-script/src/limits.rs`), charging both each invocation and each committed effect (~33 actions/sec per package at 2 effects/action before network or engine time).
   - Implementation must review package effect budgets for high-player-count Spaces and publish **measured** end-to-end throughput, queue time, p50/p95/p99 latency, invalidation/retry rates, CoW fork cost, CPU, and RSS under realistic 64-player mixed-AoE load rather than relying on estimates.

---

## 4. Transport Security, Strict Allowlists & Resource Bounds

Home persistence isolation remains a structural engine invariant (database-free Runner with zero DB credentials or FDs), independent of transport security or command eligibility. On top of that boundary:

1. **Mandatory built-in mTLS:**
   - All non-loopback `sg-gateway` ↔ Runner connections require **TLS 1.3 mutual authentication**: `sg-gateway` pins the Origin Runner's public key/CA, and the Runner pins authorized Node client certificates so unauthorized Nodes cannot connect to a private Runner.
   - Plaintext TCP is rejected unless bound strictly to loopback (`127.0.0.1` / `::1`) with explicit dev/CI opt-in.

2. **Capability-admitted Origin allowlist (no arbitrary reflection):**
   - Arbitrary class/method/signature invocation (`script_call`) is prohibited in production Runners.
   - Every invokable command must appear in the pinned Origin Catalog **and** be explicitly marked `invokable: true` by the Origin's local Runner policy; the exported policy digest is part of handshake/capability admission so Spaces know honestly what an Origin allows.
   - `Call::Command` and any opt-in `Call::Custom` hooks enforce typed argument schemas validated before dispatch. `Call::Custom` defaults to empty/denied (`allow_custom_calls = []`).
   - `Call::MenuSelect` and `Call::SuiReply` enforce strict session-scoped lifecycle rules: only active window/menu IDs issued by that Runner for that specific visitor may be answered, and single-use prompts are consumed on first valid reply or invalidated on window close / visitor leave.

3. **Worker resource accounting & overrun recovery:**
   - Runners enforce bounded per-call CPU/wall-clock limits, per-batch aggregate limits, max shadow count (e.g., default 256 non-visitor objects per Space), max concurrent CoW children, and RSS ceilings.
   - On overrun, the Runner kills the speculative child cleanly, reports a structured timeout/overrun error for that call without corrupting parent state, and keeps the session recoverable (or terminates cleanly for `resync` if the session itself exceeds budget).

---

## 5. Payload Budgets & Compact Encoding

The wire framing limit is 1 MiB per NDJSON message (`MAX_MESSAGE_BYTES`). At 64 visitors + 256 NPCs, naive dense `(Subject, Subject)` pair lists with 20-digit IDs exceed 1 MiB before calls or effects are included.

- **Compact indexing:** `SpatialContext` assigns dense `u16` snapshot-local indices (`0..N`) once per batch; `VisibilityMatrix` uses bitsets/run-length encoding keyed by `(origin_idx, subject_idx)` with explicit coverage bounds.
- **Aggregate limits:** Protocol and session config enforce explicit bounds on `max_batch_calls`, `max_spatial_subjects`, `max_effects_per_call`, `max_effects_per_batch`, and serialized request/response/decision bytes.
- **Over-limit behavior:** If a pending batch would exceed message or spatial limits, Shared Core partitions the calls across multiple smaller batches (or refuses an individual oversized call with an explicit error) — never silently dropping spatial candidates or partially committing an action.

---

## 6. Companion Tier 1 Platform Gaps (Independent of Runners)

Tracked separately from Tier 2 so Tier 1 server onboarding improves immediately without waiting on Runner protocol changes:

1. **Luau `space.notify_origin(visitor, event_name, facts)`:** Expose `sg-space`'s existing allowlisted, factual-only, budgeted `Space::notify_origin` API to Luau scripts, with tests proving factual payload enforcement and leaving every Home reaction strictly to independent Origin policy.
2. **Persistent Space moderation & bounded Space-local state:** Persist Space bans (and optional Space-local state such as leaderboards) across Node restarts and idle Space sleep (with SQLite as the primary candidate storage backend pending lifecycle/ownership spec), verified by restart and idle-sleep persistence tests plus Space-scoped moderation checks.
3. **64-player single-Space load benchmark:** Add and publish a real 64-visitor single-Space load test measuring O(N²) spatial broadcast, movement validation, chat throughput, CPU, and memory.
4. **Reproducible Layer 1 Home-handoff kill-and-DB-diff test:** Publish repeatable open-source Core3 instructions that `SIGKILL` each process mid-visit and diff the visitor's database rows against an idle control character.

---

## 7. Two-Stage Acceptance Gates for `ADR-0014`

`ADR-0014` stays `status: proposed` until both gates pass in order.

### Gate A — Reproducible native fight (public evaluator bar)
Anyone can clone and run the proof using **public, pinned code** with zero private server dependencies:
- Public pinned open-source `swgemu/Core3` source, Runner changes, build dependencies, catalog generation, fixtures, and a shipped Runner-backed example Space (`examples/runner-skirmish/` in `SharedGalaxies/core` and `SharedGalaxies/space-templates`).
- An automated test that executes the **real Core3 Runner binary** and **fails if the binary is unavailable** (reference-worker unit tests do not satisfy Gate A).
- A genuine network connection between `sg-gateway` and the Runner across separate processes/hosts with measured RTT (plus controlled 50 ms WAN latency simulation for repeatability).
- Same-era native **area-of-effect (AoE)** attack hitting both a visitor and an NPC (`Subject::Object`, `kind: Npc`) while excluding both an **in-range LoS-blocked control** and an **out-of-range control** using Shared Core's authoritative collision/LoS data.
- **NPC retaliation** (NPC invoking a real native command as `actor: Subject::Object`), Luau-edited and Luau-cancelled effects verifying exact conservative prefix invalidation and post-state consistency, measured concurrent multi-actor throughput/latency/CoW costs, strict allowlist/mTLS enforcement, and published zero-DB-FD / Home-isolation evidence.

### Gate B — `ADR-0014` promotion to `accepted`
Extends Gate A with:
- Real game clients (`SwgClient` / `SWGEmu` 14.1) connected through real Layer 1 Home handoffs across independent Origin Galaxies.
- Cross-engine modification via Origin Catalogs and Transformers, non-combat mechanics (SUI/radial/buff/crafting or 6-DOF flight), private-state continuity and reconciliation tests, capability-aware client presentation, and upstream maintenance cost measurements.
- Preserves the [REQUIREMENTS.md §7](REQUIREMENTS.md) stop rule if complexity or upstream maintenance burden fails to justify the architecture.
