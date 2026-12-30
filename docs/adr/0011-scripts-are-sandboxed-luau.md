---
status: accepted
---

# Scripts are sandboxed Luau beside their Space

A Shared Space runs its scripts in Luau, on a thread of their own next to the Space. Scripts learn what happens through named events with data and act on the Space through a small set of functions. What a visitor is about to do can be put to scripts as a question first. A Space whose scripts want to decide the same question does not start until its creator has settled who is asked and in which order.

## Considered Options

- **Compiled modules inside the Shared Core (rejected):** each new idea would need a rebuild, and a fault would take every Space with it.
- **WebAssembly (rejected):** its isolation is as good, but creators would need a toolchain for each language and a binding for each call. Nothing prevents adding it later behind the same host functions.
- **Stock Lua or LuaJIT (rejected):** neither was made to run code from strangers. Stopping an endless loop and bounding memory would be up to us.
- **A process for each Space (rejected for now):** it isolates best and costs the most to run, deploy and talk to. The engine does no networking, so it can move there if a fault in Luau itself ever makes that necessary.
- **Luau in the Shared Core, one thread per Space and one state per package (chosen):** it is made for untrusted scripts and close to the Lua that emulator scripters know.

## Consequences

- An event is a name and data. The Shared Core gives no meaning to events that a galaxy passes on (`galaxy/<name>`) or that packages send each other (`<package>/<name>`), so new ones need no change to it.
- Every call has a limit on CPU time, and every package has limits on memory, on its share of a CPU and on how much it does to the Space. A package that keeps using more is stopped for good, and the others go on.
- The Shared Core never waits for scripts except for a decision, and for that at most a quarter of a second. After that the visitor's action goes ahead, so a rule that has to hold whatever happens belongs in the Shared Core or at home, not in a script.
- Several packages never decide by chance. Whoever comes first in the creator's order can answer or pass the question on.
- What scripts show travels as `sg.shared.capability.scene.v1`, and what galaxies pass on as `sg.server.capability.events.v1`. Both are capabilities like any other ([ADR-0008](0008-spaces-state-requirements.md)). A Space requires `sg.shared.capability.scene.v1` when one of its scripts imports it.
- Scripts change nothing at home ([ADR-0009](0009-visits-change-nothing-at-home.md)). They learn of what happens there only after it did.
