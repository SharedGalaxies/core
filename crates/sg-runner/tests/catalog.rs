//! Catalogs built from invented tables and headers in the shapes that engines have them.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sg_assets::swg_crc32_normalized;
use sg_runner::*;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

fn restoration() -> CatalogSnapshot {
    let catalog = source::soe("restoration", &fixture("restoration")).unwrap();
    CatalogSnapshot::new(catalog).unwrap()
}

fn core3() -> CatalogSnapshot {
    let catalog = source::core3("core3", &fixture("core3")).unwrap();
    CatalogSnapshot::new(catalog).unwrap()
}

/// The longest name of the fixtures, with 64 bytes.
const LONG: &str = "festival_lantern_keeper_blessing_of_the_seven_lowland_harbours_9";

#[test]
fn restoration_symbols_have_the_metadata_of_its_tables() {
    let catalog = restoration();
    let buff = &catalog.buffs["ember_ward"];
    assert_eq!(buff.crc, swg_crc32_normalized("ember_ward"));
    assert_eq!((buff.duration, buff.debuff), (Some(2.0), Some(false)));
    assert_eq!(buff.icon.as_deref(), Some("buffs.ember_ward"));
    assert_eq!(buff.display_name.as_deref(), Some("Ember Ward"));
    let description = "Warm embers circle you and turn blows aside.";
    assert_eq!(buff.description.as_deref(), Some(description));
    assert_eq!(buff.effects.len(), 1);
    assert_eq!(buff.effects[0].name, "ember_ward");
    // The table leaves both to the default of the column.
    assert_eq!(buff.native["STATE"], "STATE_NONE");
    assert_eq!(buff.native["AUDIENCE"], "group");

    let dazzled = &catalog.buffs["dazzled"];
    assert_eq!((dazzled.duration, dazzled.debuff), (Some(-1.0), Some(true)));
    assert_eq!(dazzled.effects[1].value, 12.5);
    let command = &catalog.commands["ember_ward"];
    assert_eq!(command.cooldown, Some(90.0));
    assert_eq!(command.native["scriptHook"], "raiseEmberWard");
    assert_eq!(catalog.commands["quickStep"].cooldown, Some(1.0));
    let skill = &catalog.skills["lamplighter_keeper"];
    assert_eq!(skill.parent.as_deref(), Some("lamplighter_basic"));
    assert_eq!(skill.commands, ["ember_ward", "quickStep"]);
    assert_eq!(skill.skill_mods["night_vision"], 15.0);
    assert_eq!(catalog.states["Dazzled"].bit, 5);
    assert!(!catalog.states.contains_key("Nothing"));
    assert_eq!(
        catalog.templates.keys().collect::<Vec<_>>(),
        [
            "appearance/pt_dazzled.prt",
            "appearance/pt_dust.prt",
            "clienteffect/quick_step.cef"
        ]
    );
    assert_eq!(
        catalog.tables["datatables/buff/buff.iff"].columns[0],
        "NAME"
    );
}

#[test]
fn unusual_names_are_kept_as_the_engine_has_them() {
    let catalog = restoration();
    assert_eq!(LONG.len(), 64);
    for name in [
        LONG,
        "lantern_echo_1|lantern_glow_1",
        "bare_minimum",
        "QUICKstep",
    ] {
        let symbol = catalog.symbol(SymbolKind::Buffs, name).unwrap();
        assert_eq!(symbol.crc, swg_crc32_normalized(&name.to_lowercase()));
        assert_eq!(catalog.buff_with_crc(symbol.crc).unwrap().0, name);
    }
    // Two rows whose names differ only in case are one buff, and the later one counts.
    assert!(!catalog.buffs.contains_key("quickStep"));
    assert_eq!(catalog.buffs["QUICKstep"].duration, Some(50.0));
    // A row that ends early has the defaults, and no text or icon.
    let bare = &catalog.buffs["bare_minimum"];
    assert_eq!((bare.duration, bare.debuff), (Some(0.0), Some(false)));
    assert_eq!((&bare.icon, &bare.display_name), (&None, &None));
}

