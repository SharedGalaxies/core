//! Asset packs with every kind of file, streamed and as a mod.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sg_assets::{
    lookup_names, resolve_lookup, scan_iff_dependencies, swg_crc32_normalized, terrain_scene_path,
    verify_mod, AssetCache, AssetFetcher, AssetSettler, BuilderError, BuiltPack, BundleBuildConfig,
    BundleBuilder, CacheConfig, DevAssetServer, FetchPolicy, ManifestSigner, ManifestTemplateKind,
    ManifestTrustStore, ManifestVerifier, ModPack, ModPackBuilder, ModPackError, SettleError,
    SettleOptions, StreamManifestDescriptor, TreV5Reader,
};

const NOW: u64 = 1_790_000_000;
/// A publisher that is no galaxy.
const CREATOR: &str = "some_creator";

fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (payload.len() as u32).to_be_bytes();
    [tag.as_slice(), &size, payload].concat()
}

fn form(form_type: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    let body = [form_type.to_vec(), children.concat()].concat();
    chunk(b"FORM", &body)
}

/// An IFF with one chunk.
fn iff(form_type: &[u8; 4], tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    versioned(form_type, b"0000", tag, payload)
}

fn versioned(form_type: &[u8; 4], version: &[u8; 4], tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    form(form_type, &[form(version, &[chunk(tag, payload)])])
}

/// A datatable with a number and a text in each row.
fn datatable(rows: &[(i32, &str)]) -> Vec<u8> {
    let mut cells = (rows.len() as i32).to_le_bytes().to_vec();
    for (number, text) in rows {
        cells.extend_from_slice(&number.to_le_bytes());
        cells.extend_from_slice(format!("{text}\0").as_bytes());
    }
    let chunks = [
        chunk(b"COLS", b"\x02\0\0\0number\0text\0"),
        chunk(b"TYPE", b"i\0s\0"),
        chunk(b"ROWS", &cells),
    ];
    form(b"DTII", &[form(b"0001", &chunks)])
}

fn builder_for(publisher: &str, pack_id: &str, base_url: &str) -> BundleBuilder {
    let mut config = BundleBuildConfig::new(pack_id, publisher, base_url, NOW - 100);
    config.allow_loopback_http = true;
    BundleBuilder::new(config).unwrap()
}

fn builder(publisher: &str, pack_id: &str) -> BundleBuilder {
    builder_for(publisher, pack_id, "https://files.example/blobs")
}

/// A place with ground, plants, a building with an interior, sound, text and a new template.
fn scene_files() -> BTreeMap<&'static str, Vec<u8>> {
    let float = |value: f32| value.to_le_bytes().to_vec();
    let ground = [
        1i32.to_le_bytes().to_vec(),
        b"moss\0abstract/terrain_surface/rock.iff\0".to_vec(),
        vec![1, 2, 3],
        float(2.0),
        float(0.5),
        2i32.to_le_bytes().to_vec(),
        b"moss\0".to_vec(),
        float(1.0),
        b"stock_sand\0".to_vec(),
        float(1.0),
    ]
    .concat();
    let radial = [
        2i32.to_le_bytes().to_vec(),
        b"grass\0".to_vec(),
        vec![1, 2, 3],
        float(8.0),
        1i32.to_le_bytes().to_vec(),
        b"moss\0".to_vec(),
        vec![0; 36],
    ]
    .concat();
    let plants = [
        3i32.to_le_bytes().to_vec(),
        b"shrubs\0".to_vec(),
        vec![1, 2, 3],
        float(0.5),
        0i32.to_le_bytes().to_vec(),
        2i32.to_le_bytes().to_vec(),
        b"moss.apt\0".to_vec(),
        vec![0; 32],
        b"stock_tree\0".to_vec(),
        vec![0; 32],
    ]
    .concat();
    let bitmap = [4i32.to_le_bytes().to_vec(), b"hills\0moss\0".to_vec()].concat();
    let terrain = form(
        b"PTAT",
        &[form(
            b"0014",
            &[
                chunk(
                    b"DATA",
                    &[&b"terrain/glade.trn\0"[..], &[0; 24], b"moss\0"].concat(),
                ),
                form(b"SGRP", &[form(b"0006", &[chunk(b"SFAM", &ground)])]),
                form(b"RGRP", &[form(b"0003", &[chunk(b"RFAM", &radial)])]),
                form(b"FGRP", &[form(b"0008", &[chunk(b"FFAM", &plants)])]),
                form(
                    b"MGRP",
                    &[form(b"MFAM", &[chunk(b"DATA", bitmap.as_slice())])],
                ),
            ],
        )],
    );
    let building = [
        chunk(b"XXXX", b"portalLayoutFilename\0\x01appearance/hall.pob\0"),
        chunk(
            b"XXXX",
            b"interiorLayoutFileName\0\x01interiorlayout/hall.ilf\0",
        ),
        chunk(b"XXXX", b"objectName\0\x01\x01place/glade\0\x01glade\0"),
        chunk(
            b"XXXX",
            b"detailedDescription\0\x01\x01stock_d\0\x01glade\0",
        ),
    ];
    BTreeMap::from([
        ("terrain/glade.trn", terrain),
        ("terrain/moss.tga", vec![9; 64]),
        (
            "snapshot/glade.ws",
            iff(
                b"WSNP",
                b"OTNL",
                b"\x02\0\0\0object/building/shared_hall.iff\0object/static/shared_rock.iff\0",
            ),
        ),
        (
            "terrain/environment/glade.iff",
            iff(b"ENVM", b"NSKY", b"shader/moss.sht\0"),
        ),
        (
            "datatables/environment/glade.iff",
            datatable(&[(0, "sound/birds.snd")]),
        ),
        (
            "shader/moss.sht",
            iff(b"SSHT", b"NAME", b"texture/moss.dds\0"),
        ),
        ("texture/moss.dds", vec![7; 300]),
        (
            "appearance/moss.apt",
            iff(b"APT ", b"NAME", b"mesh/plant.lod\0"),
        ),
        (
            "appearance/mesh/plant.lod",
            form(
                b"DTLA",
                &[iff(b"DATA", b"CHLD", b"\x01\0\0\0mesh/plant.msh\0")],
            ),
        ),
        (
            "appearance/mesh/plant.msh",
            form(b"MESH", &[iff(b"SPS ", b"NAME", b"moss.sht\0")]),
        ),
        ("object/building/shared_hall.iff", form(b"SBOT", &building)),
        (
            "appearance/hall.pob",
            form(
                b"PRTO",
                &[versioned(
                    b"CELL",
                    b"0005",
                    b"DATA",
                    b"\x01\0\0\0\x01r0\0appearance/moss.apt\0\x01collision/hall.flr\0",
                )],
            ),
        ),
        ("collision/hall.flr", iff(b"FLOR", b"DATA", b"\0")),
        (
            "interiorlayout/hall.ilf",
            iff(b"INLY", b"NODE", b"object/static/shared_rock.iff\0r0\0"),
        ),
        (
            "sound/birds.snd",
            form(
                b"SD3D",
                &[form(
                    b"SD2D",
                    &[chunk(b"0003", b"\x01\0\0\0sound/birds.wav\0")],
                )],
            ),
        ),
        ("sound/birds.wav", b"RIFF....WAVE".to_vec()),
        ("music/theme.mp3", b"ID3 not really music".to_vec()),
        (
            "clienteffect/glow.cef",
            versioned(b"CLEF", b"0003", b"CPAP", b"appearance/glow.prt\0"),
        ),
        ("appearance/glow.prt", iff(b"PTEX", b"0000", b"glow.sht\0")),
        ("string/en/place/glade.stf", vec![0xCD, 0xAB, 0, 0, 1]),
        ("datatables/place/prices.iff", datatable(&[(3, "moss")])),
    ])
}

