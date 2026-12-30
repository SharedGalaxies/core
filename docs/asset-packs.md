# Asset packs

An asset pack brings real client files to players: models, textures, terrain, buildings, sound, text, data tables and object templates ([ADR-0010](adr/0010-real-files-streamed-or-installed.md)). Origin Galaxies and creators publish them alike. A client either streams a pack or has it installed as a mod, and sees the same with both.

## Build and publish

Put the files in a directory under the paths the client has for them, such as `object/tangible/…`, `appearance/…` or `terrain/…`. Files may refer to each other and to files every client has.

References to the pack's own files are rewritten to where the client mounts them. The builder does this only where the client is known to read a name, so numbers that look like text stay as they are. If a chunk of an unknown layout mentions a file of the pack, the build stops and names the chunk (`crates/sg-assets/src/iff_schema.rs` lists the known ones).

```sh
shared-core keygen
shared-core assets build --publisher festival --pack-id community.festival.shared.assets.grounds.v1 \
  --input-dir ./files --base-url https://files.example.org/grounds/blobs \
  --private-key-file festival.key --out-dir ./grounds
```

Host the contents of `./grounds` at the matching address. The command prints:

- `signature`, which goes into the configuration beside the manifest's URL.
- `catalog_hash` and `files_hash`, either of which a Space can pin as `catalog_hash`. The first changes with the list of object templates, the second with any file and any template, its CRC included. A pack without templates has only the second.
- `scene`, the name to load each terrain by.

A publisher is a galaxy's ID, or a creator's own name. All files of a pack end up under `shared/<publisher>/`, so a pack never replaces a file of the client or of another publisher. Whoever runs a node or an adapter pins each publisher's key to that name in `manifest_signing_keys`. A key counts for its own publisher only.

Scripts, shader programs, interface files and client settings cannot be in a pack.

## Require a pack in a Shared Space

See [Streamable asset packs](mvp-runbook.md#streamable-asset-packs). Pin a hash if players should be able to use the pack as a mod: a claim to have some version proves nothing.

## Publish what a galaxy's characters wear

A galaxy can publish packs with its own clothing, armor, species or equipment, named `<galaxy>.shared.assets.<name>.v<N>`. Its Origin Adapter names them when it connects, each with the address of its signed manifest (`AdapterClientConfig::with_published_packs`).

The Shared Core tells everyone who enters where to find these packs, up to 8 from each galaxy. Nobody has to have them. A streaming client gets them while the scene loads, if its own galaxy trusts the publisher's key. Required packs come first and have all the time there is. A published pack is left out if it has another file under a name that a required or installed pack uses. Whoever has no such pack sees the character without the items it lacks, and an unknown species as a human. The same goes for a galaxy that publishes nothing, and for one whose first visitor arrives after the client loaded the scene.

## Make a mod

For clients that cannot stream, such as 14.1:

```sh
shared-core assets mod build --pack ./grounds --pack ./wardrobe \
  --trust festival=<PUBLIC_KEY> --trust lowlight=<PUBLIC_KEY> \
  --client-table object_template_crc_string_table.iff --out shared-galaxies.tre
```

`--client-table` is the client's own `misc/object_template_crc_string_table.iff`, extracted from its archives. Packs with object templates need it: the mod has that list with the new templates added. A mod is therefore for clients with that same list. The same packs and list always make the same archive.

The command writes `shared-galaxies.receipt.json` next to the archive and prints how to install it. The player copies the archive into the game's folder, adds a `searchTree` line to the client's configuration and restarts the game.

The SWG Source client reads loose files in the game's folder before every archive, and its download has a loose `misc/object_template_crc_string_table.iff`. Build its mod with that file as `--client-table`. Its player also adds `searchAbsolute=N` to `[SharedFile]`, with a number above the client's own archives and below the mod, such as `searchAbsolute=9` with `searchTree_00_11=shared-galaxies.tre`. Without it the client does not find the mod's templates and stops when it loads a building of the pack. `verify` does not see this.

If either file cannot be written, an earlier archive and receipt stay as they were. If the earlier archive cannot be put back either, the error names the file that has its contents.

`shared-core assets mod verify --archive shared-galaxies.tre --trust …` checks the archive against the receipt's digest and signed manifests. It prints `client_asset_packs`, the claims an Origin Adapter passes on for this player: in `EntryAdmission::client`, and in the request for a visit token. Pass on all of them. The list replaces the default one, so it also has to name `sg.shared.assets.classic_base.v1`. The Shared Core compares them with the hash that a Space pins, and the adapter counts the mod only if the claim with `files_hash` is there: `catalog_hash` is the same for an older version with other textures.

An unmodified client cannot tell a server which mods it has. The claims have to come from something on the player's machine that ran `verify`, such as the galaxy's launcher. A false claim harms only the player's own client. Without a claim the player is told at the terminal, on the website and at the door which packs to install, and is not let into a Space that requires them.

An edge adapter also needs the signed manifests of the mods that its players may have, in `EdgeConfig::mods`. For a pack that a Space requires, that is the manifest the Space announces: the same signature and publisher. A player with another version, or with a pack that the adapter has no such manifest of, is sent home.

The same goes for packs that are part of a galaxy's own client. The pinned `catalog_hash`, or no hash if the Space pins none, is enough while nothing is known about the client's files. A client that names none has those of the manifest that the adapter's presenter installed (`Presenter::with_installed`). Once a claim names their `files_hash`, it has to be that of the announced manifest, whether or not the Space pins a hash. If that manifest is known and the pin is of another version, nobody gets in. If the claim is of other files, an adapter that can stream has clients that can mount the pack, and sends others home.

A pack counts as part of a galaxy's own client if its adapter declares it, not because the galaxy signed it. Leave out a pack that the galaxy's players get only as a mod.
