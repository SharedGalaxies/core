# Shared Galaxies Platform Runbook

This runbook covers the Platform (`sg-platform`): trying it on one machine, setting it up for real galaxies, looking after it, and what an Origin Galaxy implements to take part. Running a `shared-core` is covered in the [MVP runbook](mvp-runbook.md).

All `cargo` commands work with `--offline` once the workspace dependencies are cached.

## 1. Try it: the demo

```sh
cargo run -p sg-platform-demo
```

It starts four mock Origin Galaxies, the Platform and a Shared Core with the classic cantina, all on loopback. When everything is ready it prints:

```text
  Web app       http://localhost:<port>
  Sign in       as Mirren, with Discord
  Or by email   mirren@example.org, or any other address for a new Passport. The mail appears here.
  Terminals     http://127.0.0.1:<port>/game/terminal (Lowlight)
                http://127.0.0.1:<port>/game/terminal (Northstar)
```

Add a port to choose one: `cargo run -p sg-platform-demo -- 8765`. Then:

1. Sign in on **Passport** with Discord. The page that opens is a mock: continue as Mirren. Hide or show Shade. **As others see it** shows the public side.
2. Choose **Link in game with a code** for Northstar, which has no website. Open its terminal from the list above in another tab, choose a character and type the code. The Passport page notices it by itself, and the character arrives hidden.
3. Choose **Link on the galaxy's website** for Emberwake. Its mock page asks which player you are: choose `guest`, tick a character and allow it.
4. Unlink a character, link them again either way, and see their history and visibility come back.
5. Add a passkey or an email address under **How you sign in**, and remove Discord.
6. Sign out, and choose Emberwake to sign in as `guest`: a new Passport starts with the characters you tick. If they were on Mirren's Passport, they move, and Mirren's page says so.
7. Follow a tag under **Choose** on the **Holonet**.
8. Press **Tell me next time** beside a room on **Spaces**, and watch the number of visitors in the cantina, who come and go.

Every page says "Demo data", because the audience of its Platform is `demo.localhost`. No Platform that people can reach may use that audience.

Ctrl-C stops everything and deletes the temporary directory with its database and keys. The mock galaxies let anyone on the machine sign in as any player, so the demo serves loopback only. The Platform is at `localhost`, since browsers accept passkeys only for a name, and the mocks are at `127.0.0.1`. Browsers ignore ports when they send cookies, so the two names keep the Platform's cookies away from the mock pages. Mail is printed and never leaves the machine.

The milestone's end-to-end proof runs on the same network:

```sh
cargo test -p sg-platform-demo --test milestone_e2e
```

## 2. Configure

The operator admits galaxies, nodes and Shared Spaces one at a time in `platform.toml`. Relative paths start at the file's directory, and unknown fields are refused. [`tests/support/platform.toml`](../crates/sg-platform/tests/support/platform.toml) is a complete example.

The public Platform is at `https://app.sharedgalaxies.org`, which is what the examples here say. Another Platform puts its own name everywhere instead.

```toml
bind = "127.0.0.1:7800"
public_url = "https://app.sharedgalaxies.org"
database = "platform.sqlite"
audience = "app.sharedgalaxies.org"
visit_key_dir = "visit-keys"
admin_token_file = "admin.token"
```

| Setting | Meaning |
| --- | --- |
| `bind` | Where the Platform listens. It speaks plaintext HTTP, so beyond loopback it also needs `allow_non_loopback_plaintext = true`. Set that only if a TLS terminator is the one thing that can reach the address. |
| `public_url` | What browsers show, without a trailing slash. It must be `https`, except on loopback. Every change a browser asks for must come from this origin. Passkeys belong to its host name: after a move to another one, none of them works. |
| `audience` | What adapter tokens and node reports must be addressed to. Use one name for one Platform, and never reuse a node's. |
| `visit_key_dir` | One signing key per galaxy, for visit tokens, and in `presence/` one secret per node, for who is in its rooms. |
| `admin_token_file` | The operator's bearer token. Without this setting, nobody can use section 6. |

### Ways to sign in

Passkeys work without any configuration. Offer at least one other way as well, because a player who loses a device may lose its passkeys with it.