fn scene_pack_from(mut builder: BundleBuilder) -> BuiltPack {
    for (path, bytes) in scene_files() {
        builder.add_file(path, bytes).unwrap();
    }
    builder.build(&signer(CREATOR)).unwrap()
}

fn scene_pack() -> BuiltPack {
    scene_pack_from(builder(
        CREATOR,
        "community.some_creator.shared.assets.glade.v1",
    ))
}

fn wearable_pack(publisher: &str, pack_id: &str, texture: &[u8]) -> BuiltPack {
    wearable_pack_from(builder(publisher, pack_id), publisher, texture)
}

fn wearable_pack_from(mut builder: BundleBuilder, publisher: &str, texture: &[u8]) -> BuiltPack {
    let template = "object/tangible/wearables/hat/shared_hat.iff";
    let hat = iff(
        b"STOT",
        b"XXXX",
        b"appearanceFilename\0\x01texture/hat.dds\0",
    );
    builder
        .add_template(template, ManifestTemplateKind::Wearable, hat)
        .unwrap()
        .add_file("texture/hat.dds", texture.to_vec())
        .unwrap();
    builder.build(&signer(publisher)).unwrap()
}

fn signer(publisher: &str) -> ManifestSigner {
    let seed = publisher
        .bytes()
        .fold(7u8, |seed, byte| seed.wrapping_add(byte));
    ManifestSigner::from_seed([seed; 32])
}

fn trusting(publishers: &[&str]) -> ManifestTrustStore {
    publishers
        .iter()
        .fold(ManifestTrustStore::empty(), |trust, publisher| {
            let key = signer(publisher).verifying_key();
            trust.with_origin_key(*publisher, key).unwrap()
        })
}

fn files_of(built: &BuiltPack) -> BTreeMap<String, Vec<u8>> {
    let prefix = &built.signed_manifest.manifest.namespace_prefix;
    let mut files = BTreeMap::new();
    for chunk in &built.chunks {
        let archive = TreV5Reader::parse(&chunk.bytes, prefix).unwrap();
        for entry in archive.entries() {
            files.insert(entry.path.clone(), archive.read_entry(entry).unwrap());
        }
    }
    files
}

fn contains(bytes: &[u8], text: &[u8]) -> bool {
    bytes.windows(text.len()).any(|window| window == text)
}

#[test]
fn a_whole_scene_is_one_pack_whose_files_find_each_other() {
    let built = scene_pack();
    let manifest = &built.signed_manifest.manifest;
    let files = files_of(&built);
    assert_eq!(files.len(), scene_files().len());
    for path in files.keys() {
        assert!(path.starts_with("shared/some_creator/"), "{path}");
    }

    let terrain = &files["shared/some_creator/terrain/glade.trn"];
    // Water, ground and radial plants are shaders, plants are appearances, and hills a picture.
    let shader = b"shared/some_creator/shader/moss\0";
    let uses = terrain.windows(shader.len()).filter(|w| w == shader);
    assert_eq!(uses.count(), 3);
    // The name of a family of shaders is not the name of a shader.
    assert!(contains(
        terrain,
        b"moss\0abstract/terrain_surface/rock.iff\0"
    ));
    assert!(contains(terrain, b"sg+some_creator+moss\0"));
    assert!(contains(
        terrain,
        b"hills\0shared/some_creator/terrain/moss\0"
    ));
    assert!(contains(terrain, b"stock_sand\0") && contains(terrain, b"stock_tree\0"));

    let deps = |path: &str| -> BTreeSet<&str> {
        let path = format!("shared/some_creator/{path}");
        let file = manifest.files.iter().find(|file| file.path == path);
        let deps = &file.unwrap().deps;
        deps.iter()
            .map(|dep| dep.strip_prefix("shared/some_creator/").unwrap_or(dep))
            .collect()
    };
    assert_eq!(
        deps("terrain/glade.trn"),
        BTreeSet::from([
            "abstract/terrain_surface/rock.iff",
            "appearance/moss.apt",
            "datatables/environment/glade.iff",
            "shader/moss.sht",
            "snapshot/glade.ws",
            "terrain/environment/glade.iff",
            "terrain/moss.tga",
        ])
    );
    assert_eq!(
        deps("appearance/mesh/plant.lod"),
        BTreeSet::from(["appearance/mesh/plant.msh"])
    );
    assert_eq!(
        deps("object/building/shared_hall.iff"),
        BTreeSet::from([
            "appearance/hall.pob",
            "interiorlayout/hall.ilf",
            "string/en/place/glade.stf",
        ])
    );

    // The name of a building is from the pack's table, and its key stays what it was, even though
    // the table of another text is the client's.
    let hall = &files["shared/some_creator/object/building/shared_hall.iff"];
    let own = b"objectName\0\x01\x01shared/some_creator/string/en/place/glade\0\x01glade\0";
    assert!(contains(hall, own));
    assert!(contains(hall, b"\x01\x01stock_d\0\x01glade\0"));

    // New templates are listed with the paths and checksums that a server can send.
    assert_eq!(manifest.templates.len(), 1);
    let template = &manifest.templates[0];
    assert_eq!(template.kind, ManifestTemplateKind::Building);
    assert_eq!(
        template.mounted_crc,
        swg_crc32_normalized("shared/some_creator/object/building/shared_hall.iff")
    );
}

/// Asks for files as the client does, and follows the two rules of `lookup` like a client that
/// streams.
#[test]
fn names_that_the_client_builds_lead_to_the_packs_files() {
    let files = files_of(&scene_pack());
    let terrain = terrain_scene_path(CREATOR, "terrain/glade.trn").unwrap();
    let base = terrain.rsplit('/').next().unwrap();
    let base = base.split('.').next().unwrap();
    let asked = [
        terrain.clone(),
        format!("snapshot/{base}.ws"),
        format!("terrain/environment/{base}.iff"),
        format!("datatables/environment/{base}.iff"),
        "appearance/sg+some_creator+moss.apt".into(),
        "shader/shared/some_creator/shader/moss.sht".into(),
        "terrain/shared/some_creator/terrain/moss.tga".into(),
        "appearance/shared/some_creator/appearance/mesh/plant.msh".into(),
        "string/de/shared/some_creator/string/en/place/glade.stf".into(),
    ];
    for name in asked {
        assert!(!files.contains_key(&name));
        let file = resolve_lookup(&name).unwrap();
        assert!(files.contains_key(&file), "{name} leads to {file}");
    }
}

