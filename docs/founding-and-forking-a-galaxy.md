# Founding and forking a galaxy

A plan for two ways to a galaxy of your own: starting an empty one, and forking one whose owner allows it. In both, players of the new galaxy share Spaces with those of larger ones from the first day, so a handful of friends is enough to begin with.

Neither way is automated. The tools for the parts that concern Shared Galaxies exist and are named below. Building and running the game server itself is the work of its engine's own project.

## What the first day needs

A new galaxy does not have to be complete. It needs

- one engine that builds, with one planet, and a login;
- an Origin Adapter ([Joining as a galaxy](joining-as-a-galaxy.md));
- one terminal near the place where new characters start;
- a Platform or a node to connect to.

Everything that takes a crowd can happen in Shared Spaces: a full cantina, duels, tournaments, story nights. The galaxy itself grows at its own pace.

## Founding a galaxy

### 1. Choose the base

| | SWG Source | SWGEmu Core3 |
| --- | --- | --- |
| Era | NGE, 2010 client | Pre-CU, 14.1 client |
| Server | Several processes and an Oracle database | One process, with Berkeley DB and MySQL or MariaDB |
| Game content | Java scripts and datatables | C++, Lua and the client's data |
| To begin with | About 8 GB of memory for one planet | About 2 GB for two zones |
| Licence | Its history and notices are mixed. Read them, and have somebody qualified look at them before you offer anything to the public | AGPL-3.0: whoever plays on your modified server can ask for its source |
| The needs report covers | Sources, client files and template tables | Client files and template tables, with `--engine core3` |
| Visits in a lab | Work, through an Edge adapter | Need an Edge adapter for the 14.1 client, which nobody has made yet |
| Visits from a live server | Proposed in [ADR-0014](adr/0014-origin-runners-catalogs-and-transformers.md) | The same |

Choose the era that your players want. Shared Spaces are meant for both eras, with visitors of either in the same room. That works for clients of SWG Restoration and SWG Source today, and for Core3 once its client has an adapter. Do not mix code of the two: their licences and origins do not go together.

Neither comes with the game client or its art. Each player brings an installation of their own, and what a new galaxy may distribute is for its founder to settle.

### 2. Set up the smallest server

1. Take an unmodified, tagged or noted revision, and write it down. Every later change is a commit on top of it.
2. Build it with the project's own instructions. Keep machine settings and passwords in files outside the repository from the start.
3. Start one planet with an empty world. Make two accounts and check: create a character, log out, log in, craft, die, come back.
4. Back up the database, restore it on another machine, and log in there. Do this before anybody else has a character.

### 3. Give it an identity

```sh
shared-core keygen      # for the adapter
shared-core keygen      # for signed history
```

Choose a `galaxy_id` in lowercase, such as `lowlight`. It is part of every token, module name and history record, and can never change. The display name can. Store the private keys with your backups' care, but not in the same place.

### 4. Link it