#[test]
fn core3_symbols_come_from_its_source_and_say_what_it_does_not_know() {
    let catalog = core3();
    let buff = &catalog.buffs["MEDIC_STEADY_HAND"];
    assert_eq!(buff.crc, 0x7A3B_19C4);
    assert_eq!((buff.duration, &buff.icon), (None, &None));
    assert_eq!(catalog.buffs["MEDIC_SHORT"].crc, 0x0003_C5F1);
    let command = &catalog.commands["steadyhand"];
    assert_eq!(command.native["duration"], 20.0);
    assert_eq!(command.native["strain"], 120.0);
    assert_eq!(command.native["mode"], "SINGLE_MODE");
    let squint = &catalog.commands["squint"].native;
    assert_eq!(
        (&squint["drift"], &squint["range"]),
        (&(-0.25).into(), &(-1.0).into())
    );
    assert!(!squint.contains_key("limbs"));
    assert_eq!(catalog.commands.len(), 2);
    assert!(catalog
        .templates
        .contains_key("clienteffect/steady_hand.cef"));
    assert_eq!(catalog.states["DAZZLED"].bit, 5);
    assert_eq!(catalog.states["FARSIGHTED"].bit, 32);
    assert!(catalog.skills.is_empty());

    // The CRCs that a header writes down are those that are computed here.
    let computed = catalog.buffs.iter().filter(|(name, buff)| {
        name.starts_with("TRADE_BUFF_") && buff.crc == swg_crc32_normalized(name)
    });
    assert_eq!(computed.count(), 3);
}

#[test]
fn a_catalog_is_known_by_the_bytes_that_its_engine_wrote() {
    let catalog = restoration();
    let dump = catalog.to_dump();
    assert_eq!(CatalogSnapshot::from_dump(&dump).unwrap(), catalog);

    let text = String::from_utf8(dump).unwrap();
    let changed = text.replace("buffs.ember_ward", "buffs.amber_ward");
    let error = CatalogSnapshot::from_dump(changed.as_bytes()).unwrap_err();
    assert!(matches!(error, CatalogError::Digest { .. }), "{error}");

    let mut other = Catalog::clone(&catalog);
    other.buffs.remove("ember_ward");
    assert_ne!(
        CatalogSnapshot::new(other.clone()).unwrap().digest(),
        catalog.digest()
    );
    other.schema_version = 2;
    assert_eq!(CatalogSnapshot::new(other), Err(CatalogError::Schema(2)));
}

/// An engine hashes the bytes that it writes, whatever white space these have.
#[test]
fn the_digest_is_of_the_second_line_without_its_line_break_and_of_nothing_less() {
    use sha2::{Digest, Sha256};
    let catalog = restoration();
    let dump = catalog.to_dump();
    let json = dump.split(|byte| *byte == b'\n').nth(1).unwrap();
    let dumped = |body: &[u8], ending: &str| {
        let hash = Sha256::digest(body);
        let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        let digest = format!("sha256:{hex}");
        let mut dump = format!("{{\"catalog_digest\":\"{digest}\"}}{ending}").into_bytes();
        dump.extend_from_slice(body);
        dump.extend_from_slice(ending.as_bytes());
        (dump, digest)
    };
    for body in [json.to_vec(), [b" \t", json, b"  \t"].concat()] {
        for ending in ["\n", "\r\n"] {
            let (dump, digest) = dumped(&body, ending);
            let read = CatalogSnapshot::from_dump(&dump).unwrap();
            assert_eq!(read.digest(), digest);
            assert_eq!(read.buffs, catalog.buffs);
            assert_eq!(CatalogSnapshot::from_dump(&read.to_dump()).unwrap(), read);
        }
        // The last line needs no line break.
        let (dump, digest) = dumped(&body, "\n");
        let read = CatalogSnapshot::from_dump(&dump[..dump.len() - 1]).unwrap();
        assert_eq!(read.digest(), digest);
    }
    // White space that the engine did not hash is a change like any other.
    let (mut dump, _) = dumped(json, "\n");
    dump.insert(dump.len() - 1, b' ');
    let error = CatalogSnapshot::from_dump(&dump).unwrap_err();
    assert!(matches!(error, CatalogError::Digest { .. }), "{error}");
    let (mut dump, _) = dumped(json, "\n");
    dump.extend_from_slice(b"{}\n");
    let error = CatalogSnapshot::from_dump(&dump).unwrap_err();
    assert!(matches!(error, CatalogError::Malformed(_)), "{error}");
}

#[test]
fn what_an_engine_says_of_attributes_postures_and_buff_effects_is_kept() {
    let mut catalog = Catalog::clone(&restoration());
    catalog.attributes.insert("health".into(), 0);
    catalog.postures.insert("sitting".into(), 8);
    let kind = BuffEffectKind {
        kind: "skill".into(),
        subtype: "aim".into(),
        ..Default::default()
    };
    catalog.buff_effects.insert("aim_penalty".into(), kind);
    let sealed = CatalogSnapshot::new(catalog).unwrap();
    let read = CatalogSnapshot::from_dump(&sealed.to_dump()).unwrap();
    assert_eq!(read, sealed);
    assert_eq!(read.postures["sitting"], 8);
    assert_eq!(read.buff_effects["aim_penalty"].subtype, "aim");
}