/// The bytes of a number can read as a name. What a chunk's layout says is a number stays one.
#[test]
fn numbers_that_read_like_the_name_of_a_file_stay_numbers() {
    // The integer 49 is the text `1` and three zero bytes.
    const LOOKS_LIKE_A_NAME: [u8; 4] = *b"1\0\0\0";
    assert_eq!(i32::from_le_bytes(LOOKS_LIKE_A_NAME), 49);
    let number = LOOKS_LIKE_A_NAME.as_slice();
    let one = 1i32.to_le_bytes();
    let family = |shader: &[u8]| -> Vec<u8> {
        [
            number,
            b"ground\0",
            b"\0",
            &number[..3],
            number,
            number,
            &one,
            shader,
            number,
        ]
        .concat()
    };
    let river = |shader: &[u8]| -> Vec<u8> {
        [one.as_slice(), &number.repeat(13), shader, number].concat()
    };
    let height = |family: i32| [family.to_le_bytes(), one].concat();
    let terrain = |shader: &[u8]| {
        form(
            b"PTAT",
            &[
                versioned(b"SGRP", b"0006", b"SFAM", &family(shader)),
                form(
                    b"ARIV",
                    &[form(
                        b"0006",
                        &[form(b"DATA", &[chunk(b"DATA", &river(shader))])],
                    )],
                ),
                // Only numbers: nothing here is known to name a file.
                versioned(b"AHCN", b"0000", b"DATA", &height(49)),
            ],
        )
    };
    let mut pack = builder(CREATOR, "community.some_creator.shared.assets.numbers.v1");
    pack.add_file("terrain/glade.trn", terrain(b"1\0")).unwrap();
    pack.add_file("shader/1.sht", vec![1]).unwrap();
    let built = pack.build(&signer(CREATOR)).unwrap();
    let written = &files_of(&built)["shared/some_creator/terrain/glade.trn"];
    assert_eq!(
        written,
        &terrain(b"shared/some_creator/shader/1\0"),
        "the shader's name is the only thing that changes"
    );
}

/// The client adds the folder and the extension of a shader only to a name without them.
#[test]
fn a_shader_is_found_by_every_name_that_the_client_completes() {
    let ground = |shader: &str| {
        let family = [
            &1i32.to_le_bytes()[..],
            b"ground\0\0",
            &[0; 11],
            &1i32.to_le_bytes(),
            shader.as_bytes(),
            &[0; 5],
        ];
        versioned(b"SGRP", b"0006", b"SFAM", &family.concat())
    };
    let sprite = |shader: &str| {
        let sprite = [&[0; 32], shader.as_bytes(), b"\0"];
        iff(b"SPRT", b"0000", &sprite.concat())
    };
    let built = |shader: &str| {
        let mut pack = builder(CREATOR, "community.some_creator.shared.assets.shaders.v1");
        pack.add_file("shader/moss.sht", vec![1]).unwrap();
        pack.add_file("terrain/glade.trn", ground(shader)).unwrap();
        pack.add_file("appearance/leaf.spr", sprite(shader))
            .unwrap();
        let built = pack.build(&signer(CREATOR)).unwrap();
        let files = files_of(&built);
        ["terrain/glade.trn", "appearance/leaf.spr"].map(|path| {
            let path = format!("shared/some_creator/{path}");
            let manifest = &built.signed_manifest.manifest;
            let file = manifest.files.iter().find(|file| file.path == path);
            (files[&path].clone(), file.unwrap().deps.clone())
        })
    };

    let written = "shared/some_creator/shader/moss";
    let own = vec![format!("{written}.sht")];
    for name in ["shader/moss.sht", "moss", "moss.sht", "shader/moss"] {
        let expected = [ground(written), sprite(written)].map(|bytes| (bytes, own.clone()));
        assert_eq!(built(name), expected, "{name}");
    }
    let asked = format!("shader/{written}.sht");
    assert_eq!(resolve_lookup(&asked), Some(own[0].clone()));

    // The client's own shaders keep their names.
    for (name, deps) in [
        ("sand", vec![]),
        ("shader/sand.sht", vec!["shader/sand.sht".to_owned()]),
    ] {
        let expected = [ground(name), sprite(name)].map(|bytes| (bytes, deps.clone()));
        assert_eq!(built(name), expected, "{name}");
    }
    let listed = scan_iff_dependencies(&sprite("shader/sand.sht")).unwrap();
    assert_eq!(listed, ["shader/sand.sht"]);
}

/// The same for a file that has a value of its own type for every column or parameter.
#[test]
fn only_texts_of_datatables_and_templates_are_names() {
    let mut pack = builder(CREATOR, "community.some_creator.shared.assets.cells.v1");
    let path = "texture/a.dds";
    let mounted = "shared/some_creator/texture/a.dds";
    let number = i32::from_le_bytes(*b"a.dd");
    let template = |name: &str, base: &str| {
        let list = [
            b"appearanceFilename\0\x02\x02\0\0\0a.dd\x01".as_slice(),
            name.as_bytes(),
            b"\0a.dd\x01stock\0",
        ];
        let children = [
            form(b"DERV", &[chunk(b"XXXX", format!("{base}\0").as_bytes())]),
            chunk(b"XXXX", &list.concat()),
            chunk(b"XXXX", b"scale\0\x01a.dd"),
            chunk(b"XXXX", b"\x01PCCV"),
        ];
        form(b"SHOT", &[form(b"0007", &children)])
    };
    pack.add_file(path, vec![1]).unwrap();
    pack.add_file("datatables/a.iff", datatable(&[(number, path), (49, "a")]))
        .unwrap();
    pack.add_file(
        "object/static/shared_a.iff",
        template(path, "object/stock.iff"),
    )
    .unwrap();
    let files = files_of(&pack.build(&signer(CREATOR)).unwrap());
    assert_eq!(
        files["shared/some_creator/datatables/a.iff"],
        datatable(&[(number, mounted), (49, "a")])
    );
    assert_eq!(
        files["shared/some_creator/object/static/shared_a.iff"],
        template(mounted, "object/stock.iff")
    );
}

