# Joining as a galaxy

How the team of an existing server connects it to Shared Galaxies, from the first look at the sources to an entry on a Platform. [`GLOSSARY.md`](../GLOSSARY.md) defines the capitalized words.

A galaxy that joins keeps everything it has: its accounts, characters, rules and saves. Its players leave for a Shared Space, play there without changing anything that is saved, and come back to where they stood.

## 1. Know what works today

An Origin Adapter translates between the galaxy and a Shared Core. It belongs to the galaxy ([ADR-0001](adr/0001-origin-hosted-adapters.md)).

| You want to | Use | State |
| --- | --- | --- |
| Try Shared Spaces with your client in a lab | The Edge adapter, which speaks the client's own protocol without a game server | Works for SWG Restoration and SWG Source |
| Let players link their characters | [Link Codes](platform-runbook.md#76-link-codes). A game server that can send a web request is enough | Works for every engine |
| Send players of a live server into Shared Spaces | A thin handoff of their session at home, with your real code in database-free Origin Runners | See [ADR-0014](adr/0014-origin-runners-catalogs-and-transformers.md) |

## 2. See what your server needs

For a server of the SWG Source lineage, make a profile of its sources and those of its client:

```sh
python3 tools/sg-profile/sg_profile.py extract \
  --server ../swg-main --client ../client-tools --out profile.json
```

Extract the files of your game client from its `.tre` archives into folders, and list them:

```sh
shared-core scene client-files <client folders> --out client-files.json
```

Then ask for the report. `--client-table` and `--server-table` are optional: they are the `misc/object_template_crc_string_table.iff` of the client and of the server.

```sh
python3 tools/sg-profile/sg_profile.py needs profile.json --galaxy yourgalaxy \
  --client-files client-files.json \
  --client-table client/misc/object_template_crc_string_table.iff \
  --server-table server/misc/object_template_crc_string_table.iff
```

For Core3, add `--engine core3` and leave out the profile, because `extract` does not read its sources. The rest of the report is the same.

| Level | Meaning |
| --- | --- |
| `BLOCKER` | Nobody can enter, or visitors look wrong to your players, until this is fixed |
| `GAP` | Some Shared Spaces stay closed to your players, or some things are not shown to them |
| `CHECK` | The tool cannot see it. Somebody has to look |
| `READY` | Done |

The usual blockers, and what to do:

- **A capability**, first of all `sg.shared.capability.spatial.v1`. The report says what an adapter has to do for it. Once yours does, add `--supports <id>` to the report.
- **Server and client disagree** about a layout. Your own players' clients misread that message today, whether or not you join.
- **Templates of `sg.shared.assets.classic_base.v1` are missing.** These are the species that visitors have and the classic cantina. Restore them in the client.
- **A checksum means another template to the client than to the server.** Servers send the checksum of a template's path, and clients look it up in their own table. Build both tables from one list.

`--fail-on-blocker` exits with 1, for a build server. After an update of your server, `--proven old-profile.json` lists what has changed since the adapter last worked.

## 3. Visit a node of your own

1. **Make a key pair for your galaxy.** This prints a `public_key` and a `private_key`:

   ```sh
   shared-core keygen
   ```

   Save the value of `private_key`, without its name, as the only text in a file `adapter.key`. Only you may read that file, and it stays out of the repository.
2. **Run a node.** [Self-hosting](self-hosting.md) shows how to start [`templates/space`](../templates/space/README.md). Put the value of `public_key` into its `shared-core.toml` before you start it. The field of that template is made up for simulated visitors, so [replace it with a place that your client has](../templates/space/README.md#before-real-players-come). The classic cantina is the quickest.
3. **Mint the tokens.** The private key signs one for the adapter and, on your own node, one for each visit:

   ```sh
   shared-core mint-adapter-token --private-key-file adapter.key --origin yourgalaxy
   shared-core mint-token --private-key-file adapter.key --origin yourgalaxy \
     --character <character id> --space <space id>
   ```

   A node with a `node_audience` takes only tokens that name it with `--audience`.
4. **Start an Edge adapter.** It is a library. [`edge.rs`](../crates/sg-cli/tests/support/edge.rs) is a complete one for clients of SWG Source, which the tests run against real nodes. `SwgSourceEdgeAdapter` and `EdgeAdapter` serve one client version each. For another, `sg_profile.py check-rust` says where the codecs differ ([Wire protocol audit](wire-protocol-audit.md)).
5. **Enter.** The player stands in the Space, walks, speaks, and comes home. Stop the node during a visit: the player must be home at once.

The Edge adapter is for a lab, on accounts and characters made for it.

## 4. Change nothing at home

A visit changes nothing that is saved ([ADR-0009](adr/0009-visits-change-nothing-at-home.md)). This is the condition for real players.

- **The saved character takes no part.** Whatever a galaxy runs for a visitor, it runs where nothing can reach its database.
- **Nothing crosses**, in either direction: no item, credits, experience or progress.
- **The way home always works.** The player returns to where they stood after leaving, after a lost connection, and after any process was stopped.

To prove it, use a database made for the test, with a visitor and an idle control who only enters and leaves. Save, visit, try everything that writes, and stop each process in the middle of it. Restart, force a save, and compare: the visitor's rows differ from before no more than those of the control.

## 5. Add capabilities

Take on what the Spaces that your players want ask for. `shared-core config check` prints that for each Space. The report from step 2 has them in a good order.

| Capability | Your players get | In an Edge adapter |
| --- | --- | --- |
| `sg.shared.capability.scene.v1` | Objects, sounds, effects. Most scripts need it | `with_handler` |
| `sg.shared.capability.world.v1` | Scenes with a world of their own | `with_handler`, and the list of client files in `with_installed` |
| `sg.server.capability.events.v1` | Scripts that react to what happens to them | `with_handler`, and `EdgeAdapter::pass_on` |
| `sg.server.capability.double_hooks.v1` | Their galaxy's own commands and tables, where a Space lets them | `with_handler`, and `EdgeConfig::commands` |
| `sg.shared.capability.gameplay_display.v1` | Bars, buffs, floating numbers | `with_handler` |
| `sg.shared.capability.flight.v1` | Ships | `with_handler`, and `EntryAdmission::ship` |

`with_handler` and `with_installed` belong to `AdapterClientConfig`. [What an Origin Galaxy does](scripting.md#what-an-origin-galaxy-does) has the details.

Declare a capability only once its test passes. Players are admitted by what you declare, so a wrong claim strands them in a Space that their client cannot show.

## 6. Register with a Platform

A Platform lists galaxies and Spaces, signs visit tokens and serves [the terminals in your world](platform-runbook.md#75-terminals-in-game). You need no Platform to visit a single node.

1. **Make three key pairs** with `shared-core keygen`: for the adapter, for history, and for asset packs if you publish any. The private halves never leave your galaxy.
2. **Fill in [the entry for a galaxy](platform-runbook.md#a-galaxy)** and send it to the operator over a channel that both of you trust. It has public keys only. The `galaxy_id` can never change.
3. **Mint a token for the Platform**, and give it to your adapter with the address:

   ```sh
   shared-core mint-adapter-token --private-key-file adapter.key \
     --origin yourgalaxy --audience app.sharedgalaxies.org --ttl-secs 2592000
   ```

   The Shared Core needs a token of its own, with the audience of its node. Renew both before they run out.
4. **Decide which Spaces your players may enter.** By default they may enter none that you have not allowed. [The adapter token](platform-runbook.md#74-the-adapter-token) has the requests for that, and what you still lack for each Space.
5. **Let players link their characters**, if you like. All it takes is a place in the game to enter a [Link Code](platform-runbook.md#76-link-codes), which your server passes on with the token from step 3. If you have a website with a login, it can [offer the same](platform-runbook.md#71-consent-the-authorize-and-token-endpoints), now or later. Visits work without either.

## 7. Before you invite players

- [ ] The needs report has no `BLOCKER`, and somebody went through each `CHECK`.
- [ ] The proof in [step 4](#4-change-nothing-at-home) passes on a database made for it.
- [ ] A player with your real client enters, sees a visitor from another galaxy dressed as they are, and speaks with them.
- [ ] That player comes home to where they stood: after leaving, after a lost connection, and after the adapter and the node were each stopped.
- [ ] Private keys and tokens are readable by their owner alone and in no repository.
- [ ] The adapter's log is watched, and somebody knows how to switch the terminals off.