```toml
[[sign_in]]
id = "discord"
client_id = "<from Discord's developer portal>"
client_secret_file = "discord.secret"

[[sign_in]]
id = "google"
client_id = "<from Google's cloud console>"
client_secret_file = "google.secret"

[email]
from = "Shared Galaxies <no-reply@sharedgalaxies.org>"
sendmail = "/usr/sbin/sendmail"
```

- **Discord and Google** need only this. Register `<public_url>/sign-in/<id>/callback` as the redirect address there, and put the client secret into its file with `chmod 600`. Never put a secret into `platform.toml`.
- **Another provider** with an authorization code grant and an address that says who the token is for takes these as well: `name`, `authorization_endpoint`, `token_endpoint`, `identity_endpoint`, `scope`, `subject_field` and `label_field`, and `email_field` and `email_verified_field` if it has them. `subject_field` names the field with the provider's own ID for the person. That must never change and never go to somebody else, so a user name will not do.
- `id` is stored with every account that uses the provider. Never change it or give it to another provider.
- **Email** is handed to a program that takes a mail on standard input and the recipient after `-i --`, as `sendmail` does. Without `[email]`, nobody can sign in by mail. A relative path starts at the directory of `platform.toml`. The Platform does not start if the program is missing or its own user cannot run it.
- **Removing one** from the file closes it for everyone. Players whose only way in it was cannot sign in until it is back, so tell them first to add another.

### A galaxy

```toml
[[galaxies]]
galaxy_id = "lowlight"
name = "Lowlight"
color = "#f47fb0"
status = "open"
adapter_public_keys = ["<base64>"]
history_public_keys = [{ key = "<base64>" }, { key = "<base64>", retired = true }]
supports = ["sg.shared.capability.spatial.v1"]
asset_packs = ["sg.shared.assets.classic_base.v1"]
policy = { entry = "default_deny", terminal = "default_allow" }
tag_aliases = { "musicians" = "entertainers" }
link_codes = true

[galaxies.oauth]
client_id = "shared-galaxies"
authorization_endpoint = "https://lowlight.example/oauth/authorize"
token_endpoint = "https://lowlight.example/oauth/token"
characters_endpoint = "https://lowlight.example/sg/v1/me/characters"
sign_in = true
```