#[test]
fn a_name_where_the_layout_is_not_known_stops_the_build() {
    let build = |bytes: Vec<u8>| {
        let mut pack = builder(CREATOR, "community.some_creator.shared.assets.odd.v1");
        pack.add_file("texture/a.dds", vec![1]).unwrap();
        pack.add_file("misc/odd.iff", bytes).unwrap();
        pack.build(&signer(CREATOR))
    };
    let error = build(iff(b"ODD ", b"DATA", b"\x01\0\0Atexture\\A.dds\0")).unwrap_err();
    let expected = BuilderError::UnknownReference {
        path: "misc/odd.iff".into(),
        form: "ODD".into(),
        chunk: "DATA".into(),
        reference: "texture/a.dds".into(),
    };
    assert_eq!(error.to_string(), expected.to_string());
    build(iff(b"ODD ", b"DATA", b"\x01\0\0Atexture/stock.dds\0")).unwrap();
    // Object templates are not the only files with parameters, but only theirs are known.
    let parameter = |name: &str| chunk(b"XXXX", format!("{name}\0\x01texture/a.dds\0").as_bytes());
    let base = || form(b"DERV", &[chunk(b"XXXX", b"texture/a.dds\0")]);
    let odd = |children: &[Vec<u8>]| form(b"ODD ", &[form(b"0000", children)]);
    let template = |children: &[Vec<u8>]| form(b"SHOT", &[form(b"0000", children)]);
    for (bytes, around) in [
        (odd(&[parameter("appearanceFilename")]), "ODD"),
        (odd(&[parameter("anything")]), "ODD"),
        (odd(&[base()]), "DERV"),
        (odd(&[template(&[parameter("appearanceFilename")])]), "SHOT"),
        (template(&[odd(&[parameter("appearanceFilename")])]), "ODD"),
    ] {
        let error = build(bytes).unwrap_err();
        let expected = BuilderError::UnknownReference {
            path: "misc/odd.iff".into(),
            form: around.into(),
            chunk: "XXXX".into(),
            reference: "texture/a.dds".into(),
        };
        assert_eq!(error.to_string(), expected.to_string());
    }
    // A template around that of the class it extends, with a structure among its parameters.
    let structure = form(b"PCCV", &[form(b"0000", &[parameter("palettePathName")])]);
    let extended = template(&[base(), parameter("appearanceFilename"), structure]);
    let bytes = form(b"STOT", &[form(b"0000", &[extended])]);
    let files = files_of(&build(bytes).unwrap());
    let written = &files["shared/some_creator/misc/odd.iff"];
    let mounted = b"shared/some_creator/texture/a.dds\0";
    let uses = written.windows(mounted.len()).filter(|w| w == mounted);
    assert_eq!(uses.count(), 3);

    // A chunk that ends within what the client reads would crash it.
    let error = build(iff(b"SSHT", b"NAME", b"texture/a.dds")).unwrap_err();
    assert!(matches!(error, BuilderError::IffParse { .. }), "{error}");
}

#[test]
fn what_a_character_wears_or_holds_is_listed_as_wearable() {
    let mut pack = builder(CREATOR, "community.some_creator.shared.assets.outfit.v1");
    let expected = [
        (
            "object/creature/player/shared_a.iff",
            ManifestTemplateKind::Species,
        ),
        ("object/static/shared_a.iff", ManifestTemplateKind::Other),
        (
            "object/tangible/hair/human/shared_a.iff",
            ManifestTemplateKind::Wearable,
        ),
        (
            "object/tangible/wearables/hat/shared_a.iff",
            ManifestTemplateKind::Wearable,
        ),
        (
            "object/weapon/melee/sword/shared_a.iff",
            ManifestTemplateKind::Wearable,
        ),
    ];
    for (path, _) in expected {
        pack.add_file(path, form(b"SHOT", &[])).unwrap();
    }
    let built = pack.build(&signer(CREATOR)).unwrap();
    let templates = &built.signed_manifest.manifest.templates;
    let listed: Vec<_> = templates
        .iter()
        .map(|t| (&*t.canonical_path, t.kind))
        .collect();
    assert_eq!(listed, expected);
}

#[test]
fn a_pack_without_templates_still_has_a_hash_and_any_change_shows() {
    let sounds = |bytes: &[u8]| {
        let mut builder = builder(CREATOR, "community.some_creator.shared.assets.sounds.v1");
        builder.add_file("sound/bell.wav", bytes.to_vec()).unwrap();
        builder.build(&signer(CREATOR)).unwrap().signed_manifest
    };
    let (one, two) = (sounds(b"one").manifest, sounds(b"two").manifest);
    assert_eq!(one.catalog_hash(), None);
    assert_eq!(one.default_hash(), one.files_hash());
    assert!(one.matches_hash(&one.files_hash()) && !one.matches_hash(&two.files_hash()));

    let hat = |texture: &[u8]| {
        let built = wearable_pack("lowlight", "lowlight.shared.assets.hats.v1", texture);
        built.signed_manifest.manifest
    };
    let (red, blue) = (hat(b"red"), hat(b"blue"));
    assert_eq!(red.catalog_hash(), blue.catalog_hash());
    assert_ne!(red.files_hash(), blue.files_hash());
    assert!(red.matches_hash(&red.catalog_hash().unwrap()));
    assert_eq!(red.default_hash(), red.catalog_hash().unwrap());
}

/// A client can only create an object whose template its pack registers.
#[test]
fn a_template_that_is_registered_or_changed_shows_although_no_file_does() {
    use ManifestTemplateKind::{Other, Wearable};
    let path = "misc/lamp.iff";
    let pack = |kind: Option<ManifestTemplateKind>| {
        let mut builder = builder("lowlight", "lowlight.shared.assets.hats.v1");
        builder.add_file(path, form(b"SHOT", &[])).unwrap();
        if let Some(kind) = kind {
            builder.declare_template(path, kind).unwrap();
        }
        wearable_pack_from(builder, "lowlight", b"red")
    };
    let packs = [None, Some(Other), Some(Wearable)].map(pack);
    let manifests = packs.each_ref().map(|pack| &pack.signed_manifest.manifest);
    for (at, one) in manifests.iter().enumerate() {
        for other in &manifests[at + 1..] {
            assert_eq!(one.files, other.files);
            assert_ne!(one.templates, other.templates);
            assert_ne!(one.files_hash(), other.files_hash());
            assert_ne!(one.catalog_hash(), other.catalog_hash());
            for pinned in [other.files_hash(), other.catalog_hash().unwrap()] {
                assert!(!one.matches_hash(&pinned) && other.matches_hash(&pinned));
            }
        }
    }

    // The CRC by itself, and the order in which the templates are listed.
    let listed = manifests[1];
    let mut changed = listed.clone();
    changed.templates.reverse();
    assert_eq!(changed.files_hash(), listed.files_hash());
    changed.templates[0].mounted_crc ^= 1;
    assert_eq!(changed.catalog_hash(), listed.catalog_hash());
    assert_ne!(changed.files_hash(), listed.files_hash());

    // A mod reports both hashes of the version that it was made from.
    let (trust, table) = (trusting(&["lowlight"]), stock_table(&STOCK));
    for (pack, manifest) in packs.iter().zip(manifests) {
        let made = make_mod(&[pack], &trust, Some(&table)).unwrap();
        let claims = made.receipt.packs[0].claims.iter();
        let hashes: Vec<_> = claims
            .filter_map(|claim| claim.catalog_hash.clone())
            .collect();
        assert_eq!(
            hashes,
            [manifest.catalog_hash().unwrap(), manifest.files_hash()]
        );
    }
}