| Step | With | Done when |
| --- | --- | --- |
| 1 | `sg_profile.py needs` | It has no `BLOCKER` but `sg.shared.capability.spatial.v1` |
| 2 | An Origin Adapter for your clients | A player visits a Space on your test node and comes home |
| 3 | [A visit changes nothing at home](joining-as-a-galaxy.md#4-change-nothing-at-home) | Its checks pass |
| 4 | [An entry on a Platform](platform-runbook.md#a-galaxy) | The Platform lists the galaxy, and a terminal in your starting town shows its Spaces |
| 5 | [`templates/space`](../templates/space/README.md) | The galaxy hosts a Space of its own, which others visit |

[What works today](joining-as-a-galaxy.md#1-know-what-works-today) says how far each step gets you. Step 2 is for a lab until visits from a live server are ready. An unmodified SWG Source server has the least to do, because an Edge adapter for its client exists. Link before you change much, and run the needs report after every change to the engine or the client.

### 5. Open

Tell players what the galaxy is: its rules, its hours, who answers for it, and that saves can be lost while it is young. Name a second person who can stop the server and restore a backup. Bring your guild to a Shared Space on opening night, so that the first players meet a crowd.

## Forking a galaxy

A fork begins with everything that its parent's owner is ready to share, and with none of its players' data.

### 1. Get permission

Agree in writing with whoever can speak for the galaxy, and keep it with the fork:

- which repositories, at which revision, and under which licence;
- which of the scripts, tables, art and client patches are the owner's to give. Contributors and commissioned artists may have a say, and what came from elsewhere keeps its own terms;
- what the fork may call itself. It has a name and a contact of its own, and does not pass for the parent;
- whether changes go back, and how either side ends the arrangement.

What nobody can clear stays out. If too little is left to play, found a galaxy instead.

### 2. Export a release, not a machine

The parent exports from its repositories at a tagged release. Nobody copies a running server, its disk or its database.

| Goes along | Stays behind |
| --- | --- |
| Engine and script sources at a noted revision | Uncommitted changes on the live server. Commit them first or list them as missing |
| Datatables, object templates, world snapshots, quests | Everything in the database: accounts, characters, names, items, houses, cities, guilds, mail, auctions, bans |
| Schema and the scripts that create an empty world | Backups, dumps, logs, crash dumps, metrics |
| Client patches that may be shared, with their list and hashes | Private or commissioned art without permission |
| Default configuration with every secret left blank | Passwords, tokens, webhooks, certificates, signing keys, addresses of machines |
| Build instructions, compiler and library versions | Staff accounts, permissions, support tickets, chat |

A list of what was left out goes with the export, so that nothing is missed in silence.

### 3. Prove that it is clean

- [ ] The release builds from the export alone, on a machine that has never seen the parent.
- [ ] A scan for secrets passes over **the whole history** of each repository, not only over the last revision. If something turns up, the parent replaces that secret, and the fork gets a fresh history or a cleaned one.
- [ ] A search for the parent's hosts, database names, staff names, account ids and e-mail addresses finds nothing.
- [ ] The database is made by the schema scripts. The tables of accounts, characters and objects that belong to players are empty.
- [ ] Every configuration file names the fork's own hosts, and the fork cannot reach the parent's network.

If one of these fails, the export is stopped, corrected and made again. A fix by hand in the fork leaves the next export just as wrong.

### 4. Give it an identity of its own

A fork is another galaxy, and nothing of the parent's identity goes with it.

- A new `galaxy_id`. Two galaxies with one id would speak for each other's characters.
- New key pairs for the adapter, history and asset packs. The parent's keys never leave the parent.
- New passwords for the database, the services and every administrator.
- **Modules** of the parent, `parent.server.script.<name>.v1`, keep their name if the fork runs them as they are. Those that are bound to the parent's server can only be supported by the parent, and one that the fork changes gets the fork's own name.
- **Asset packs** that the parent published stay the parent's, signed by its key. The fork's clients can have them installed and claim them. What the fork changes is a pack of its own.

Players who want to move start over with a new character. On a Platform they can link both characters to one Passport, and what the parent signed about the old one stays theirs.

### 5. Link it

As for a [new galaxy](#4-link-it), with a head start if the parent has joined: its adapter fits as long as the protocol is the same. Make a profile of both, and compare:

```sh
python3 tools/sg-profile/sg_profile.py needs fork.json --galaxy <fork> --proven parent.json \
  --client-files client-files.json
```

Without a line about drift, the parent's adapter fits. The checks that [a visit changes nothing](joining-as-a-galaxy.md#4-change-nothing-at-home) have to pass on the fork as well, since its rules are free to differ from now on.

The parent's operator adds nothing for the fork: the fork registers with the Platform like any other galaxy, with keys and an entry of its own.

## Closing a galaxy

Say so early. Let players export their Passports, sign what history is still to be signed, and have the Platform's operator set `status = "closed"`. The entry and the public keys stay, so that what the galaxy signed can still be checked. Then delete the players' data, and the backups of it after the time that you announced.
