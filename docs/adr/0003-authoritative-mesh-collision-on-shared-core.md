---
status: accepted
---

# Full authoritative mesh collision on Shared Core

The Shared Core runs authoritative collision checks against scene geometry rather than acting as a trust-based spatial relay with simple bounding boxes. This prevents clients or buggy Origin Adapters from clipping through walls or floating, and establishes a real physical foundation for future gameplay.

## Considered Options

- **Lightweight spatial relay with bounds/speed checks (rejected):** Keeps Shared Core free of scene geometry files, but cannot prevent wall clipping inside interiors or support line-of-sight and physical gameplay later.
- **Full authoritative mesh collision (chosen):** Shared Core loads collision geometry (`.pob`/`.flr`/`.trn` or precompiled collision meshes) for each hosted Shared Space and validates movement against it.

## Consequences

- Shared Core needs a collision and portal-floor geometry loader/runtime for hosted Shared Spaces. [ADR-0012](0012-scenes-are-data.md) says where the shape of the outdoors comes from.
- Shared Core starts Platform-hosted as open software and stays self-hostable later so other operators can run private nodes with their own scene geometry.