- `galaxy_id` is part of tokens, key files and signed history. Never change it or give it to another galaxy.
- Get both kinds of public key from the galaxy's team through a channel you trust. A key proves everything the galaxy says from then on.
- `link_codes` says whether players can link characters with a code in the game. It is `true` unless the file says otherwise. Set it to `false` until the galaxy has a place to enter one.
- `[galaxies.oauth]` is for a galaxy whose website offers linking. It can be added or removed at any time, and links stay as they are.
- `sign_in = true` lets players sign in to the Platform with this galaxy as well. Whoever runs it could then sign in as those players, so agree on it with the galaxy's team. It is `false` unless the file says otherwise.
- `supports` holds the capabilities (`sg.*.capability.*`) and Script Modules (`<owner>.server.script.*`) of the galaxy, and `asset_packs` the packs in its players' client files. A Shared Space that needs a pack or a capability that is not among them is not on the galaxy's terminals. The window names it, and the log of the Platform says what is missing. A scene with a world of its own needs `sg.shared.assets.world.<terrain>.v1`, which `shared-core config check` names. Both count until its adapter reports them, and so does `policy` until the galaxy chooses one ([section 7.4](#74-the-adapter-token)).
- `policy.entry` is what happens with a Shared Space that the galaxy has no rule for. With `"default_deny"` its players enter only what it allows. With `"default_allow"` they enter everything it supports but what it blocks. `policy.terminal` says the same about what its terminals show. Without a setting, a galaxy denies entry, and its terminals show what it allows.
- **When a galaxy closes**, set `status = "closed"` and leave its entry and its keys in the file. Its adapter tokens are refused, nobody links or signs in with it any more, and links stop refreshing. Characters and verified history stay, can still be checked, and can be unlinked.
- **When a galaxy changes its history key**, add the new one and mark the old one `retired = true`. Records signed with the old one stay valid, and new ones must use the new one.

### A node

```toml
[[nodes]]
node_id = "node-1"
gateway_url = "wss://node-1.example.org"
node_audience = "node-1"
public_keys = ["<base64>"]
```

`node_id` names a key file, so it may hold only letters, digits, `-`, `_` and `.`, and not start with a dot. `node_audience` equals the setting of that name in the node's `shared-core.toml`. `public_keys` check its reports.

### A Shared Space

```toml
[[spaces]]
space_id = "classic-cantina"
node_id = "node-1"
name = "Mirren's Saturday Cantina"
blurb = "Live music in a classic cantina."
scene_id = "classic/tatooine_cantina_s01"
hosted_by = "the-long-table"
schedulers = ["mirren"]
opening = "scheduled"
access = { kind = "public" }
listed = true
tags = ["entertainers"]
```

- `opening = "scheduled"` opens the room during its dates, which the handles in `schedulers` add on the web. `"always"` opens it whenever its node hosts it. Each handle binds permanently to the first account that registers it, and nothing rebinds one that is bound. See [After an upgrade](#after-an-upgrade) for a database from before version 5.
- `access = { kind = "guild", slug = "the-long-table" }` admits only members of that guild's confirmed Chapters.
- `hosted_by` is the slug of a Community. When upgrading a pre-v5 database, confirm that every `hosted_by` and guild `access.slug` in `platform.toml` still points to the intended listing.
- `listed = false` keeps the room off the website and out of the Holonet. It can still be looked up by its ID, and each galaxy decides for itself whether its terminals show it. What the room requires and how the galaxies decided about it is only for its schedulers and the operator, and in a guild's room for the guild's members too. A member has to have linked their character within the last hour, because the Platform does not hear when someone leaves a guild. The website's picture of a terminal leaves such rooms out.
- What a room requires is not in this file. Its node reports that, and the Platform remembers the last report. Until the room has run once, nobody can tell which galaxies can enter.

The Platform reads the file once, so restart it after a change.

### After an upgrade

No public Platform has run a version before 10, so there is no player to move over from sign-in keys. This is about a private one. The first start on a database from before version 10 removes sign-in keys and recovery codes. Characters, links, memberships and history stay, and so do sessions that are open. A player who had only a key has no Sign-in Method until they add one, and the Passport page asks them to. They have to do that in a browser where they are still signed in, within the 30 days that a session lasts. Nothing else lets them back in. So before the upgrade, make a copy of the database and tell every player to sign in once more.

The first start on a database from before version 5 brings it up to date. Versions 1 to 3 gave the names of deleted accounts and communities out again without a trace, so the upgrade leaves two things to people:

- **Schedulers.** No scheduler can add dates until you bind the handle, and `serve` logs a warning for each that waits. The person must have registered the account first. Make sure that it is theirs, since somebody else may have the handle by now, then run `sg-platform bind-scheduler --config platform.toml <handle>`. It binds unbound handles only.
- **Follows and reminders of communities.** They are kept only where no earlier community can have had the same slug, which is every community that is older than the first one ever deleted. Players set the others again. Follows of tags, galaxies and Spaces stay, and so do reminders of Spaces.

The first start on a database from before version 7 keeps what galaxies reported and approved. A reported name that is no valid ID, such as `cap.foo-bar.v1`, is left out with a warning in the log, and a report that cannot be read is dropped until the galaxy's adapter sends the next one. An approval becomes a rule that allows the Space, and every galaxy denies by default as before. `platform.toml` has to be changed by hand: a galaxy's `capabilities` and `local_content_modules` are `supports` and `asset_packs` now, `capability_modules` and `content_modules` of a Space are gone, and IDs that began with `core.` or `cap.` begin with `sys.`, and those with `content.` begin with `assets.`. Signed manifests of asset packs have to be built and signed again, and a pinned `catalog_hash` worked out again, since the ID of the pack is part of both.

## 3. Keys

```sh
cargo run --bin sg-platform -- init --config platform.toml
```

`init` creates the missing visit keys, presence keys and the admin token, readable by you alone, and prints a table for the `shared-core.toml` of every node:

```toml
[visit_issuers]
lowlight = ["<base64>"]
```

It never replaces a file that exists, so run it again after adding a galaxy or a node. `serve` refuses to start if a key is missing or others can read it. Only a presence key may be missing: `serve` then logs a warning, and no nights count on that node.

| Key | Held by | Checked with |
| --- | --- | --- |
| Visit key, one per galaxy | Platform, `visit_key_dir` | `[visit_issuers]` on the node |
| Node key | Node, `node_key_file` | `public_keys` under `[[nodes]]` |
| Presence key, one per node | Platform, `visit_key_dir/presence/<node_id>.key`, and the node, `presence_key_file` | The same key, which is secret on both sides |
| Adapter key | Origin Galaxy | `adapter_public_keys`, and `[scoped_issuer_public_keys]` on the node |
| History key | Origin Galaxy | `history_public_keys` |

`shared-core keygen` prints a key pair for any of them but the presence key. Give each purpose a key of its own.

**To replace a visit key**, delete its file, run `init`, put the new line into every node's `shared-core.toml`, and restart the nodes and then the Platform. Until a node has the new key, it refuses that galaxy's visitors.

**To replace a presence key**, delete its file, run `init`, copy the new file to its node, and restart both. Until both have the same key, the nights on that node count for nobody. Nothing else depends on it.

### Connect a node

In the node's `shared-core.toml`:

```toml
node_audience = "node-1"

[scoped_issuer_public_keys]
lowlight = ["<base64, from the galaxy's team>"]

[visit_issuers]
lowlight = ["<base64, from init>"]

[platform]
url = "https://app.sharedgalaxies.org"
audience = "app.sharedgalaxies.org"
node_id = "node-1"
node_key_file = "node.key"
presence_key_file = "presence.key"
```

`presence.key` is a copy of the Platform's `visit-keys/presence/node-1.key`. Take it to the node through a channel that keeps it secret, and give it `chmod 600`. Every node has its own.

With `[visit_issuers]`, only the keys in it can sign visit tokens, and `[scoped_issuer_public_keys]` binds each Origin Galaxy's adapter keys strictly to its own `origin_galaxy_id`. Never place an Origin Galaxy's adapter key in unscoped `issuer_public_keys`: global issuer keys can authenticate as any galaxy and are refused when `[visit_issuers]` or `[platform]` is configured.

The node reports every 15 seconds, and at once when a room empties or fills. The Platform lists a room as open until 45 seconds after the last report. Reports more than a minute old are refused, so both machines need a synchronised clock. If the Platform cannot be reached, the node says so once in its log and tries again. Visits do not depend on it.

The Platform reads up to 64 KiB of a report. The node works out at startup how long one can get with every room full, and does not start if that is too long. Spread its rooms over more nodes then, or let them require less.

A scheduled night counts as hosted once a report shows two visitors, one of them a character that its scheduler shows on their Passport. The report marks who is present with the presence key, so that nobody else who reads it can tell. Without that key on both sides, or with a node from before there was one, the room opens as usual and its nights count for nobody. What decides is when the node made the report, not when it arrived.

### Let creators make Shared Spaces

A node with a `[hosting]` table in its `shared-core.toml` hosts what creators make on the website, besides its own `[[spaces]]` or instead of them:

```toml
[[modules]]
id = "sg.server.script.lounge.v1"
path = "modules/lounge"

[hosting]
max_spaces = 20            # that run at once; those that sleep do not count
sleep_after_secs = 600     # with nobody there

[[hosting.scenes]]         # a [[spaces]] entry with an id, a name and a blurb instead of a space_id
id = "cantina"
name = "Cantina"
blurb = "A classic cantina with a stage."
builtin_fixture = "classic-cantina"
max_visitors = 40
uses_optional = ["sg.server.capability.events.v1"]    # what it uses for the visitors who have it
spectators = ["sg.shared.capability.scene.v1"]        # what whoever only watches needs. Without it, nobody can

[[hosting.modules]]        # one of the [[modules]]
id = "sg.server.script.lounge.v1"
name = "Lounge"
blurb = "A host who greets every guest."
optional = false           # whether it is suggested for those visitors alone who can use it

[[hosting.modules.options]]
key = "greeting"
label = "Greeting"
kind = "text"              # or "number" with min and max, "flag", or "choice" with choices
max_chars = 80

[[hosting.modules.options]]
key = "tables"
label = "Number of tables"
kind = "number"
min = 1
max = 8
step = 1                   # whole numbers only. Without it, 1.5 would do as well
```

- **Scenes** take what a `[[spaces]]` entry takes, apart from `prepare_timeout_ms`. That includes `uses`, `uses_optional`, `spectators`, `scripts`, `decisions` and `moderators`, which [mean the same there](scripting.md#who-can-enter). `decisions` can name modules that a creator may or may not pick.
- **A module that a creator picks** is required of every visitor's galaxy, or there only for those who have what it needs. The creator decides that with a box beside the module. `optional` says how the box starts out. Without it, the box is ticked for modules that are [bound to one galaxy](scripting.md#modules-of-a-galaxy), which would otherwise keep the players of all others out. A build that was saved without this choice requires its modules. Asset packs of a module are needed by everyone, picked either way.
- **`step`** of a number is counted from `min`, and is above 0. The default in `options.json` has to fit it as well.

- `platform.toml` needs nothing but the `[[nodes]]` entry. The node asks the Platform every second which Spaces to run, with a report signed with its node key, and tells it what it offers. It accepts no connection for this. A clock that is more than a minute off is refused, as for the other reports.
- The node loads everything it offers when it starts, and does not start if a scene cannot run or a default does not fit its option. Restart it after a change of the table. Creators' Spaces that ran come back by themselves with what the scene and modules are now, which can change which galaxies can join them. One that uses something that is no longer offered stops and tells its creator.
- `shared-core config check shared-core.toml` checks the table beforehand: every scene alone and with each module, and every default. With `--hosting hosting.toml`, the table and its `[[modules]]` can be in a file of their own while you work on them.
- [Scripting a Shared Space](scripting.md#options) says how a module reads its options.
- While the Platform cannot be reached, the Spaces that run go on. While the node cannot be reached, the website shows its Spaces as closed.

Players need an invitation to make Spaces. With the header file of [section 6](#6-remove-abusive-content):

```sh
curl --fail-with-body -X PUT https://app.sharedgalaxies.org/api/v1/admin/creators/mirren -H @admin.header
curl --fail-with-body https://app.sharedgalaxies.org/api/v1/admin/creators -H @admin.header
```

`DELETE` ends an invitation and stops the creator's Spaces. They can still delete them. A creator has up to 10 Spaces. Which galaxies let their players in is up to each galaxy, as for every room.

## 4. Run

```sh
cargo run --release --bin sg-platform -- serve --config platform.toml
```

It prints `listening=<address>` when it serves, logs to standard error, and stops cleanly on Ctrl-C or `SIGTERM`. `RUST_LOG` sets the level of the log, which is `info` by default. The log holds routes, durations and galaxy and node IDs, and no tokens, handles, account IDs or character IDs. Keep addresses with a query out of the access log of the TLS terminator as well: `/link/{galaxy_id}/callback` and `/sign-in/{provider_id}/callback` carry a code.

In ten minutes, one email address gets at most 5 mails, one account gets 20 Link Codes, and one character gets 20 tries at entering a code. One galaxy gets 3,000 of those tries for all its characters. Further ones get `429`. The Platform trusts no header about where a request comes from, so limit requests by address in the terminator, above all for `/api/v1/sign-in`.

The terminator must pass on the `Origin` header and every response header unchanged. The web app is inside the binary and loads nothing from other hosts.

If the Platform stops, visits that are under way go on. New ones wait for it, because it signs the visit tokens. Origin Galaxies and their own worlds do not depend on it.

## 5. Back up

Everything that has to last is in the database, `visit_key_dir`, `platform.toml`, the admin token and every `client_secret_file`. The Platform does not start without a file that `platform.toml` names. A client secret can also be made anew at its provider. Copy the database with SQLite's own backup, which is safe while the Platform runs. A plain copy of the file is not, because recent changes are in the `-wal` file beside it.

```sh
umask 077
sqlite3 platform.sqlite ".backup 'platform-backup.sqlite'"
```

The copy says which characters belong to the same person, hidden ones included. Store it encrypted, and delete old copies: a player who deletes an account is still in them.

To restore, stop the Platform, remove `platform.sqlite`, `platform.sqlite-wal` and `platform.sqlite-shm`, put the copy in place with `chmod 600`, and start it. Sessions, Link Codes and the codes in mails are stored as hashes. There are no passwords. A player who lost every Sign-in Method cannot be let back in by the operator, which is why the Passport page asks for a second one. A backup also holds the email addresses and provider IDs that players sign in with. If a client secret may have leaked, replace it at the provider and in its file, and restart. Which rooms are open is not stored and comes back with the next reports.

An update of the binary brings the database up to date when it starts, and an older binary may not read it afterwards. Make a copy first.

## 6. Remove abusive content

```sh
umask 077
printf 'authorization: Bearer %s' "$(cat admin.token)" > admin.header
curl --fail-with-body https://app.sharedgalaxies.org/api/v1/admin/hidden \
  -H @admin.header \
  --json '{"kind": "listing", "id": "the-slug", "hidden": true}'
rm admin.header
```

| `kind` | `id` |
| --- | --- |
| `passport` | The handle |
| `listing` | The slug, as in `/communities/<slug>` |
| `story` | Its `story_id` in `GET /api/v1/holonet` |
| `event` | Its `event_id` in `GET /api/v1/spaces/<space_id>` |

The item leaves every public page and every in-game window at once. `"hidden": false` puts it back. This bans nobody and reaches nothing outside the directory. Inside a Shared Space, its moderators act on the Shared Core.

To take down a Shared Space that a creator made, give a reason, which the creator sees:

```sh
curl --fail-with-body https://app.sharedgalaxies.org/api/v1/admin/spaces -H @admin.header
curl --fail-with-body -X PUT https://app.sharedgalaxies.org/api/v1/admin/spaces/<space_id>/takedown \
  -H @admin.header --json '{"reason": "It advertises credits for sale."}'
```

The first request lists all of them with their creators and what was done to each. After the second, no visit token is given out for the Space and no list shows it. Its node closes it within seconds and everyone there goes home. The creator cannot start, change or delete it. `DELETE` on the same address gives it back, stopped. If the node cannot reach the Platform, it does not hear of a takedown, so stop it by hand then. A Space from `platform.toml` is closed there and on its node.

To keep a galaxy out altogether, close it as in section 2.

## 7. What an Origin Galaxy implements

A galaxy can take part step by step, and no step breaks what came before. A character has the same ID in all of them, so links and history stay when a galaxy adds the next one.

| The galaxy has | Players can | Parts |
| --- | --- | --- |
| A game server and an adapter token | Enter Shared Spaces, and link characters with a code in the game | 7.4, 7.5, 7.6 |
| Signed records | Take their verified history with them | 7.3 |
| A website with a login | Link characters there, and sign in to the Platform with it if both sides want that | 7.1, 7.2 |

[`sg-mock-origin`](../crates/sg-mock-origin/src/lib.rs) is a small working example of linking in all these ways. The types are in [`sg-platform-api`](../crates/sg-platform-api/src/lib.rs).

### 7.1 Consent: the authorize and token endpoints

An OAuth 2 authorization code grant with PKCE (RFC 6749, RFC 7636). The Platform is a public client, so there is no client secret.

**The authorize endpoint** gets `response_type=code`, `client_id`, `redirect_uri`, `scope=shells:read`, `state`, `code_challenge` and `code_challenge_method=S256`. It must:

- compare `redirect_uri` character by character with `<public_url>/link/<galaxy_id>/callback`, which serves linking and signing in, and send the browser nowhere if it differs;
- sign the player in on the galaxy's own page. The Platform never sees a game password;
- list the player's characters, let them choose which to share, and offer to refuse;
- return to `redirect_uri` with `state` and either `code`, or `error=access_denied`.

**The token endpoint** gets a form with `grant_type=authorization_code`, `client_id`, `redirect_uri`, `code` and `code_verifier`. It must accept a code once, for a minute or so, and only if the redirect URI and the challenge fit. It answers:

```json
{ "access_token": "...", "token_type": "Bearer" }
```

The Platform uses the token once, right away, and keeps neither it nor a refresh token. It follows no redirects, waits 10 seconds and reads at most 1 MiB.

### 7.2 The characters endpoint

`GET` with the bearer token. It returns the characters the player ticked and **no trace of the others**:

```json
{
  "subject": "b1f6...",
  "characters": [{
    "shell": {
      "canonical_character_id": "ll-mirren-vos",
      "origin_galaxy_id": "lowlight",
      "display_name": "Mirren Vos",
      "species_template": "object/creature/player/shared_twilek_female.iff",
      "scale": 1.0,
      "title": "Master Musician"
    },
    "origin_guild_id": "77",
    "history": ["sgha1...."]
  }]
}
```

- `subject` is the same for this player each time. Make it a random or keyed value, not the account name or station ID.
- `canonical_character_id` never changes and is never used again for another character.
- `origin_guild_id` is what lets a member join the roster of a guild whose Chapter the galaxy confirmed.
- When a player links or refreshes, the answer is the whole set for this `subject`: a character that an earlier answer named for this `subject` and that is missing now is unlinked, even if a code has linked it since. A character that only a code has named stays, because the Platform does not know whose it is. When they only sign in, characters are added and none is unlinked.
- A `subject` also identifies the player if they sign in with the galaxy. Never give it to another player.
- At most 64 characters, with 200 records each, are read. One character with another galaxy's ID spoils the whole answer.

### 7.3 History Attestations

A History Attestation is `sgha1.<claims>.<signature>`: base64url without padding of the claims as JSON, and of an Ed25519 signature over everything before the last dot.

```json
{
  "record_id": "ll-r1",
  "revision": 1,
  "origin_galaxy_id": "lowlight",
  "canonical_character_id": "ll-mirren-vos",
  "character_name": "Mirren Vos",
  "title": "Master Musician",
  "when": "2025",
  "issued_at_unix": 1800000000
}
```

- `record_id` is unique within the galaxy. The same one with a higher `revision` corrects the record.
- `title` is plain text and `when` is empty, a year, a month (`2025-08`) or a day.
- Sign only what the galaxy itself recorded. In Rust, `sg_platform_api::signed::seal` does it.
- Keep the key offline or on its own host if possible. Whoever has it can write history in the galaxy's name.

Players keep their signed records when the galaxy closes. Anyone can check them without asking the galaxy or the Platform:

```sh
curl https://app.sharedgalaxies.org/api/v1/galaxies/keys > keys.json   # once, from a source you trust
sg-platform verify --trust keys.json export.json                     # from "Export" on a Passport
```

### 7.4 The adapter token

The galaxy signs its own token for the Platform, with the key whose public half is in `adapter_public_keys`:

```sh
shared-core mint-adapter-token \
  --private-key-file adapter.key \
  --origin lowlight \
  --audience app.sharedgalaxies.org \
  --ttl-secs 2592000
```

It is sent as `Authorization: Bearer <token>` together with `SG-Origin-Galaxy: lowlight`. A token for the Platform is useless at a Shared Core and the reverse, so mint one for each. It is a credential: keep it out of logs, version control and process lists.

| Request | Does |
| --- | --- |
| `PUT /api/v1/origin/support` | Says what the galaxy supports: `{"supports": ["sg.shared.capability.spatial.v1"], "asset_packs": ["sg.shared.assets.classic_base.v1"]}` |
| `GET`, `PUT /api/v1/origin/policy` | What happens with Shared Spaces that the galaxy has no rule for: `{"entry": "default_allow", "terminal": "default_deny"}` |
| `GET /api/v1/origin/spaces` | Every Shared Space with what it requires, what exactly the galaxy lacks for it, and what the galaxy decided |
| `PUT`, `DELETE /api/v1/origin/spaces/{space_id}/entry` | Allows or blocks one Shared Space for the galaxy's players with `{"rule": "allow"}` or `{"rule": "block"}`, or leaves it to the policy again. This decides about new visits at once |
| `PUT`, `DELETE /api/v1/origin/spaces/{space_id}/terminal` | The same for whether the galaxy's terminals show it. They never show one that its players may not enter |
| `GET /api/v1/origin/terminal/spaces` | What the galaxy's terminals show, unlisted Shared Spaces included |
| `POST /api/v1/spaces/{space_id}/visit-token` | A single-use visit token for one character |
| `POST /api/v1/origin/link-claim` | Links the character on which a player entered a Link Code ([section 7.6](#76-link-codes)) |
| `GET /api/v1/origin/chapters`, `PUT`, `DELETE .../{slug}` | Claimed Chapters, and the galaxy's answer with its guild ID and member count |
| `PUT`, `DELETE /api/v1/origin/confirmations/{slug}` | Vouches for a Discord listing; `PUT` requires `{"invite_url": "..."}` matching the current invite URL (`409 invite_changed` if edited) |
| `PUT`, `DELETE /api/v1/origin/stories/{story_id}` | Publishes, corrects or withdraws a Holonet story. IDs are shared by the whole network, so start them with the galaxy's |

### 7.5 Terminals in game

A terminal is a few windows in the game that lead from the directory to a Shared Space. `sg_platform_api::terminal::Terminal` says which window comes next and does no I/O, so any Origin Adapter can drive it:

1. `open` it when a player uses a terminal, at the Spaces, the Communities or the Holonet.
2. Carry out each `Step`: `fetch` what it asks for with a `PlatformClient` that has the galaxy's adapter token, or show the window. Pass on what the player answers.
3. At `Step::Enter`, ask for the player's token with `PlatformClient::visit_token`, and enter with it. If there is none, `refused` tells the player why.

A visit token is for one character and one entry. Ask for a new one for every visit.

A galaxy that wants to hear what its players did in a Space lists the events in its adapter with `AdapterClientConfig::with_event_kinds`, by module and name. A fact is a number up to a limit or one of the given words. Every other event is dropped. An event, a fact or a word cannot name items, credits, experience or an instruction, such as `kill`. That something happened can be said, as in `visitor.killed`.

### 7.6 Link Codes

A player who is signed in gets a code such as `SG-7K3M-QXAZ` on their Passport page and enters it in the game, on the character they want to link. The game server needs a place for that, such as a line of text at a terminal or a command. It asks the Platform with the galaxy's adapter token:

```sh
curl --fail-with-body https://app.sharedgalaxies.org/api/v1/origin/link-claim \
  -H @adapter.header -H 'SG-Origin-Galaxy: lowlight' \
  --json '{
    "code": "SG-7K3M-QXAZ",
    "canonical_character_id": "ll-mirren-vos",
    "display_name": "Mirren Vos",
    "species_template": "object/creature/player/shared_twilek_female.iff",
    "title": "Master Musician",
    "origin_guild_id": "77",
    "history": ["sgha1...."]
  }'
```

- A claim can have up to 1 MiB, which leaves room for 200 records.
- **Send all that you know every time.** A claim replaces the title, look and guild that the Platform had, and what it leaves out is empty then. Without its guild, the character is on no guild roster until a later claim or link names it. Records are only ever added.
- Only `code`, `canonical_character_id` and `display_name` are needed. The others mean what they mean in [the characters endpoint](#72-the-characters-endpoint), and `shell` can hold a whole Character Shell.
- **Send the character of the session that the code came from.** The Platform believes the galaxy about who plays it, and a player must not be able to name another character.
- The answer has a `message` for the player. It does not say whose Passport it is.
- `404 unknown_code` means that the code is wrong, used, older than ten minutes or meant for another galaxy. The Platform does not say which. `429` means that this character, or the whole galaxy, tried too often ([section 4](#4-run)).
- A code works once. If the answer gets lost, the player gets a new code, and linking the same character again with the same claim changes nothing.
- Tell players in the game never to enter a code that somebody else gave them. It would put the character on that person's Passport. The player gets it back by linking it with a code of their own.

In Rust, `sg_platform_api::client::PlatformClient::claim_link` sends the request.
