# Self-hosting

How to run a Shared Core of your own with Shared Spaces of your own. You need no game server and no account anywhere: galaxies connect to your node, and you decide which. [`GLOSSARY.md`](../GLOSSARY.md) defines the capitalized words.

## 1. Build it

```sh
cargo build --release --bin shared-core
install -m 755 target/release/shared-core ~/.local/bin/
```

`shared-core` is one binary without a database. It needs a machine that galaxies can reach, a clock that is synchronized, and, for galaxies on other machines, a name with a TLS certificate.

## 2. Make a Space

```sh
cp -R templates/space my-space && cd my-space
shared-core config check shared-core.toml
shared-core space try shared-core.toml camp --script try.txt
```

The first command reads every scene, module, script and asset pack, starts the scripts, and prints what visitors need. It exits with 1 if anything is wrong, and names all problems at once. The second plays the Space through with simulated visitors. Neither opens a port. The template warns of two things that you change on the way to players: it has no key yet, and its field is [made up](../templates/space/README.md#before-real-players-come).

From here on:

- [Describing a scene](scenes.md) is about the ground, buildings and objects. `shared-core scene catalogue` lists things to furnish it with.
- [Scripting a Shared Space](scripting.md) is about what happens there.
- [`templates/community-module`](../templates/community-module/README.md) is a script that others can use in their Spaces.
- [`examples`](../examples) has larger Spaces.

## 3. Choose who can connect

Every connection and every visit has a signed token. Which keys your node trusts decides who comes in.

**On your own**, each galaxy signs with a key that is bound to its name. Its team makes the pair with `shared-core keygen` and sends you the public half:

```toml
node_audience = "my-node"

[scoped_issuer_public_keys]
lowlight = ["<public key of lowlight>"]
emberwake = ["<public key of emberwake>"]
```

The same key signs a galaxy's adapter token and its visit tokens. `node_audience` ties both to your node, so nobody can use them at another one. The templates have a plain `issuer_public_keys`, which trusts one key for every galaxy. That is for trials on your own machine.

**With a Platform**, the Platform signs the visit tokens, lists your Spaces on its website and shows them on the terminals of its galaxies. Its operator gives you the keys and adds your node:

```toml
[scoped_issuer_public_keys]            # signs the adapters' tokens, from each galaxy
lowlight = ["<adapter key of lowlight>"]

[visit_issuers]                        # signs the visits, from the Platform
lowlight = ["<visit key for lowlight>"]

[platform]
url = "https://app.sharedgalaxies.org"
audience = "app.sharedgalaxies.org"
node_id = "my-node"
node_key_file = "node.key"
presence_key_file = "presence.key"
```

You make `node.key` with `shared-core keygen`, keep the private half in that file and send the public one. `presence.key` comes from the operator, over a channel that keeps it secret. [Connect a node](platform-runbook.md#connect-a-node) has both sides.

## 4. Let creators make Spaces

With `hosting.toml` of the template, players of a Platform can make Spaces out of your scenes and modules on its website, and your node runs them. Add its tables to `shared-core.toml` once this passes:

```sh
shared-core config check shared-core.toml --hosting hosting.toml
```

It runs each offered scene alone and with each module. `max_spaces` limits how many run at once, and those with nobody in them go to sleep. [Let creators make Shared Spaces](platform-runbook.md#let-creators-make-shared-spaces) explains the options that creators get.

## 5. Put it on the network

`shared-core` speaks plaintext WebSocket and listens on loopback only. For galaxies on other machines, put a TLS terminator in front of it. With Caddy:

```text
node.example.org {
    reverse_proxy 127.0.0.1:7700
}
```

Adapters then connect to `wss://node.example.org`. Leave `bind` on loopback. [Listening beyond loopback](mvp-runbook.md#listening-beyond-loopback) is for a terminator on another machine.

Run it as a user of its own. As a systemd service:

```ini
[Unit]
Description=Shared Core
After=network-online.target
Wants=network-online.target

[Service]
User=shared-core
WorkingDirectory=/srv/shared-core
ExecStartPre=/usr/local/bin/shared-core config check shared-core.toml
ExecStart=/usr/local/bin/shared-core serve --config shared-core.toml
Restart=on-failure
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true

[Install]
WantedBy=multi-user.target
```

## 6. Invite a galaxy

Send its team the address, the `node_audience`, the `space_id`s and what `config check` printed for them. They compare that with what their adapter supports, and connect as in [Joining as a galaxy](joining-as-a-galaxy.md). To see a visit without a galaxy, `shared-core space try` is enough. `cargo run -p sg-platform-demo` shows a whole network on one machine.

## 7. Look after it

- **Keys.** `chmod 600` for `node.key` and `presence.key`. Neither goes into version control. To replace a galaxy's key, list the old and the new one, restart, and take the old one out once the galaxy has changed over.
- **Changes** take effect with a restart, which sends everybody home. Run `config check` first: a node with a broken Space does not start.
- **State.** Nothing in a Space outlasts a restart, so there is nothing to back up but the folder with your configuration, scenes, scripts and keys.
- **The log** goes to standard output, below the address that the node listens on. `RUST_LOG` sets its level, which is `info` by default. What scripts print is in it. A script that fails is logged with its package and line, and the rest of the Space goes on.
- **Moderation.** `[[spaces.moderators]]` names characters who can mute and remove visitors. A galaxy whose key you take out can no longer connect.
- **Your promise to visitors.** Nothing they do on your node changes anything at home ([ADR-0009](adr/0009-visits-change-nothing-at-home.md)). Do not offer rewards that say otherwise.