#[test]
fn names_that_do_not_fit_the_client_are_refused_when_building() {
    let long = "m".repeat(90);
    let mut pack = builder(CREATOR, "community.some_creator.shared.assets.long.v1");
    let family = format!("\x01\0\0\0\x01\0\0\0{long}\0");
    let terrain = iff(b"SGRP", b"SFAM", family.as_bytes());
    pack.add_file(format!("shader/{long}.sht"), vec![1])
        .unwrap();
    pack.add_file("terrain/glade.trn", terrain).unwrap();
    let error = pack.build(&signer(CREATOR)).unwrap_err();
    assert!(matches!(error, BuilderError::NameTooLong { .. }), "{error}");

    let mut pack = builder(CREATOR, "community.some_creator.shared.assets.long.v1");
    let path = format!("terrain/{}.trn", "g".repeat(208));
    pack.add_file(path, vec![1]).unwrap();
    let error = pack.build(&signer(CREATOR)).unwrap_err();
    assert!(matches!(error, BuilderError::Path(_)), "{error}");
}

/// The client's own list of object templates.
fn stock_table(names: &[&str]) -> Vec<u8> {
    form(b"CSTB", &[form(b"0000", &stock_table_chunks(names))])
}

/// Count, checksums, offsets and names, as the client reads them one after the other.
fn stock_table_chunks(names: &[&str]) -> [Vec<u8>; 4] {
    let mut entries: Vec<_> = names
        .iter()
        .map(|name| (swg_crc32_normalized(name), *name))
        .collect();
    entries.sort_unstable();
    let numbers =
        |numbers: Vec<u32>| -> Vec<u8> { numbers.into_iter().flat_map(u32::to_le_bytes).collect() };
    let mut strings = Vec::new();
    let mut offsets = Vec::new();
    for (_, name) in &entries {
        offsets.push(strings.len() as u32);
        strings.extend_from_slice(name.as_bytes());
        strings.push(0);
    }
    [
        chunk(b"DATA", &numbers(vec![entries.len() as u32])),
        chunk(
            b"CRCT",
            &numbers(entries.iter().map(|(crc, _)| *crc).collect()),
        ),
        chunk(b"STRT", &numbers(offsets)),
        chunk(b"STNG", &strings),
    ]
}

const TABLE: &str = "misc/object_template_crc_string_table.iff";
const STOCK: [&str; 3] = [
    "object/building/player/shared_player_house.iff",
    "object/creature/player/shared_human_male.iff",
    "object/tangible/wearables/robe/shared_robe_s01.iff",
];

fn make_mod(
    packs: &[&BuiltPack],
    trust: &ManifestTrustStore,
    table: Option<&[u8]>,
) -> Result<ModPack, ModPackError> {
    let mut builder = ModPackBuilder::new(ManifestVerifier::new(trust.clone()), NOW);
    for pack in packs {
        builder.add_pack(pack.signed_manifest.clone(), |bundle| {
            let chunk = pack.chunks.iter().find(|chunk| chunk.id == bundle.id);
            Ok::<_, ModPackError>(chunk.unwrap().bytes.clone())
        })?;
    }
    builder.build(table)
}

#[test]
fn a_mod_has_the_same_files_as_the_stream_under_every_name_the_client_uses() {
    let scene = scene_pack();
    let hats = wearable_pack("lowlight", "lowlight.shared.assets.hats.v1", b"red");
    let trust = trusting(&[CREATOR, "lowlight"]);
    let table = stock_table(&STOCK);
    let made = make_mod(&[&scene, &hats], &trust, Some(&table)).unwrap();
    let again = make_mod(&[&hats, &scene], &trust, Some(&table)).unwrap();
    assert_eq!(made, again, "the order of the packs makes no difference");

    let verifier = ManifestVerifier::new(trust.clone());
    let packs = verify_mod(&made.archive, &made.receipt, Some(&table), &verifier, NOW).unwrap();
    assert_eq!(packs, made.receipt.packs);
    let ids: Vec<_> = packs.iter().map(|p| (&*p.pack_id, &*p.publisher)).collect();
    assert_eq!(
        ids,
        [
            ("community.some_creator.shared.assets.glade.v1", CREATOR),
            ("lowlight.shared.assets.hats.v1", "lowlight"),
        ]
    );
    for (pack, built) in packs.iter().zip([&scene, &hats]) {
        let manifest = &built.signed_manifest.manifest;
        let hashes: Vec<_> = pack
            .claims
            .iter()
            .map(|claim| claim.catalog_hash.clone().unwrap())
            .collect();
        assert_eq!(
            hashes,
            [manifest.catalog_hash().unwrap(), manifest.files_hash()]
        );
    }

    let archive = Archive::open(&made.archive);
    let mut names = BTreeSet::from([TABLE.to_owned()]);
    for built in [&scene, &hats] {
        let prefix = &built.signed_manifest.manifest.namespace_prefix;
        for (path, bytes) in files_of(built) {
            assert_eq!(archive.read(&path), bytes, "{path}");
            for name in lookup_names(prefix, path.strip_prefix(prefix).unwrap()) {
                assert_eq!(archive.read(&name), bytes, "{name}");
                names.insert(name);
            }
            names.insert(path);
        }
    }
    let all: BTreeSet<_> = archive.names().collect();
    assert_eq!(all, names, "nothing else is in the mod");
    assert!(names.contains("snapshot/sg+some_creator+glade.ws"));

    // The client's list of templates is the same with the new ones added.
    let listed = archive.read(TABLE);
    let hall = "shared/some_creator/object/building/shared_hall.iff";
    let hat = "shared/lowlight/object/tangible/wearables/hat/shared_hat.iff";
    assert_eq!(listed, stock_table(&[&STOCK[..], &[hall, hat]].concat()));

    // A mod made from the list of an earlier mod has only its own additions.
    let later = make_mod(&[&hats], &trust, Some(&listed)).unwrap();
    let expected = stock_table(&[&STOCK[..], &[hat]].concat());
    assert_eq!(Archive::open(&later.archive).read(TABLE), expected);
}

/// The smallest reader of an archive, independent of the crate's own.
struct Archive(BTreeMap<String, Vec<u8>>);

impl Archive {
    fn open(bytes: &[u8]) -> Self {
        use std::io::Read as _;
        let inflate = |bytes: &[u8]| {
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(bytes)
                .read_to_end(&mut out)
                .unwrap();
            out
        };
        let number = |bytes: &[u8], index: usize| {
            u32::from_le_bytes(bytes[index * 4..][..4].try_into().unwrap()) as usize
        };
        let block = |at: usize, compressor: usize, stored: usize, size: usize| match compressor {
            0 => (bytes[at..][..size].to_vec(), at + size),
            2 => (inflate(&bytes[at..][..stored]), at + stored),
            other => panic!("compressor {other}"),
        };
        let header = |index| number(bytes, index);
        let count = header(2);
        let (toc, toc_end) = block(header(3), header(4), header(5), count * 24);
        let (names, end) = block(toc_end, header(6), header(7), header(8));
        assert_eq!(end, bytes.len());
        let mut files = BTreeMap::new();
        let mut last = (0, String::new());
        for entry in toc.chunks_exact(24) {
            let name = &names[number(entry, 5)..];
            let end = name.iter().position(|&byte| byte == 0).unwrap();
            let name = String::from_utf8(name[..end].to_vec()).unwrap();
            let key = (number(entry, 0), name.clone());
            assert!(last < key, "the client could not find {name}");
            assert_eq!(key.0, swg_crc32_normalized(&name) as usize);
            last = key;
            let at = number(entry, 2);
            let size = number(entry, 1);
            let (contents, _) = block(at, number(entry, 3), number(entry, 4), size);
            assert_eq!(contents.len(), size);
            files.insert(name, contents);
        }
        assert_eq!(files.len(), count);
        Self(files)
    }

