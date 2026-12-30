---
status: accepted
---

# Visits change nothing at home directly

Nothing that happens inside a Shared Space ever directly mutates anything on an Origin Galaxy. Items and credits never move between galaxies, and a visit never causes death, decay, used-up stacks, permanent objvar edits, or any other lasting change to a character or its items. Each Origin Galaxy prevents lasting changes at the source before they occur, rather than undoing them after the visit.

A Space may emit read-only event or completion notifications back to an Origin Galaxy (carrying only factual Space event data—never items, credits, or home-write commands). Whether an Origin Galaxy ignores those events or reacts to them locally for its own players is entirely up to that Origin Galaxy.

## Considered Options

- **Allow Spaces to mutate or command home state (rejected):** breaks galaxy independence and creates cross-galaxy exploits.
- **Undo changes when the visit ends (rejected):** a crash, disconnect, or missed code path leaves permanent corruption at home.
- **Forbid even read-only event notifications to Origins (rejected):** prevents an Origin Galaxy from choosing on its own authority to celebrate or log its own players' participation in Space events.
- **Prevent all direct home writes at the source; allow read-only Origin event hooks (chosen).**

## Consequences

- Inside a visit, there is zero death, decay, stack reduction, permanent objvar change, trade, loot, or penalty at home—enforced architecturally and verified by automated tests across every engine.
- Scores and visit state live inside the Space or on the Platform.
- Any Origin reaction to a read-only Space event happens strictly inside the Origin's own local code and policy, never via Space-carried value.
