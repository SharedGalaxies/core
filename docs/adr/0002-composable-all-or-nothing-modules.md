---
status: superseded by ADR-0008
---

# Composable Capability and Content Modules with all-or-nothing admission

A Shared Space is composed of the base Shared Core plus zero or more independent Capability Modules (functional contracts like entertaining, mail, or extended appearance slots) and Content Modules (catalogs of items, terrains, creatures, or species). Admission is all-or-nothing: an Origin Adapter can join a Shared Space only if it supports every module declared by that space.

## Considered Options

- **Linear capability tiers (rejected):** Numbered tiers (Tier 0, Tier 1, Tier 2) force unrelated features into a single ladder, making it hard for two galaxies to share one narrow capability without implementing everything below it.
- **Required + optional graceful degradation per space (rejected):** Letting some Origin Adapters partially degrade features inside the same room creates a combinatorial matrix of mismatched player experiences and hard-to-test edge cases.
- **Composable modules, all-or-nothing admission (chosen):** Space creators pick the exact Capability Modules and Content Modules their space needs, targeting the highest common denominator of participating Origin Galaxies without managing partial-degradation matrices.

## Consequences

- Each Capability Module and Content Module must have a clean, versioned schema and clear boundaries so modules do not silently depend on one another.
- Space discovery must surface compatibility clearly so players only see (or clearly see why they cannot enter) spaces whose modules their Origin Galaxy supports.
- Cross-era spaces stay broad simply by declaring only the base core and universally shared modules; richer spaces opt into extra modules explicitly.