    fn read(&self, name: &str) -> Vec<u8> {
        self.0.get(name).unwrap_or_else(|| panic!("{name}")).clone()
    }

    fn names(&self) -> impl Iterator<Item = String> + '_ {
        self.0.keys().cloned()
    }
}

#[test]
fn a_mod_that_is_not_what_was_published_is_not_reported_as_installed() {
    let table = stock_table(&STOCK);
    let trust = trusting(&[CREATOR, "lowlight"]);
    let verifier = ManifestVerifier::new(trust.clone());
    let red = wearable_pack("lowlight", "lowlight.shared.assets.hats.v1", b"red");
    let blue = wearable_pack("lowlight", "lowlight.shared.assets.hats.v1", b"blue");
    let (red_mod, blue_mod) = (
        make_mod(&[&red], &trust, Some(&table)).unwrap(),
        make_mod(&[&blue], &trust, Some(&table)).unwrap(),
    );
    let check = |archive: &[u8], receipt, table: &[u8]| {
        verify_mod(archive, receipt, Some(table), &verifier, NOW)
    };

    // Same templates, other contents.
    let error = check(&blue_mod.archive, &red_mod.receipt, &table).unwrap_err();
    assert!(matches!(error, ModPackError::ChangedFile { .. }), "{error}");

    // An archive with more than its receipt says, and one with less.
    let scene = scene_pack();
    let both = make_mod(&[&red, &scene], &trust, Some(&table)).unwrap();
    let error = check(&both.archive, &red_mod.receipt, &table).unwrap_err();
    assert!(matches!(error, ModPackError::UnknownFile(_)), "{error}");
    let error = check(&red_mod.archive, &both.receipt, &table).unwrap_err();
    assert!(matches!(error, ModPackError::MissingFile { .. }), "{error}");

    // A list of templates made for another client.
    let newer = stock_table(&[&STOCK[..], &["object/shared_new.iff"]].concat());
    let error = check(&red_mod.archive, &red_mod.receipt, &newer).unwrap_err();
    assert!(
        matches!(error, ModPackError::WrongTemplateTable(_)),
        "{error}"
    );

    // A receipt that somebody else signed, or changed.
    let stranger = ManifestVerifier::new(trusting(&[CREATOR]));
    let unknown = verify_mod(&red_mod.archive, &red_mod.receipt, None, &stranger, NOW);
    assert!(matches!(unknown, Err(ModPackError::Manifest(_))));
    let mut receipt = red_mod.receipt.clone();
    receipt.manifests[0].manifest.files[0].sha256 = "0".repeat(64);
    let error = check(&red_mod.archive, &receipt, &table).unwrap_err();
    assert!(matches!(error, ModPackError::Manifest(_)), "{error}");

    // The summary for people proves nothing.
    let mut receipt = red_mod.receipt.clone();
    receipt.packs[0].pack_id = "lowlight.shared.assets.other.v1".into();
    let packs = check(&red_mod.archive, &receipt, &table).unwrap();
    assert_eq!(packs, red_mod.receipt.packs);

    // A receipt for an archive that has the same files and is not the same.
    let mut receipt = red_mod.receipt.clone();
    receipt.archive_sha256 = blue_mod.receipt.archive_sha256.clone();
    let error = check(&red_mod.archive, &receipt, &table).unwrap_err();
    assert_eq!(error, ModPackError::WrongArchive);

    // Bytes that are damaged anywhere.
    for at in (0..red_mod.archive.len()).step_by(7) {
        let mut damaged = red_mod.archive.clone();
        damaged[at] ^= 0x20;
        assert!(
            check(&damaged, &red_mod.receipt, &table).is_err(),
            "at {at}"
        );
    }
}

#[test]
fn a_list_of_templates_that_the_client_could_not_search_is_refused() {
    let trust = trusting(&["lowlight"]);
    let hats = wearable_pack("lowlight", "lowlight.shared.assets.hats.v1", b"red");
    let [count, checksums, offsets, strings] = stock_table_chunks(&STOCK);
    let table = |chunks: &[&Vec<u8>]| {
        let chunks: Vec<_> = chunks.iter().map(|&chunk| chunk.clone()).collect();
        form(b"CSTB", &[form(b"0000", &chunks)])
    };
    let make = |table: &[u8]| make_mod(&[&hats], &trust, Some(table));
    let sound = table(&[&count, &checksums, &offsets, &strings]);
    let made = make(&sound).unwrap();

    // The payload starts after tag and size.
    let edited = |chunk: &Vec<u8>, edit: fn(&mut [u8])| {
        let mut chunk = chunk.clone();
        edit(&mut chunk[8..]);
        chunk
    };
    let swap_first_two = |numbers: &mut [u8]| {
        let (first, second) = numbers.split_at_mut(4);
        first.swap_with_slice(&mut second[..4]);
    };
    let swapped_checksums = edited(&checksums, swap_first_two);
    let swapped_offsets = edited(&offsets, swap_first_two);
    let one_less = edited(&count, |count| count[0] -= 1);
    let two_counts = chunk(b"DATA", &[&count[8..], &count[8..]].concat());
    let odd_checksums = chunk(b"CRCT", &[&checksums[8..], b"\0"].concat());
    let first_twice = edited(&checksums, |numbers| numbers.copy_within(..4, 4));

    let bad = [
        // Every checksum still has its own name, but a binary search misses them.
        (
            "order",
            table(&[&count, &swapped_checksums, &swapped_offsets, &strings]),
        ),
        ("order", table(&[&count, &first_twice, &offsets, &strings])),
        (
            "another name",
            table(&[&count, &checksums, &swapped_offsets, &strings]),
        ),
        (
            "in this order",
            table(&[&count, &offsets, &checksums, &strings]),
        ),
        (
            "in this order",
            table(&[&count, &checksums, &offsets, &strings, &count]),
        ),
        ("in this order", table(&[&count, &checksums, &offsets])),
        (
            "lengths",
            table(&[&one_less, &checksums, &offsets, &strings]),
        ),
        (
            "lengths",
            table(&[&count, &odd_checksums, &offsets, &strings]),
        ),
        (
            "one number",
            table(&[&two_counts, &checksums, &offsets, &strings]),
        ),
    ];
    let verifier = ManifestVerifier::new(trust.clone());
    for (problem, table) in bad {
        let built = make(&table).unwrap_err();
        let checked = verify_mod(&made.archive, &made.receipt, Some(&table), &verifier, NOW);
        for error in [built, checked.unwrap_err()] {
            let ModPackError::InvalidTemplateTable(reason) = error else {
                panic!("{error}");
            };
            assert!(reason.contains(problem), "{reason} instead of {problem}");
        }
    }
}

