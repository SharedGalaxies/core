# Shared Galaxies — Core

Core runtime, protocol, scripting engine, platform directory, and tooling for [Shared Galaxies](https://sharedgalaxies.org) — a federated platform that lets independently run Star Wars Galaxies servers (**Origin Galaxies**) share live spaces, communities, and portable identity without merging worlds, economies, or logins.

Developer documentation lives at **[docs.sharedgalaxies.org](https://docs.sharedgalaxies.org)** ([`SharedGalaxies/docs`](https://github.com/SharedGalaxies/docs)). Starter Space and Script Module templates live in [`SharedGalaxies/space-templates`](https://github.com/SharedGalaxies/space-templates).

## Workspace layout

| Crate / tool | Role |
| --- | --- |
| `crates/sg-proto` | Canonical Protobuf wire protocol (`sg-proto` v1) between Origin Adapters and Shared Core |
| `crates/sg-modules` | Capability, Script Module, and Asset Pack naming, dependency resolution, and admission |
| `crates/sg-assets` | Asset Pack manifests, integrity verification, and client streaming helpers |
| `crates/sg-collision` | Interior `.pob`/`.flr` collision compiler (`.sgcol`) and authoritative movement validation |
| `crates/sg-runner` | Origin Runner protocol, typed Origin Catalog snapshots, and speculative execution session state |
| `crates/sg-script` | Sandboxed Luau runtime, budgeted execution, Origin Runner bridge, and Transformers |
| `crates/sg-space` | Shared Space simulation: scenes, visitors, spatial interest, flight, SUI, and capability-aware presentation |
| `crates/sg-gateway` | WebSocket gateway connecting Origin Adapters and Origin Runners to hosted Shared Spaces |
| `crates/sg-cli` | `shared-core` CLI for hosting Spaces, validating configs/scenes, building asset packs, and offline simulation |
| `crates/sg-adapter-common` | Shared SOE UDP v2 codec, client catalog definitions, and adapter runtime utilities |
| `crates/sg-adapter-restoration` | SWG Restoration Origin Adapter dialect and asset-streaming support |
| `crates/sg-adapter-swg-source` | SWG Source Origin Adapter dialect |
| `crates/sg-platform-api` | Shared HTTP/Ed25519 types and client for talking to the Platform service |
| `crates/sg-platform` | Federated Platform service (Platform Accounts, Passports, Communities, Holonet, Space directory) |
| `crates/sg-mock-origin` | Mock Origin Galaxy server for local integration tests and demos |
| `crates/sg-platform-demo` | Local end-to-end demo binary for the Platform web app |
| `tools/sg-profile` | Python CLI for extracting Galaxy Profiles, checking wire drift, and reporting integration readiness |

## Quickstart

Requires Rust (stable, 2021 edition).

```sh
# Build the CLI and run the workspace test suite
cargo build --bin shared-core
cargo test --workspace
```

Try a Shared Space offline with simulated visitors (no live game server required):

```sh
shared-core config check templates/space/shared-core.toml --hosting templates/space/hosting.toml
shared-core space try templates/space/shared-core.toml camp --script templates/space/try.txt --seed 42
```

Run the local Platform web demo:

```sh
cargo run -p sg-platform-demo
```

Run the `sg-profile` test suite (Python 3.9+, stdlib only):

```sh
python3 -m unittest discover -s tools/sg-profile -v
```

## Documentation

| Topic | Start here |
| --- | --- |
| Requirements & invariants | [Requirements](docs/REQUIREMENTS.md), [Architecture](docs/architecture.md), [Runner Protocol RFC](docs/runner-protocol-design.md), [Glossary](GLOSSARY.md), [ADRs](docs/adr/) |
| Connecting an Origin Galaxy | [Joining as a galaxy](docs/joining-as-a-galaxy.md) and [Wire protocol audit](docs/wire-protocol-audit.md) |
| Hosting Shared Spaces | [Self-hosting](docs/self-hosting.md) and [MVP runbook](docs/mvp-runbook.md) |
| Building Scenes & Asset Packs | [Describing a scene](docs/scenes.md) and [Asset packs](docs/asset-packs.md) |
| Writing Luau scripts & modules | [Scripting a Shared Space](docs/scripting.md) and [`examples/`](examples/) |
| Operating the Platform | [Platform runbook](docs/platform-runbook.md) |
| Founding or forking a galaxy | [Founding and forking a galaxy](docs/founding-and-forking-a-galaxy.md) |

## License

Licensed under the [MIT License](LICENSE).

Shared Galaxies is a free, non-commercial fan project. It is not affiliated with, endorsed by, or sponsored by Lucasfilm Ltd., The Walt Disney Company, or Daybreak Game Company.
