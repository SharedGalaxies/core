//! Scenes from files: the `shared-core scene` commands, and spaces with a `scene_path`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use sg_cli::config::ServerConfig;
use sg_cli::keys::generate_keypair;
use sg_collision::iff::IffNode;
use sg_collision::Ground;
use sg_space::scene::fixture::{environment, space_terrain, template, terrain, village_files};
use sg_space::scene::terrain_hash;

const VILLAGE: &str = r#"
scene = "test/village"
files = ["client"]
pack = "sg.shared.assets.test_village.v1"

[world]
terrain = "terrain/test_village.trn"
time = "18:30"

[ground]
flat = 5
area = [-100, -100, 100, 100]

[[building]]
id = "hut"
template = "object/building/test/shared_hut.iff"
at = [0, 10]

[[building]]
id = "hall"
template = "object/building/test/shared_hall.iff"
at = [30, 5, 0]
yaw = 90

[[object]]
id = "stall"
template = "object/tangible/test/shared_stall.iff"
name = "A stall"
use_label = "Browse"
at = [12, -6]
solid = { size = [3, 2], height = 2.5 }
data = { wares = ["melons"] }

[[object.scripts]]
package = "market"
script = "stall"

[[spawn]]
at = [0, 0]
"#;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(format!("sg-cli-scenes-{}-{}", id.0, id.1));
        Self(path)
    }

    /// The village, a script package for it, and a configuration that hosts it.
    fn village() -> Self {
        let folder = Self::new();
        folder.write("scenes/village/scene.toml", VILLAGE);
        for (path, file) in village_files() {
            folder.write(&format!("scenes/village/client/{path}"), file);
        }
        folder.write("market/module.toml", "id = \"market\"");
        folder.write("market/stall.luau", "print(script.target.data.wares[1])");
        folder
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn change_scene(&self, from: &str, to: &str) {
        assert!(VILLAGE.contains(from), "{from}");
        self.write("scenes/village/scene.toml", VILLAGE.replace(from, to));
    }

    /// Starts a node with the village, and returns why that fails, if it does.
    fn host(&self) -> Result<(), String> {
        let config = format!(
            "issuer_public_keys = [\"{}\"]
             asset_packs = [{{ id = \"sg.shared.assets.test_village.v1\" }}]
             [[spaces]]
             space_id = \"village\"
             scene_path = \"scenes/village/scene.toml\"
             scripts = [{{ name = \"market\", path = \"market\" }}]",
            generate_keypair().public_key
        );
        let config = ServerConfig::from_toml_str(&config).unwrap();
        let built = config.build_gateway_config(Some(&self.0));
        built.map(drop).map_err(|error| format!("{error:#}"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A terrain file without the numbers at the end of its DATA, or without its layers.
fn incomplete_terrain(cut_data: bool) -> Vec<u8> {
    let whole = IffNode::parse(&terrain(14, 2048.0, None, false)).unwrap();
    let version = whole.find_form(b"0014").unwrap();
    let data = version.find_chunk(b"DATA").unwrap();
    let mut parts = version.as_form().unwrap().1.to_vec();
    if cut_data {
        // Up to the length of a day, 20 numbers before the end.
        parts[0] = IffNode::chunk(*b"DATA", data[..data.len() - 80].to_vec());
    } else {
        parts.remove(1);
    }
    IffNode::form(*b"PTAT", vec![IffNode::form(*b"0014", parts)]).encode()
}

fn scene(args: &[&dyn AsRef<Path>]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shared-core"));
    command.arg("scene");
    command.args(args.iter().map(|arg| arg.as_ref()));
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn a_scene_file_is_checked_and_hosted() {
    let folder = Folder::village();
    let checked = scene(&[&"check", &folder.path("scenes/village/scene.toml")]);
    assert!(checked.status.success(), "{}", text(&checked.stderr));
    let terrain = &village_files()["terrain/test_village.trn"];
    let expected = format!(
        "scene=test/village
buildings=2
objects=1
requires=sg.shared.capability.scene.v1,sg.shared.capability.spatial.v1,sg.shared.capability.world.v1
asset_pack=sg.shared.assets.classic_base.v1
asset_pack=sg.shared.assets.test_village.v1
asset_pack=sg.shared.assets.world.test_village.v1 {}
",
        terrain_hash(terrain)
    );
    assert_eq!(text(&checked.stdout), expected);

    // The world that clients have installed needs no entry in the configuration.
    folder.host().unwrap();
}

#[test]
fn a_broken_scene_keeps_the_node_from_starting() {
    let folder = Folder::village();
    // A 14.1 client would show a magenta sky or crash.
    let table = "scenes/village/client/datatables/environment/test_village.iff";
    folder.write(table, environment(17));
    folder.change_scene("shared_hall.iff", "shared_palace.iff");
    let refused = folder.host().unwrap_err();
    for part in [
        "failed to configure space `village`",
        "the scene `test/village` cannot be used",
        "17",
        "25",
        "building `hall`",
        "shared_palace.iff",
    ] {
        assert!(refused.contains(part), "`{part}` is not in: {refused}");
    }
    let checked = scene(&[&"check", &folder.path("scenes/village/scene.toml")]);
    assert_eq!(checked.status.code(), Some(1));
    assert!(text(&checked.stderr).contains("building `hall`"));
}

#[test]
fn a_scene_without_its_terrain_is_refused() {
    let folder = Folder::village();
    fs::remove_file(folder.path("scenes/village/client/terrain/test_village.trn")).unwrap();
    let refused = folder.host().unwrap_err();
    assert!(
        refused.contains("world: ") && refused.contains("terrain/test_village.trn"),
        "{refused}"
    );
}

#[test]
fn a_terrain_that_is_cut_off_is_neither_hosted_nor_listed() {
    let folder = Folder::village();
    for (cut_data, message) in [
        (true, "the file is damaged"),
        (false, "clients close without `TGEN`"),
    ] {
        let path = "scenes/village/client/terrain/test_village.trn";
        folder.write(path, incomplete_terrain(cut_data));
        let refused = folder.host().unwrap_err();
        assert!(refused.contains(message), "{refused}");
        let checked = scene(&[&"check", &folder.path("scenes/village/scene.toml")]);
        assert_eq!(checked.status.code(), Some(1));

        let out = folder.path("client.json");
        let client = folder.path("scenes/village/client");
        let made = scene(&[&"client-files", &client, &"--out", &out]);
        let warnings = text(&made.stderr);
        assert!(text(&made.stdout).contains("worlds=0\n"), "{warnings}");
        assert!(
            warnings.contains("leaves out `test_village`") && warnings.contains(message),
            "{warnings}"
        );
    }
}

#[test]
fn what_a_scene_uses_has_to_be_in_the_configuration() {
    let folder = Folder::village();
    folder.change_scene(
        "package = \"market\"",
        "package = \"sg.server.script.doors.v1\"",
    );
    let refused = folder.host().unwrap_err();
    assert!(
        refused.contains("`stall` of `sg.server.script.doors.v1` to `stall`"),
        "{refused}"
    );

    folder.change_scene(
        "sg.shared.assets.test_village.v1",
        "sg.shared.assets.other.v1",
    );
    let refused = folder.host().unwrap_err();
    assert!(
        refused.contains(
            "its scene uses the asset pack `sg.shared.assets.other.v1`, which is not defined"
        ),
        "{refused}"
    );

    folder.write("scenes/village/scene.toml", VILLAGE);
    let packs =
        "asset_packs = [{ id = \"sg.shared.assets.world.test_village.v1\", catalog_hash = \"sha256:00\" }]";
    // The configuration of `host` has its own list, so this one is a node by itself.
    let config = format!(
        "issuer_public_keys = [\"{}\"]\n{packs}\n[[spaces]]\nspace_id = \"village\"\n\
         scene_path = \"scenes/village/scene.toml\"",
        generate_keypair().public_key
    );
    let config = ServerConfig::from_toml_str(&config).unwrap();
    let refused = config.build_gateway_config(Some(&folder.0)).err().unwrap();
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("Remove its entry from `[[asset_packs]]`"),
        "{refused}"
    );
}

#[test]
fn an_asset_pack_goes_by_its_current_name_wherever_it_is_configured() {
    let refused = |tables: &str| {
        let config = format!(
            "issuer_public_keys = [\"{}\"]\n{tables}",
            generate_keypair().public_key
        );
        let config = ServerConfig::from_toml_str(&config).unwrap();
        let built = config.build_gateway_config(None);
        built.map(drop).map_err(|error| format!("{error:#}"))
    };
    let space = "[[spaces]]\nspace_id = \"cantina\"\nbuiltin_fixture = \"classic-cantina\"\n";
    for place in [
        format!("[[asset_packs]]\nid = \"PACK\"\n{space}"),
        format!(
            "[[modules]]\nid = \"lowlight.server.script.hats.v1\"\nasset_packs = [\"PACK\"]\n{space}"
        ),
        format!("{space}[spaces.scene]\nasset_packs = [\"PACK\"]\n"),
        format!("{space}[[spaces.scripts]]\nname = \"hats\"\nasset_packs = [\"PACK\"]\n"),
    ] {
        for (pack, expected) in [
            (
                "assets.lowlight.hats.v1",
                "`assets.lowlight.hats.v1` is an old name: it is `lowlight.shared.assets.hats.v1` now",
            ),
            (
                "sg.server.assets.hats.v1",
                "`sg.server.assets.hats.v1` is not an asset pack",
            ),
        ] {
            let error = refused(&place.replace("PACK", pack)).unwrap_err();
            assert!(error.contains(expected), "{place}: {error}");
        }
    }
    let known = format!("[[asset_packs]]\nid = \"lowlight.shared.assets.hats.v1\"\n{space}");
    assert_eq!(refused(&known), Ok(()));
}

#[test]
fn a_space_has_one_scene() {
    let config = |scene: &str| {
        let config = format!(
            "issuer_public_keys = [\"{}\"]\n[[spaces]]\nspace_id = \"s\"\n{scene}",
            generate_keypair().public_key
        );
        let config = ServerConfig::from_toml_str(&config).unwrap();
        let built = config.build_gateway_config(None);
        format!("{:#}", built.err().unwrap())
    };
    let expected = "must specify exactly one of `scene_path`, `collision_path`";
    assert!(config("").contains(expected));
    let two = "scene_path = \"a\"\nbuiltin_fixture = \"classic-cantina\"";
    assert!(config(two).contains(expected));
}

#[test]
fn samples_of_a_terrain_become_the_ground_of_a_scene() {
    let folder = Folder::village();
    let mut samples = String::from("# x z height\n");
    for x in -10..=10 {
        for z in -10..=10 {
            let height = 5.0 + x as f32 * 0.05;
            let blocked = if x == 10 { " 1" } else { "" };
            samples += &format!("{} {} {height}{blocked}\n", x * 10, z * 10);
        }
    }
    folder.write("samples.txt", samples);
    let ground = folder.path("scenes/village/heights.sgground");
    let made = scene(&[&"ground", &folder.path("samples.txt"), &ground]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    assert_eq!(text(&made.stdout), "area=-100,-100,100,100\n");
    let read = Ground::from_bytes(&fs::read(&ground).unwrap()).unwrap();
    assert_eq!(read.height(40.0, 0.0), Some(5.2));
    assert!(read.is_blocked(95.0, 0.0));

    folder.change_scene("flat = 5", "heights = \"heights.sgground\"");
    let scene_file = folder.path("scenes/village/scene.toml");
    let checked = scene(&[&"check", &scene_file]);
    assert!(checked.status.success(), "{}", text(&checked.stderr));

    folder.write("samples.txt", "1 2 three");
    let made = scene(&[&"ground", &folder.path("samples.txt"), &ground]);
    assert_eq!(made.status.code(), Some(1));
    assert!(text(&made.stderr).contains("does not describe a ground"));
}

#[test]
fn a_galaxy_lists_the_worlds_and_templates_that_its_clients_have() {
    let folder = Folder::new();
    let good = terrain(14, 2048.0, None, true);
    folder.write("patch/terrain/good.trn", &good);
    // Files of a later folder do not count if an earlier one has them.
    folder.write("client/terrain/good.trn", "old");
    folder.write("client/datatables/environment/good.iff", environment(25));
    folder.write("client/terrain/narrow.trn", &good);
    folder.write("client/datatables/environment/narrow.iff", environment(17));
    folder.write("client/terrain/bare.trn", &good);
    folder.write("client/object/building/x/shared_hut.iff", "hut");
    folder.write("patch/object/building/x/shared_hut.iff", "newer hut");
    folder.write("client/object/tangible/shared_stall.iff", "stall");
    folder.write("client/object/tangible/readme.txt", "no template");
    let out = folder.path("client.json");
    let made = scene(&[
        &"client-files",
        &folder.path("patch"),
        &folder.path("client"),
        &"--out",
        &out,
    ]);
    let warnings = text(&made.stderr);
    assert!(made.status.success(), "{warnings}");
    assert_eq!(text(&made.stdout), "worlds=1\ntemplates=2\n");
    assert!(warnings.contains("leaves out `narrow`"), "{warnings}");
    assert!(
        warnings.contains("leaves out `bare`: `datatables/environment/bare.iff` is missing"),
        "{warnings}"
    );
    let listed: serde_json::Value = serde_json::from_slice(&fs::read(out).unwrap()).unwrap();
    let expected = serde_json::json!({
        "worlds": { "sg.shared.assets.world.good.v1": terrain_hash(&good) },
        "templates": ["object/building/x/shared_hut.iff", "object/tangible/shared_stall.iff"],
    });
    assert_eq!(listed, expected);
}

#[test]
fn the_example_in_the_documentation_works() {
    let guide = include_str!("../../../docs/scenes.md");
    let (_, example) = guide.split_once("```toml\n").unwrap();
    let (example, _) = example.split_once("```").unwrap();
    let folder = Folder::village();
    folder.write(
        "samples.txt",
        "-100 -100 5\n-100 100 5\n100 -100 5\n100 100 5",
    );
    let ground = folder.path("scenes/village/village.sgground");
    let made = scene(&[&"ground", &folder.path("samples.txt"), &ground]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    folder.write("scenes/village/scene.toml", example);
    folder.host().unwrap();
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy(&entry.path(), &to),
            false => drop(fs::copy(entry.path(), to).unwrap()),
        }
    }
}

/// One piece of space for fights and races, with the configuration that comes with it.
#[test]
fn the_sector_is_hosted_with_the_rules_of_each_space() {
    let folder = Folder::new();
    let sector = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spaces/sector");
    copy(&sector, &folder.0);
    let description = fs::read_to_string(folder.path("scene.toml")).unwrap();
    let scene_file: toml::Table = toml::from_str(&description).unwrap();
    for object in scene_file["object"].as_array().unwrap() {
        let file = format!("client/{}", object["template"].as_str().unwrap());
        folder.write(&file, template(None, None));
    }
    folder.write("client/terrain/space_light1.trn", space_terrain(16_384.0));
    let checked = scene(&[&"check", &folder.path("scene.toml")]);
    assert!(checked.status.success(), "{}", text(&checked.stderr));
    let found = text(&checked.stdout);
    let requires = "requires=sg.shared.capability.flight.v1,sg.shared.capability.scene.v1,sg.shared.capability.spatial.v1,sg.shared.capability.world.v1";
    assert!(found.contains(requires), "{found}");

    let spaces = fs::read_to_string(folder.path("shared-core.toml")).unwrap();
    let key = generate_keypair().public_key;
    let config = format!("issuer_public_keys = [\"{key}\"]\n{spaces}");
    let config = ServerConfig::from_toml_str(&config).unwrap();
    config.build_gateway_config(Some(&folder.0)).unwrap();
}
