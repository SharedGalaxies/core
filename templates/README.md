# Templates

Starting points that run as they are. Copy a folder out of the repository and change it there.

| Folder | For |
| --- | --- |
| [`space`](space/README.md) | A Shared Space: a scene outdoors with a hut, objects and a game, and a node to host it |
| [`community-module`](community-module/README.md) | A Script Module that any Space can use, published by a creator |

`shared-core` checks and tries both of them without a network, a game client or a galaxy:

```sh
shared-core config check shared-core.toml
shared-core space try shared-core.toml <space-id> --script try.txt
```

`cargo build --release --bin shared-core` builds it. [Self-hosting](../docs/self-hosting.md) has the whole way from here to players. A galaxy that wants to connect its server starts with [Joining as a galaxy](../docs/joining-as-a-galaxy.md).