/// A Catalog as large as that of a real engine: about 10 MB, with 2,400 buffs, 2,500 commands, 2,900
/// skills and 64,000 templates.
#[test]
fn a_catalog_of_ten_megabytes_is_read() {
    let mut catalog = Catalog {
        origin_id: "large".into(),
        schema_version: CATALOG_SCHEMA_VERSION,
        ..Catalog::default()
    };
    let native = |index: usize| {
        let columns = (0..30).map(|column| (format!("COLUMN_{column}"), (index * column).into()));
        columns.collect()
    };
    for index in 0..2_400 {
        let name = format!("invented_buff_{index}");
        let buff = Buff {
            crc: swg_crc32_normalized(&name),
            duration: Some(index as f64),
            native: native(index),
            ..Buff::default()
        };
        catalog.buffs.insert(name, buff);
        let name = format!("inventedCommand{index}");
        let command = Command {
            crc: swg_crc32_normalized(&name),
            native: native(index),
            ..Command::default()
        };
        catalog.commands.insert(name, command);
        let skill = Skill {
            native: native(index),
            ..Skill::default()
        };
        catalog
            .skills
            .insert(format!("invented_skill_{index}"), skill);
    }
    for index in 0..64_000 {
        let path =
            format!("object/tangible/invented/some/folder/of/things/shared_thing_{index}.iff");
        let crc = swg_crc32_normalized(&path);
        catalog.templates.insert(path, Template { crc });
    }
    let dump = CatalogSnapshot::new(catalog).unwrap().to_dump();
    assert!(dump.len() > 9_000_000, "{}", dump.len());
    let begun = Instant::now();
    let read = CatalogSnapshot::from_dump(&dump).unwrap();
    let took = begun.elapsed();
    eprintln!("read {} bytes in {took:?}", dump.len());
    assert_eq!((read.buffs.len(), read.templates.len()), (2_400, 64_000));
    // Without optimizations, and on a busy machine.
    assert!(took < Duration::from_secs(20), "{took:?}");
}

/// Over what an engine wrote with `--dump-catalog`, where it is at hand. See `fixtures/README.md`.
#[test]
fn the_dump_of_an_engine_is_read() {
    let Some(path) = std::env::var_os("SG_CATALOG_DUMP") else {
        return;
    };
    let dump = std::fs::read(path).unwrap();
    let begun = Instant::now();
    let catalog = CatalogSnapshot::from_dump(&dump).unwrap();
    eprintln!(
        "{}: {} buffs, {} commands, {} skills, {} templates from {} bytes in {:?}",
        catalog.origin_id,
        catalog.buffs.len(),
        catalog.commands.len(),
        catalog.skills.len(),
        catalog.templates.len(),
        dump.len(),
        begun.elapsed()
    );
    for name in catalog.buffs.keys() {
        let symbol = catalog.symbol(SymbolKind::Buffs, name).unwrap();
        assert_eq!(symbol.crc, swg_crc32_normalized(name), "{name}");
    }
}

#[test]
fn a_symbol_is_checked_down_to_its_crc() {
    let catalog = restoration();
    let symbol = catalog.symbol(SymbolKind::Buffs, "ember_ward").unwrap();
    assert_eq!(catalog.check(&symbol), Ok(()));
    let wrong = SymbolRef {
        crc: 1,
        ..symbol.clone()
    };
    assert!(matches!(
        catalog.check(&wrong),
        Err(CatalogError::Crc { .. })
    ));
    let error = core3().check(&symbol).unwrap_err().to_string();
    assert!(error.contains("restoration.buffs.ember_ward"), "{error}");
    assert_eq!(core3().buff_with_crc(symbol.crc), None);
}

/// Over the full trees, where they are at hand. See `fixtures/README.md`.
#[test]
fn full_trees_make_catalogs_too() {
    if let Some(root) = std::env::var_os("SG_RESTORATION_DATA") {
        let catalog = source::soe("restoration", Path::new(&root)).unwrap();
        let catalog = CatalogSnapshot::new(catalog).unwrap();
        assert!(catalog.buffs.len() > 2000 && catalog.commands.len() > 2000);
        eprintln!(
            "restoration: {} buffs, {} commands, {} skills, {} strings, dump of {} bytes",
            catalog.buffs.len(),
            catalog.commands.len(),
            catalog.skills.len(),
            catalog.strings.len(),
            catalog.to_dump().len()
        );
    }
    if let Some(root) = std::env::var_os("SG_CORE3_DATA") {
        let catalog = source::core3("core3", Path::new(&root)).unwrap();
        let catalog = CatalogSnapshot::new(catalog).unwrap();
        assert!(!catalog.buffs.is_empty() && !catalog.commands.is_empty());
        eprintln!(
            "core3: {} buffs, {} commands, {} states",
            catalog.buffs.len(),
            catalog.commands.len(),
            catalog.states.len()
        );
    }
}