#[test]
fn packs_that_do_not_fit_together_make_no_mod() {
    let trust = trusting(&["lowlight"]);
    let table = stock_table(&STOCK);
    let one = wearable_pack("lowlight", "lowlight.shared.assets.hats.v1", b"red");
    let two = wearable_pack("lowlight", "lowlight.shared.assets.hats.v2", b"blue");
    let same = wearable_pack("lowlight", "lowlight.shared.assets.hats.v3", b"red");
    let error = make_mod(&[&one, &two], &trust, Some(&table)).unwrap_err();
    assert!(
        matches!(error, ModPackError::ConflictingFile { .. }),
        "{error}"
    );
    assert!(make_mod(&[&one, &same], &trust, Some(&table)).is_ok());
    let error = make_mod(&[&one, &one], &trust, Some(&table)).unwrap_err();
    assert!(matches!(error, ModPackError::DuplicatePack(_)), "{error}");
    let error = make_mod(&[&one], &trust, None).unwrap_err();
    assert_eq!(error, ModPackError::NeedsTemplateTable);
    let error = make_mod(&[&one], &trust, Some(b"not a table")).unwrap_err();
    assert!(
        matches!(error, ModPackError::InvalidTemplateTable(_)),
        "{error}"
    );
    assert_eq!(
        make_mod(&[], &trust, None).unwrap_err(),
        ModPackError::NoPacks
    );
    let error = make_mod(&[&one], &trusting(&[CREATOR]), Some(&table)).unwrap_err();
    assert!(matches!(error, ModPackError::Manifest(_)), "{error}");

    // No template, no list of templates.
    let mut sounds = builder("lowlight", "lowlight.shared.assets.sounds.v1");
    sounds.add_file("sound/bell.wav", vec![1]).unwrap();
    let sounds = sounds.build(&signer("lowlight")).unwrap();
    let made = make_mod(&[&sounds], &trust, None).unwrap();
    let names: Vec<_> = Archive::open(&made.archive).names().collect();
    assert_eq!(names, ["shared/lowlight/sound/bell.wav"]);

    // A chunk that is not the published one.
    let verifier = ManifestVerifier::new(trust);
    let mut builder = ModPackBuilder::new(verifier, NOW);
    let added = builder.add_pack(one.signed_manifest.clone(), |_| {
        Ok::<_, ModPackError>(b"something else".to_vec())
    });
    assert!(matches!(added, Err(ModPackError::Archive(_))));
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let name = format!("sg-real-files-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Streaming {
    server: DevAssetServer,
    settler: AssetSettler,
    root: TempDir,
    cache: TempDir,
}

impl Streaming {
    async fn start(name: &str) -> Self {
        let root = TempDir::new(&format!("{name}-server"));
        let cache = TempDir::new(&format!("{name}-cache"));
        let server = DevAssetServer::bind_loopback(&root.0).await.unwrap();
        let policy = FetchPolicy::default().with_allow_loopback_http(true);
        let settler = AssetSettler::new(
            AssetCache::open(CacheConfig::new(&cache.0)).unwrap(),
            AssetFetcher::new(policy).unwrap(),
        );
        Self {
            server,
            settler,
            root,
            cache,
        }
    }

    fn blobs_url(&self) -> String {
        format!("{}/blobs", self.server.base_url())
    }

    fn publish(&self, name: &str, built: &BuiltPack) -> StreamManifestDescriptor {
        DevAssetServer::stage_built_pack(&self.root.0, name, built).unwrap();
        let manifest = &built.signed_manifest.manifest;
        StreamManifestDescriptor {
            pack_id: manifest.asset_pack_id.as_str().into(),
            manifest_url: self.server.manifest_url(name),
            signature: built.signed_manifest.signature.clone(),
            origin_galaxy_id: Some(manifest.origin_galaxy_id.clone()),
        }
    }

    fn hats(&self, publisher: &str, pack_id: &str, texture: &[u8]) -> StreamManifestDescriptor {
        let builder = builder_for(publisher, pack_id, &self.blobs_url());
        self.publish(pack_id, &wearable_pack_from(builder, publisher, texture))
    }
}

#[tokio::test]
async fn optional_packs_come_along_when_they_can_and_never_stop_an_entry() {
    let streaming = Streaming::start("optional").await;
    let pack_id = "community.some_creator.shared.assets.glade.v1";
    let scene = scene_pack_from(builder_for(CREATOR, pack_id, &streaming.blobs_url()));
    let required = streaming.publish("glade", &scene);
    let good = streaming.hats("lowlight", "lowlight.shared.assets.hats.v1", b"red");
    let clashing = streaming.hats("lowlight", "lowlight.shared.assets.hats.v2", b"blue");
    let untrusted = streaming.hats("stranger", "stranger.shared.assets.hats.v1", b"green");
    let mut missing = good.clone();
    missing.pack_id = "lowlight.shared.assets.gone.v1".into();
    missing.manifest_url = streaming.server.manifest_url("gone");

    let trust = trusting(&[CREATOR, "lowlight"]);
    let descriptors = [
        missing.clone(),
        good.clone(),
        clashing.clone(),
        untrusted.clone(),
        required.clone(),
    ];
    let seen: Arc<Mutex<Vec<u32>>> = Arc::default();
    let report = Arc::clone(&seen);
    let optional = [&missing, &good, &clashing, &untrusted].map(|d| d.pack_id.clone());
    let options = SettleOptions::default()
        .with_now_unix(NOW)
        .with_optional_packs(optional)
        .with_progress_callback(Arc::new(move |progress| {
            report.lock().unwrap().push(progress.percent);
        }));
    let deadline = Duration::from_secs(20);
    let settled = streaming
        .settler
        .settle_with_options(&descriptors, &trust, deadline, options)
        .await
        .unwrap();
    let ids: Vec<_> = settled.packs.iter().map(|pack| &*pack.pack_id).collect();
    assert_eq!(ids, [pack_id, "lowlight.shared.assets.hats.v1"]);
    let stats = streaming.settler.cache().stats();
    assert_eq!(stats.active_leases, 1, "one lease holds all");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.is_sorted(), "{seen:?}");
    assert_eq!(seen.iter().filter(|&&percent| percent == 100).count(), 1);
    assert_eq!(seen.last(), Some(&100));
    assert!(streaming.settler.release_lease(settled.lease_id));
    assert_eq!(streaming.settler.cache().stats().active_leases, 0);

    // Without a required pack nobody enters, whatever else there is.
    let mut gone = required.clone();
    gone.manifest_url = streaming.server.manifest_url("gone");
    gone.pack_id = "community.some_creator.shared.assets.other.v1".into();
    let options = SettleOptions::default()
        .with_now_unix(NOW)
        .with_optional_packs([good.pack_id.clone()]);
    let failed = streaming
        .settler
        .settle_with_options(&[gone, good.clone()], &trust, deadline, options)
        .await;
    assert!(matches!(failed, Err(SettleError::Fetch(_))), "{failed:?}");
    assert_eq!(streaming.settler.cache().stats().active_leases, 0);

    // Only optional packs, none of which can be had.
    let options = SettleOptions::default()
        .with_now_unix(NOW)
        .with_optional_packs([missing.pack_id.clone()]);
    let nothing = streaming
        .settler
        .settle_with_options(&[missing], &trust, deadline, options)
        .await
        .unwrap();
    assert!(nothing.packs.is_empty() && nothing.lease_id == 0);
    streaming.server.shutdown().await;
}

