//! Scenes and game client files on disk.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use sg_collision::house_iff_fixture;
use sg_space::scene::{
    build, check_installed_world, environment_path, fixture, installed_world_pack, BuiltScene,
    ClientFiles, Problem, SceneDescription, ENVIRONMENT_COLUMNS,
};

/// Folders with the files of a game client, by the paths that clients use. The first folder that has
/// a file wins.
pub struct ClientFolders {
    folders: Vec<PathBuf>,
}

impl ClientFolders {
    /// Fails for a folder that is not there, as nothing would be found in it.
    pub fn new(folders: Vec<PathBuf>) -> Result<Self> {
        for folder in &folders {
            fs::read_dir(folder)
                .with_context(|| format!("cannot read the folder `{}`", folder.display()))?;
        }
        Ok(Self { folders })
    }

    /// The names of all worlds that have a terrain file.
    fn worlds(&self) -> Result<Vec<String>> {
        let mut worlds = Vec::new();
        for folder in &self.folders {
            let folder = folder.join("terrain");
            if !folder.is_dir() {
                continue;
            }
            let entries = fs::read_dir(&folder)
                .with_context(|| format!("cannot read the folder `{}`", folder.display()))?;
            for entry in entries {
                let name = entry?.file_name();
                let world = name.to_str().and_then(|name| name.strip_suffix(".trn"));
                worlds.extend(world.map(str::to_owned));
            }
        }
        worlds.sort_unstable();
        worlds.dedup();
        Ok(worlds)
    }

    /// The paths of all shared object templates.
    fn templates(&self) -> Result<BTreeSet<String>> {
        let mut templates = BTreeSet::new();
        for root in &self.folders {
            let mut folders = vec![(root.join("object"), "object".to_owned())];
            while let Some((folder, path)) = folders.pop() {
                if !folder.is_dir() {
                    continue;
                }
                let entries = fs::read_dir(&folder)
                    .with_context(|| format!("cannot read the folder `{}`", folder.display()))?;
                for entry in entries {
                    let entry = entry?;
                    let name = entry.file_name();
                    let Some(name) = name.to_str().map(str::to_ascii_lowercase) else {
                        continue;
                    };
                    let path = format!("{path}/{name}");
                    // A link is no folder here, so there is no way to go around in circles.
                    if entry.file_type()?.is_dir() {
                        folders.push((entry.path(), path));
                    } else if name.starts_with("shared_") && name.ends_with(".iff") {
                        templates.insert(path);
                    }
                }
            }
        }
        Ok(templates)
    }
}

impl ClientFiles for ClientFolders {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        // Some of the paths come out of files, and they never lead out of the folders.
        let path = path.replace('\\', "/");
        let path = Path::new(&path);
        let plain = |part| matches!(part, Component::Normal(_));
        if !path.components().all(plain) {
            return None;
        }
        let mut folders = self.folders.iter();
        folders.find_map(|folder| fs::read(folder.join(path)).ok())
    }
}

/// Reads a scene and checks it against the client files that it names.
pub fn load(path: &Path) -> Result<BuiltScene> {
    let shown = path.display();
    let text =
        fs::read_to_string(path).with_context(|| format!("failed to read scene `{shown}`"))?;
    let description: SceneDescription =
        toml::from_str(&text).with_context(|| format!("failed to parse scene `{shown}`"))?;
    let home = path.parent().unwrap_or(Path::new(""));
    let home = if home.as_os_str().is_empty() {
        Path::new(".")
    } else {
        home
    };
    let mut folders = vec![home.to_owned()];
    folders.extend(description.files.iter().map(|folder| home.join(folder)));
    let test_files = folders
        .iter()
        .find(|folder| folder.join(TEST_FILES).exists());
    let test_files = test_files.map(|folder| folder.display().to_string());
    let files = ClientFolders::new(folders)
        .with_context(|| format!("failed to find the files of scene `{shown}`"))?;
    let mut built = build(&description, &files)?;
    if let Some(folder) = test_files {
        built.warnings.push(Problem {
            part: "the scene".into(),
            message: format!(
                "`{folder}` has made-up files for trials, which no player's client has. Use a world \
                 that clients have, or one in an asset pack of your own, before you invite anyone"
            ),
        });
    }
    Ok(built)
}

/// The file that marks a folder with client files as made up.
const TEST_FILES: &str = "SIMULATED-ONLY.txt";

/// Writes a small level field with a hut, and a scene on it, into a new or empty folder. It is for
/// simulated visitors only.
pub fn write_test_field(folder: &Path, world: &str) -> Result<()> {
    let is_plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    ensure!(
        !world.is_empty() && world.bytes().all(is_plain) && !world.starts_with("space_"),
        "a world is named with `a-z`, `0-9` and `_`, and `space_` is for those that ships fly through"
    );
    let shown = folder.display();
    if fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some()) {
        bail!("`{shown}` is not empty");
    }
    let house = house_iff_fixture(2);
    let mut files = BTreeMap::from([
        (
            format!("client/terrain/{world}.trn"),
            fixture::terrain(14, 2048.0, None, false),
        ),
        (
            format!("client/{}", environment_path(world)),
            fixture::environment(ENVIRONMENT_COLUMNS),
        ),
        (
            format!("client/{}", fixture::HUT),
            fixture::template(Some("appearance/hut.pob"), None),
        ),
        ("client/appearance/hut.pob".to_owned(), house.pob_bytes),
        (
            format!("client/{TEST_FILES}"),
            include_bytes!("test_field/SIMULATED-ONLY.txt").to_vec(),
        ),
        (
            "scene.toml".to_owned(),
            include_str!("test_field/scene.toml")
                .replace("WORLD", world)
                .into_bytes(),
        ),
    ]);
    let floors = house.flr_files.into_iter();
    files.extend(floors.map(|(name, file)| (format!("client/appearance/collision/{name}"), file)));
    for (path, file) in files {
        let path = folder.join(path);
        let parent = path.parent().unwrap_or(folder);
        fs::create_dir_all(parent)
            .and_then(|()| fs::write(&path, file))
            .with_context(|| format!("failed to write `{}`", path.display()))?;
    }
    Ok(())
}

/// What visitors from a galaxy can be shown of the files that their client has.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FoundFiles {
    /// Fingerprints of the worlds that a visitor can safely enter, by asset pack.
    pub worlds: BTreeMap<String, String>,
    /// What is wrong with each of the other worlds, by name.
    pub unusable: BTreeMap<String, String>,
    /// Paths of the shared object templates.
    pub templates: BTreeSet<String>,
}

/// Looks through the client files of a galaxy for worlds and object templates.
pub fn client_files(files: &ClientFolders) -> Result<FoundFiles> {
    let mut found = FoundFiles {
        templates: files.templates()?,
        ..FoundFiles::default()
    };
    for world in files.worlds()? {
        match check_installed_world(files, &world) {
            Ok(hash) => {
                let pack = installed_world_pack(&world);
                found.worlds.insert(pack.as_str().to_owned(), hash);
            }
            Err(problem) => {
                found.unusable.insert(world, problem);
            }
        }
    }
    Ok(found)
}