#[tokio::test]
async fn a_slow_optional_pack_leaves_time_to_enter() {
    let streaming = Streaming::start("slow").await;
    let required = streaming.hats("lowlight", "lowlight.shared.assets.hats.v1", b"red");
    // A host that accepts and never answers.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = silent.local_addr().unwrap();
    let mut slow = required.clone();
    slow.pack_id = "lowlight.shared.assets.slow.v1".into();
    slow.manifest_url = format!("http://{address}/manifest.json");
    let options = SettleOptions::default()
        .with_now_unix(NOW)
        .with_optional_packs([slow.pack_id.clone()]);
    let settled = streaming
        .settler
        .settle_with_options(
            &[required, slow],
            &trusting(&["lowlight"]),
            Duration::from_secs(3),
            options,
        )
        .await
        .unwrap();
    assert_eq!(settled.packs.len(), 1);
    streaming.server.shutdown().await;
}

/// Another client on this machine can hold the cache's lock at any time.
#[tokio::test]
async fn a_locked_cache_costs_the_optional_packs_and_not_the_entry() {
    let streaming = Streaming::start("locked").await;
    let publishers = ["lowlight", "one"];
    let packs = publishers.map(|publisher| {
        let id = format!("{publisher}.shared.assets.hats.v1");
        streaming.hats(publisher, &id, publisher.as_bytes())
    });
    let lock_path = streaming.cache.0.join(".cache.mutate.lock");
    let held: Arc<Mutex<Option<std::fs::File>>> = Arc::default();
    let sibling = Arc::clone(&held);
    let options = SettleOptions::default()
        .with_now_unix(NOW)
        .with_optional_packs([packs[1].pack_id.clone()])
        .with_progress_callback(Arc::new(move |progress| {
            // Both packs are here, each with its own lease.
            if progress.percent == 99 {
                let open = std::fs::File::options()
                    .read(true)
                    .write(true)
                    .open(&lock_path);
                let lock = open.unwrap();
                lock.lock().unwrap();
                sibling.lock().unwrap().get_or_insert(lock);
            }
        }));
    let deadline = Duration::from_secs(6);
    let started = Instant::now();
    let settled = streaming
        .settler
        .settle_with_options(&packs, &trusting(&publishers), deadline, options)
        .await
        .unwrap();
    let took = started.elapsed();
    assert!(held.lock().unwrap().take().is_some());
    let ids: Vec<_> = settled.packs.iter().map(|pack| &*pack.pack_id).collect();
    assert_eq!(ids, ["lowlight.shared.assets.hats.v1"]);
    assert!(
        took < deadline * 2 / 3,
        "{took:?} leaves too little to load"
    );

    // What was settled first is still held, and nothing else.
    let cache = streaming.settler.cache();
    assert_eq!(cache.stats().active_leases, 1);
    assert!(streaming.settler.release_lease(settled.lease_id));
    assert_eq!(cache.stats().active_leases, 0);
    streaming.server.shutdown().await;
}

/// Serves the files below `root` slowly, and counts the requests that it answers at the same time.
async fn slow_host(root: PathBuf) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let most: Arc<AtomicUsize> = Arc::default();
    let counted = Arc::clone(&most);
    tokio::spawn(async move {
        let running: Arc<AtomicUsize> = Arc::default();
        while let Ok((mut stream, _)) = listener.accept().await {
            let (root, running) = (root.clone(), Arc::clone(&running));
            let most = Arc::clone(&counted);
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                most.fetch_max(running.fetch_add(1, SeqCst) + 1, SeqCst);
                tokio::time::sleep(Duration::from_millis(100)).await;
                let request = String::from_utf8(request).unwrap();
                let path = request.split(' ').nth(1).unwrap().trim_start_matches('/');
                let body = std::fs::read(root.join(path)).unwrap();
                let length = body.len();
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
                );
                running.fetch_sub(1, SeqCst);
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            });
        }
    });
    (url, most)
}

#[tokio::test]
async fn all_packs_of_an_entry_share_one_limit_on_downloads() {
    let streaming = Streaming::start("limit").await;
    let (host, most) = slow_host(streaming.root.0.clone()).await;
    let publishers = ["lowlight", "one", "two", "three", "four"];
    let packs = publishers.map(|publisher| {
        let id = format!("{publisher}.shared.assets.hats.v1");
        let builder = builder_for(publisher, &id, &format!("{host}/blobs"));
        let texture = publisher.as_bytes();
        streaming.publish(&id, &wearable_pack_from(builder, publisher, texture))
    });
    let mut options = SettleOptions::default()
        .with_now_unix(NOW)
        .with_optional_packs(packs[1..].iter().map(|pack| pack.pack_id.clone()));
    options.max_concurrent_downloads = Some(1);
    let deadline = Duration::from_secs(20);
    let settled = streaming
        .settler
        .settle_with_options(&packs, &trusting(&publishers), deadline, options)
        .await
        .unwrap();
    assert_eq!(settled.packs.len(), packs.len());
    assert_eq!(most.load(SeqCst), 1);
    streaming.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_entry_that_ends_before_its_optional_packs_are_collected_leaves_no_lease() {
    let streaming = Streaming::start("cancelled").await;
    let publishers = ["lowlight", "one", "two"];
    let packs = publishers.map(|publisher| {
        let id = format!("{publisher}.shared.assets.hats.v1");
        streaming.hats(publisher, &id, publisher.as_bytes())
    });
    let cache = streaming.settler.cache().clone();
    let all_leased = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&all_leased);
    let options = SettleOptions::default()
        .with_now_unix(NOW)
        .with_optional_packs(packs[1..].iter().map(|pack| pack.pack_id.clone()))
        .with_progress_callback(Arc::new(move |progress| {
            // The required pack and one optional one are here, and the other is on its way.
            if progress.percent < 66 {
                return;
            }
            let patience = Instant::now() + Duration::from_secs(10);
            while cache.stats().active_leases < 3 && Instant::now() < patience {
                std::thread::sleep(Duration::from_millis(5));
            }
            seen.store(cache.stats().active_leases == 3, SeqCst);
            // Give the task time to end after it has its lease.
            std::thread::sleep(Duration::from_millis(200));
            panic!("the game ends the entry");
        }));
    let settler = streaming.settler.clone();
    let entry = tokio::spawn(async move {
        let trust = trusting(&publishers);
        settler
            .settle_with_options(&packs, &trust, Duration::from_secs(30), options)
            .await
    });
    assert!(entry.await.unwrap_err().is_panic());
    assert!(all_leased.load(SeqCst));
    assert_eq!(streaming.settler.cache().stats().active_leases, 0);
    streaming.server.shutdown().await;
}
