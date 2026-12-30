//! The kit for joining and self-hosting: every template in `templates/`, as shipped, goes through the
//! commands that its README names. The Space is then hosted by a real node, which players of an outside
//! galaxy visit through an Edge adapter. The folders in `fixtures` go the same way, for what a Space can
//! ask of a galaxy: `doubles` has a node that tries each step, and `sparring` a module of one galaxy.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use sg_adapter_common::content_catalog::classic_templates::SPECIES_HUMAN_FEMALE;
use sg_adapter_common::entry::EntryMode;
use sg_adapter_restoration::edge::AllowedCommand;
use sg_adapter_restoration::hooks::Answer;
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::test_client::{ClientLogin, ClientWorld, Place};
use sg_adapter_swg_source::SwgSourceTestClient;
use sg_cli::check::{Report, Setup};
use sg_cli::try_space::Session;
use sg_gateway::trial::Trial;
use sg_modules::{SYS_DOUBLE_HOOKS_V1, SYS_SCENE_V1, SYS_SPATIAL_V1};
use sg_proto::{CharacterShell, OriginRule};
use sg_space::scene::catalogue::classic_files;
use tokio::sync::mpsc;

#[path = "support/edge.rs"]
mod edge;

const SPACE: &str = "space";
const COMMUNITY: &str = "community-module";
const SPARRING: &str = "sparring";
const DOUBLES: &str = "doubles";
const NO_KEY: &str = "PUT YOUR PUBLIC KEY HERE";
/// The height of the ground at the camp.
const GROUND: f32 = 5.0;

// ------------------------------------------------------------ Files and commands

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.metadata().unwrap().is_dir() {
            copy(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// A folder of its own outside the repository, which goes with this value.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(format!("sg-joining-kit-{}-{}", id.0, id.1));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// A copy of a template, as somebody makes one to begin with, or of a fixture.
    fn of(name: &str) -> Self {
        let folder = Self::new();
        let fixtures = "crates/sg-cli/tests/fixtures";
        let whence = match name {
            SPARRING | DOUBLES => fixtures,
            _ => "templates",
        };
        copy(&repository().join(whence).join(name), &folder.0);
        folder
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        fs::write(self.path(path), content).unwrap();
    }

    fn replace(&self, path: &str, from: &str, to: &str) {
        let text = self.read(path);
        assert!(text.contains(from), "`{from}` is not in {path}");
        self.write(path, text.replace(from, to));
    }

    /// Runs `shared-core` in this folder.
    fn shared_core(&self, args: &[&str]) -> Ran {
        self.shared_core_with(args, "")
    }

    fn shared_core_with(&self, args: &[&str], typed: &str) -> Ran {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shared-core"));
        let command = command.args(args).current_dir(&self.0);
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
        // Whoever fails at once does not read it.
        let _ = child.stdin.take().unwrap().write_all(typed.as_bytes());
        Ran::from(child.wait_with_output().unwrap())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What came of a command.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    out: String,
    errors: String,
}

impl From<Output> for Ran {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code(),
            out: String::from_utf8(output.stdout).unwrap(),
            errors: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

impl Ran {
    /// What it printed, once it is certain that it went well.
    #[track_caller]
    fn good(self) -> String {
        assert_eq!(self.code, Some(0), "{}\n{}", self.out, self.errors);
        self.out
    }

    /// Everything it printed, once it is certain that it failed.
    #[track_caller]
    fn bad(self) -> String {
        assert_eq!(self.code, Some(1), "{}\n{}", self.out, self.errors);
        self.out + &self.errors
    }

    /// The value of a line such as `public_key=...`.
    fn value(&self, key: &str) -> String {
        let mut lines = self.out.lines();
        let value = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix('='));
        value.unwrap_or_else(|| panic!("no {key}")).to_owned()
    }
}

#[track_caller]
fn assert_has(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "`{part}` is not in:\n{text}");
    }
}

/// The report about a configuration, by way of the library.
fn report_on(folder: &Folder, hosting: Option<&str>) -> Report {
    let config = folder.path("shared-core.toml");
    let hosting = hosting.map(|file| folder.path(file));
    let check = move || Setup::open(&config, hosting.as_deref()).unwrap().check();
    let thread = std::thread::Builder::new().stack_size(Trial::STACK_BYTES);
    thread.spawn(check).unwrap().join().unwrap()
}

// ------------------------------------------------------------ Every template

#[test]
fn every_template_passes_the_check_as_shipped() {
    let templates = fs::read_dir(repository().join("templates")).unwrap();
    let templates = templates.map(|entry| entry.unwrap());
    let templates = templates.filter(|entry| entry.metadata().unwrap().is_dir());
    let names: BTreeSet<_> = templates
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, [COMMUNITY, SPACE].map(str::to_owned).into());
    for name in names {
        let readme = repository().join("templates").join(&name).join("README.md");
        assert!(readme.exists(), "{name}");
    }

    for name in [COMMUNITY, SPACE, SPARRING, DOUBLES] {
        let folder = Folder::of(name);
        let mut check = vec!["config", "check", "shared-core.toml"];
        if folder.path("hosting.toml").exists() {
            check.extend(["--hosting", "hosting.toml"]);
        }
        let report = folder.shared_core(&check).good();
        assert_has(&report, &["problems=0"]);
        // Nobody has filled in a key yet.
        assert_has(&report, &["the node does not start yet"]);
    }
}

#[test]
fn with_a_key_nothing_is_left_to_say_about_the_modules() {
    for name in [COMMUNITY, SPARRING, DOUBLES] {
        let folder = Folder::of(name);
        let key = folder.shared_core(&["keygen"]).value("public_key");
        folder.replace("shared-core.toml", NO_KEY, &key);
        let strict = ["config", "check", "shared-core.toml", "--strict"];
        let report = folder.shared_core(&strict).good();
        assert_has(&report, &["warnings=0 problems=0"]);
    }
    // The field of the Space is for simulated visitors, and a check goes on saying so.
    let folder = Folder::of(SPACE);
    let key = folder.shared_core(&["keygen"]).value("public_key");
    folder.replace("shared-core.toml", NO_KEY, &key);
    let strict = ["config", "check", "shared-core.toml", "--strict"];
    let report = folder.shared_core(&strict).bad();
    assert_has(&report, &["warnings=1 problems=0", "made-up files"]);
}

#[test]
fn every_template_plays_its_own_actions() {
    for (name, space) in [
        (SPACE, "camp"),
        (COMMUNITY, "quiz-night"),
        (SPARRING, "sparring-ring"),
        (DOUBLES, "doubles"),
    ] {
        let folder = Folder::of(name);
        let play = |seed: &str| {
            let file = "shared-core.toml";
            let args = [
                "space", "try", file, space, "--script", "try.txt", "--seed", seed,
            ];
            folder.shared_core(&args).good()
        };
        // Whatever chance decides, and the same for the same seed.
        for seed in ["1", "2", "3", "4"] {
            assert!(!play(seed).contains("SCRIPT ERROR"), "{name}");
        }
        assert_eq!(play("1"), play("1"), "{name}");
    }
}

// ------------------------------------------------------------ What modules need

fn required(report: &Report, space: usize) -> Vec<String> {
    let requirements = &report.spaces[space].resolved.requirements;
    requirements
        .requires
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_community_module_asks_nothing_of_a_galaxy_but_what_it_imports() {
    let report = report_on(&Folder::of(COMMUNITY), Some("hosting.toml"));
    assert_eq!(report.problems, Vec::<String>::new());
    // It runs on the Shared Core. No galaxy has to support the module itself.
    assert_eq!(
        required(&report, 0),
        [SYS_SCENE_V1, "sg.shared.capability.spatial.v1"]
    );
    let optional: Vec<_> = report.spaces[0]
        .resolved
        .requirements
        .optional
        .keys()
        .collect();
    assert_eq!(optional.len(), 1);
    assert_eq!(
        optional[0].as_str(),
        "sg.shared.capability.gameplay_display.v1"
    );
}

#[test]
fn a_first_party_module_is_for_the_players_of_its_galaxy_alone() {
    let module = "yourgalaxy.server.script.sparring.v1";
    let folder = Folder::of(SPARRING);
    let report = report_on(&folder, None);
    assert_eq!(required(&report, 0), ["sg.shared.capability.spatial.v1"]);
    let optional = &report.spaces[0].resolved.requirements.optional;
    let (id, takes) = optional.iter().next().unwrap();
    assert_eq!(id.as_str(), module);
    assert!(takes.iter().any(|id| id.as_str() == SYS_DOUBLE_HOOKS_V1));

    // In `uses`, it keeps everyone else out.
    folder.replace("shared-core.toml", "uses_optional", "uses");
    assert!(required(&report_on(&folder, None), 0).contains(&module.to_owned()));
    folder.write(
        "try.txt",
        "enter ana from yourgalaxy\n! enter bo from another_galaxy",
    );
    let args = [
        "space",
        "try",
        "shared-core.toml",
        "sparring-ring",
        "--script",
        "try.txt",
    ];
    let shown = folder.shared_core(&args).good();
    assert_has(&shown, &["ana of yourgalaxy enters", "bo cannot enter"]);
}

// ------------------------------------------------------------ config check

#[test]
fn a_check_names_every_problem_at_once() {
    let folder = Folder::of(COMMUNITY);
    let config = folder.read("shared-core.toml");
    let more = r#"
[[spaces]]
space_id = "lost"
scene_path = "nowhere/scene.toml"

[[spaces]]
space_id = "broken"
builtin_fixture = "classic-cantina"
scripts = [{ name = "broken", path = "broken" }]

[[spaces]]
space_id = "unknown"
builtin_fixture = "classic-cantina"
uses = ["community.somebody.server.script.gone.v1"]
"#;
    folder.write("shared-core.toml", config + more);
    fs::create_dir(folder.path("broken")).unwrap();
    let attach = "id = \"broken\"\n[[attach]]\nscript = \"broken.luau\"\nto = \"space\"";
    folder.write("broken/module.toml", attach);
    folder.write(
        "broken/broken.luau",
        "local nothing = nil\nnothing.at_all()",
    );
    folder.replace("hosting.toml", "max = 120", "max = 20");

    let check = [
        "config",
        "check",
        "shared-core.toml",
        "--hosting",
        "hosting.toml",
    ];
    let report = folder.shared_core(&check).bad();
    assert_has(
        &report,
        &[
            "space `lost`",
            "nowhere/scene.toml",
            "space `broken`",
            "broken.luau:2",
            "space `unknown`",
            "community.somebody.server.script.gone.v1",
            // The default of 30 seconds does not fit any more.
            "answer_seconds",
            "problems=4",
            // What is good is still reported.
            "space `quiz-night`",
        ],
    );
}

/// The node would refuse to start, or its rooms would go offline, once the reports are too long.
#[test]
fn a_check_finds_reports_that_the_platform_would_not_read() {
    let folder = Folder::of(COMMUNITY);
    let check = [
        "config",
        "check",
        "shared-core.toml",
        "--hosting",
        "hosting.toml",
    ];
    let offer = folder.read("hosting.toml");
    for (spaces, reason) in [
        // The catalogue and the state of each space no longer fit in one request.
        (150, "`[hosting]` offers too much"),
        (u32::MAX, "`hosting.max_spaces` is 4294967295"),
    ] {
        let more = format!("[hosting]\nmax_spaces = {spaces}");
        folder.write("hosting.toml", offer.replace("[hosting]", &more));
        assert_has(&folder.shared_core(&check).bad(), &[reason, "65536"]);
    }

    // The same goes for the spaces of the node itself, once it reports to a Platform.
    folder.write("hosting.toml", &offer);
    folder.shared_core(&check).good();
    let capabilities = (0..1000).map(|n| format!("\"sg.shared.capability.n{n:0>39}.v1\""));
    let uses = capabilities.collect::<Vec<_>>().join(", ");
    let config = folder.read("shared-core.toml");
    let museum = format!(
        "{config}\n[[spaces]]\nspace_id = \"museum\"\n\
         builtin_fixture = \"classic-cantina\"\nuses = [{uses}]\n"
    );
    folder.write("shared-core.toml", &museum);
    folder.shared_core(&check[..3]).good();
    let platform = "[platform]\nurl = \"https://platform.example\"\naudience = \"platform\"\n\
                    node_id = \"node-1\"\nnode_key_file = \"node.key\"\n";
    folder.write("shared-core.toml", format!("{museum}{platform}"));
    assert_has(
        &folder.shared_core(&check[..3]).bad(),
        &["the reports to the Platform would be too long"],
    );
}

/// It would run for every visitor there, which only the modules of a space can tell apart.
#[test]
fn a_module_of_a_galaxy_cannot_pass_for_a_script_of_a_space() {
    let folder = Folder::of(SPARRING);
    folder.replace(
        "shared-core.toml",
        "uses_optional = [\"yourgalaxy.server.script.sparring.v1\"]",
        "scripts = [{ name = \"yourgalaxy.server.script.sparring.v1\", path = \".\" }]",
    );
    let shown = folder
        .shared_core(&["config", "check", "shared-core.toml"])
        .bad();
    assert_has(
        &shown,
        &[
            "`yourgalaxy.server.script.sparring.v1` is `origin_bound`",
            "`[[modules]]`",
            "`uses` or `uses_optional`",
        ],
    );
}

#[test]
fn a_check_takes_a_pack_that_both_files_list_for_one() {
    let folder = Folder::of(SPACE);
    let pack = |hash: char| {
        let hash = String::from(hash).repeat(64);
        format!(
            "\n[[asset_packs]]\nid = \"yourgalaxy.shared.assets.hats.v1\"\n\
             catalog_hash = \"sha256:{hash}\"\n"
        )
    };
    let hosting = folder.read("hosting.toml");
    folder.write(
        "shared-core.toml",
        folder.read("shared-core.toml") + &pack('a'),
    );
    folder.write("hosting.toml", hosting.clone() + &pack('a'));
    let report = report_on(&folder, Some("hosting.toml"));
    assert_eq!(report.problems, Vec::<String>::new());

    folder.write("hosting.toml", hosting + &pack('b'));
    let report = report_on(&folder, Some("hosting.toml"));
    assert_eq!(
        report.problems,
        ["the asset pack `yourgalaxy.shared.assets.hats.v1` is defined twice"]
    );
}

#[test]
fn a_check_finds_two_scenes_with_one_id_whatever_else_is_wrong() {
    let folder = Folder::of(COMMUNITY);
    folder.replace("hosting.toml", "max = 120", "max = 20");
    let again = "
[[hosting.scenes]]
id = \"cantina\"
name = \"Another cantina\"
builtin_fixture = \"classic-cantina\"
";
    folder.write("hosting.toml", folder.read("hosting.toml") + again);
    let problems = report_on(&folder, Some("hosting.toml")).problems;
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert_has(&problems[0], &["`cantina`", "has the same `id`"]);
    assert_has(&problems[1], &["answer_seconds"]);
}

#[test]
fn a_check_looks_for_client_files_in_scripts_and_their_data_alone() {
    let folder = Folder::of(COMMUNITY);
    let named = |name: &str| format!("object/tangible/test/shared_{name}.iff");
    let quiz = folder.read("quiz.luau");
    folder.write("quiz.luau", format!("{quiz}\n-- {}", named("in_script")));
    folder.write("wares.json", format!("[\"{}\"]", named("in_data")));
    folder.write("README.md", format!("Such as `{}`.", named("in_text")));
    let warned = |report: &Report| {
        let mut warnings = report.warnings.iter();
        let about_files = warnings.find(|warning| warning.contains("client files"));
        let about_files = about_files.expect("a warning").clone();
        assert_has(&about_files, &[&named("in_script"), &named("in_data")]);
        assert!(!about_files.contains("in_text"), "{about_files}");
    };
    warned(&report_on(&folder, None));
    // A picture keeps the module from loading, but not the rest from being looked at.
    folder.write("picture.png", [0x89, b'P', 0xff, 0]);
    let report = report_on(&folder, None);
    assert_has(&report.problems.join("\n"), &["picture.png"]);
    warned(&report);
}

/// That a template is among the scene's own files does not tell which clients have it.
#[test]
fn a_check_names_the_objects_that_clients_are_not_shown() {
    let folder = Folder::of(SPACE);
    let known = "object/tangible/camp/shared_camp_crate_s1.iff";
    let unlisted = "object/tangible/camp/shared_no_such_crate.iff";
    let about_objects = |report: Report| {
        assert_eq!(report.problems, Vec::<String>::new());
        let warnings = report.warnings.into_iter();
        let mut about =
            warnings.filter(|warning| warning.contains("clients are not shown the objects"));
        (about.next(), about.next())
    };
    assert_eq!(about_objects(report_on(&folder, None)), (None, None));

    folder.replace("scene/scene.toml", known, unlisted);
    let (warning, none) = about_objects(report_on(&folder, None));
    assert_has(&warning.unwrap(), &["space `camp`", unlisted]);
    assert_eq!(none, None);
    // Nor does anybody get in, on a node as in a trial.
    let shown = try_in(&folder, "camp", "enter ana").bad();
    assert_has(&shown, &["ana cannot enter", "classic_base"]);

    let config = folder.read("shared-core.toml");
    let vouched = format!(
        "{config}\n[[asset_packs]]\nid = \"sg.shared.assets.classic_base.v1\"\n\
         files = [\"{unlisted}\"]\n"
    );
    // It makes no difference if only one version of the pack has it.
    let version = format!("files_hash = \"sha256:{}\"\n", "0".repeat(64));
    for vouched in [vouched.clone(), vouched + &version] {
        folder.write("shared-core.toml", vouched);
        assert_eq!(about_objects(report_on(&folder, None)), (None, None));
        try_in(&folder, "camp", "enter ana").good();
    }
}

// ------------------------------------------------------------ space try

/// Plays actions in a Space of a folder.
fn try_in(folder: &Folder, space: &str, actions: &str) -> Ran {
    folder.write("actions.txt", actions);
    let config = "shared-core.toml";
    folder.shared_core(&["space", "try", config, space, "--script", "actions.txt"])
}

fn try_quiz(actions: &str) -> Ran {
    let folder = Folder::of(COMMUNITY);
    folder.write("actions.txt", actions);
    let config = "shared-core.toml";
    folder.shared_core(&[
        "space",
        "try",
        config,
        "quiz-night",
        "--script",
        "actions.txt",
    ])
}

#[test]
fn a_trial_ends_at_the_first_action_that_fails() {
    for (actions, reason) in [
        ("enter ana\nexpect a dragon", "line 2, `expect a dragon`"),
        (
            "enter ana\nuse ana Bartender",
            "there is no `Bartender` here",
        ),
        ("dance ana", "there is no action `dance`"),
        ("say ana hello", "ana is not in the Space"),
        ("! enter ana", "it should have failed"),
        (
            "enter ana without sg.shared.capability.scene.v1",
            "ana cannot enter",
        ),
    ] {
        let shown = try_quiz(&format!("{actions}\nenter late")).bad();
        assert_has(&shown, &[reason]);
        assert!(!shown.contains("late of"), "{shown}");
    }
}

#[test]
fn a_script_that_fails_fails_the_trial() {
    let folder = Folder::of(COMMUNITY);
    let quiz = folder.read("quiz.luau");
    folder.write(
        "quiz.luau",
        quiz + "\nspace.on('visitor.said', function() error('oh no') end)",
    );
    folder.write("actions.txt", "enter ana\nsay ana hello\nwait 1");
    let args = ["space", "try", "shared-core.toml", "quiz-night"];
    let args = [&args[..], &["--script", "actions.txt"]].concat();
    let shown = folder.shared_core(&args).bad();
    assert_has(
        &shown,
        &[
            "SCRIPT ERROR",
            "oh no",
            "something went wrong in the scripts",
        ],
    );
}

#[test]
fn whoever_types_actions_can_try_again() {
    let folder = Folder::of(COMMUNITY);
    let args = ["space", "try", "shared-core.toml", "quiz-night"];
    let typed = "enter ana\ndance ana\nlook ana\n";
    let shown = folder.shared_core_with(&args, typed).good();
    assert_has(
        &shown,
        &["there is no action `dance`", "Cantina quiz: \"Play\""],
    );
    let unknown = ["space", "try", "shared-core.toml", "nowhere"];
    assert_has(&folder.shared_core(&unknown).bad(), &["only `quiz-night`"]);
    let actions = folder.shared_core(&["space", "actions"]).good();
    assert_has(&actions, &["enter NAME", "expect TEXT"]);
}

#[test]
fn the_last_visitor_leaves_like_any_other_and_can_come_back() {
    let shown = try_quiz(
        "enter ana\nleave ana\nexpect ana leaves\n! say ana hello\n! look ana\n\
         enter ana\nexpect ana of\nlook ana\nexpect ana is at\n\
         enter bo\nleave ana\nexpect ana leaves\nleave bo\nexpect bo leaves\n! leave bo",
    )
    .good();
    assert_eq!(shown.matches("] ana leaves").count(), 2, "{shown}");
    assert_eq!(shown.matches("] bo leaves").count(), 1, "{shown}");
}

#[test]
fn a_wait_has_an_end() {
    for seconds in ["1e15", "1e17", "2592001"] {
        let shown = try_quiz(&format!("wait {seconds}")).bad();
        assert_has(&shown, &["nobody can wait longer than 30 days"]);
    }
    for seconds in ["1e30", "-1", "nan", "soon"] {
        let shown = try_quiz(&format!("wait {seconds}")).bad();
        assert_has(&shown, &["`wait` takes a number of seconds"]);
    }
    try_quiz("wait 2592000\nwait 2592000\nenter ana").good();

    let folder = Folder::of(COMMUNITY);
    let quiz = folder.read("quiz.luau");
    folder.write("quiz.luau", quiz + "\nspace.every(1, function() end)");
    let shown = try_in(&folder, "quiz-night", "wait 2592000").bad();
    assert_has(&shown, &["never come to rest"]);
}

#[test]
fn an_answer_with_a_mistake_can_be_given_again() {
    let folder = Folder::of(SPARRING);
    let args = ["space", "try", "shared-core.toml", "sparring-ring"];
    let typed = "enter ana from yourgalaxy
enter bo from yourgalaxy
command ana slash #melee at bo {\"weapon\": \"vibroblade\"}
reply ana {\"max_damage\": 420
reply ana 420
reply ana row {\"max_damage\": 420}
reply ana [420]
reply ana
reply ana {\"max_damage\": 420}
expect \"-42\" rise from bo
reply ana {}
";
    let shown = folder.shared_core_with(&args, typed).good();
    assert_eq!(shown.matches("is not a JSON object").count(), 5, "{shown}");
    assert!(!shown.contains("nothing of the sort"), "{shown}");
    assert_eq!(shown.matches("nobody waits for an answer").count(), 1);
}

const DUEL: &str = "community.yourname.server.script.duel.v1";

/// A cantina with a module that calls galaxies, in the `uses` or `uses_optional` of the space.
fn duel(uses: &str, script: &str) -> Folder {
    let folder = Folder::new();
    folder.write(
        "shared-core.toml",
        format!(
            "issuer_public_keys = []\n[[modules]]\nid = \"{DUEL}\"\npath = \"duel\"\n[[spaces]]\n\
             space_id = \"duel\"\nbuiltin_fixture = \"classic-cantina\"\n{uses} = [\"{DUEL}\"]\n"
        ),
    );
    fs::create_dir(folder.path("duel")).unwrap();
    folder.write(
        "duel/module.toml",
        format!(
            "id = \"{DUEL}\"\ndecides = [\"visitor.command\"]\n\
             [[attach]]\nscript = \"duel.luau\"\nto = \"space\"\n\
             [[attach]]\nscript = \"guest.luau\"\nto = \"visitors\"\n"
        ),
    );
    folder.write("duel/guest.luau", "print('guest', script.target.name)");
    let hooks = "local hooks = require('sg.server.capability.double_hooks.v1')\n";
    folder.write("duel/duel.luau", format!("{hooks}{script}"));
    folder
}

/// The module runs on the node alone, and still has nothing to do with whoever lacks what it needs.
#[test]
fn an_optional_module_that_runs_here_leaves_alone_whoever_lacks_what_it_needs() {
    let script = "hooks.add_rules{ { commands = { 'flee' }, block = true, notice = 'Stay.' } }
space.on('visitor.said', function(event) print('heard', event.visitor.name) end)
space.decide('visitor.command', function() return false end)";
    let enter = format!(
        "enter ana\nexpect guest ana\nenter bo from lowlight without {SYS_DOUBLE_HOOKS_V1}\n"
    );
    let folder = duel("uses_optional", script);
    let shown = try_in(
        &folder,
        "duel",
        &format!(
            "{enter}! expect guest bo\n! expect goes by\nsay bo hello\n! expect heard bo\n\
             say ana hello\nexpect heard ana\ncommand ana flee\nexpect Stay.\n\
             command ana slash\nexpect may not go ahead"
        ),
    )
    .good();
    assert_has(&shown, &["the galaxy of ana goes by 1 rule"]);

    // Whoever has it all is not told apart where the space requires it.
    let shown = try_in(&duel("uses", script), "duel", &enter).bad();
    assert_has(&shown, &["bo cannot enter"]);
    let both = "enter ana\nenter bo from lowlight\nexpect guest bo\nsay bo hello\nexpect heard bo";
    try_in(&duel("uses", script), "duel", both).good();
}

/// Whoever watches without the scene is shown none of its objects, and takes none from the others.
#[test]
fn a_spectator_without_the_scene_leaves_its_objects_to_those_who_take_part() {
    let folder = duel(
        &format!("spectators = [\"{SYS_SPATIAL_V1}\"]\nuses"),
        "local scene = require('sg.shared.capability.scene.v1')
local function put(name, x)
    local thing = scene.spawn{ template = 'object/tangible/wearables/shirt/shared_shirt_s03.iff',
        name = name, use_label = 'Look', position = { cell = 1, x = x, y = 0, z = -3 } }
    thing:on('object.used', function(event) print(event.visitor.name, 'used', name) end)
    return thing
end
local lamp = put('lamp', 1)
space.on('visitor.said', function(event)
    if event.data.text == 'swap' then scene.remove(lamp) put('chair', 2) end
end)",
    );
    let shown = try_in(
        &folder,
        "duel",
        &format!(
            "enter ana\nlook ana\nexpect lamp: \"Look\"\n\
             enter bo from lowlight without {SYS_SCENE_V1}\nexpect enters to watch\n\
             look ana\nexpect lamp: \"Look\"\nwalk ana to lamp\n\
             use ana lamp\nexpect ana used lamp\n\
             look bo\n! expect lamp\n! use bo lamp\n! walk bo to lamp\n\
             say ana swap\nexpect chair\nlook ana\n! expect lamp\nexpect chair: \"Look\"\n\
             leave ana\nenter cy\nlook cy\n! expect lamp\nuse cy chair\nexpect cy used chair\n\
             look bo\n! expect chair"
        ),
    )
    .good();
    assert_has(&shown, &["there is no `lamp` here"]);
}

/// A script waits five seconds for an answer, unless it gives up before.
#[test]
fn an_answer_goes_to_a_call_that_a_script_still_waits_for() {
    let folder = duel(
        "uses",
        "space.on('visitor.said', function(event)
    local name = event.data.text
    local call = hooks.call(event.visitor, name, {}, function(result, failed)
        print(name, if result then result.is else failed)
    end)
    if name == 'dropped' then call:cancel() end
end)",
    );
    let shown = try_in(
        &folder,
        "duel",
        "enter ana\nsay ana first\nwait 6\nexpect did not answer in time\n\
         ! reply ana {\"is\": \"late\"}\n\
         say ana second\nreply ana {\"is\": \"here\"}\nexpect second here\n\
         say ana dropped\nsay ana third\nreply ana {\"is\": \"there\"}\nexpect third there\n\
         say ana lost\nwait 6\nsay ana fourth\nfail ana busy\nexpect fourth busy\n\
         ! fail ana again",
    )
    .good();
    let nobody = "nobody waits for an answer of ana's galaxy";
    assert_eq!(shown.matches(nobody).count(), 2, "{shown}");
}

/// Everything around the cantina is closed, so there is no way out of it.
#[test]
fn a_walk_out_of_a_closed_scene_does_not_arrive() {
    let folder = Folder::of(COMMUNITY);
    let config = folder.path("shared-core.toml");
    let play = move |speed: f32, actions: &str| {
        let mut run = Setup::open(&config, None)?.runnable("quiz-night")?;
        run.config.scene.collision.metadata.max_run_speed = speed;
        Session::begin(run, 1, std::io::sink())?.run(actions)
    };
    let thread = std::thread::Builder::new().stack_size(Trial::STACK_BYTES);
    let played = move || {
        // The first step ends beyond the walls.
        let failed = play(1000.0, "enter ana\nwalk ana to 500 500").unwrap_err();
        // Whoever is there has arrived all the same.
        play(
            6.0,
            "enter ana\nwalk ana to Cantina quiz\nwalk ana to Cantina quiz",
        )
        .unwrap();
        format!("{failed:#}")
    };
    let failed = thread.spawn(played).unwrap().join().unwrap();
    assert_has(&failed, &["ana gets no further than", "no floor to go on"]);
}

#[test]
fn a_walk_goes_through_a_door_whatever_the_building_counts_from() {
    let folder = Folder::of(SPACE);
    // The step through the door goes from z = 2 outdoors to z = 2 in the first room.
    folder.replace("scene/scene.toml", "at = [0, 10]", "at = [0, 3]");
    folder.replace("scene/scene.toml", "at = [0, 0]", "at = [0, -1]");
    let actions = "enter ana\nwalk ana to 0 8 in room2\nexpect ana is at 0.0 8.0 in hut/room2";
    try_in(&folder, "camp", actions).good();
}

/// Plays actions in the camp, in which visitors run at a speed.
fn try_at_speed(folder: &Folder, speed: f32, actions: &'static str) -> anyhow::Result<()> {
    let config = folder.path("shared-core.toml");
    let play = move || {
        let mut run = Setup::open(&config, None)?.runnable("camp")?;
        run.config.scene.collision.metadata.max_run_speed = speed;
        Session::begin(run, 1, std::io::sink())?.run(actions)
    };
    let thread = std::thread::Builder::new().stack_size(Trial::STACK_BYTES);
    thread.spawn(play).unwrap().join().unwrap()
}

#[test]
fn a_walk_ends_even_if_it_leads_nowhere() {
    let folder = Folder::of(SPACE);
    let walk = "enter ana\nwalk ana to 0 -50";
    try_at_speed(&folder, 6.0, walk).unwrap();
    // Each step is long enough to count, and all of them together do not get there.
    let failed = try_at_speed(&folder, 0.005, walk).unwrap_err();
    let failed = format!("{failed:#}");
    assert_has(&failed, &["ana has not arrived after 10000 steps"]);

    // A script that sends visitors to and fro has them corrected, which ends the walk at once.
    folder.replace(
        "scripts/camp/module.toml",
        "id = \"camp\"",
        "id = \"camp\"\ndecides = [\"visitor.move\"]",
    );
    let camp = folder.read("scripts/camp/camp.luau");
    let bounce = "
local far = false
space.decide('visitor.move', function()
    far = not far
    return { x = 0, z = if far then -1 else 0 }
end)";
    folder.write("scripts/camp/camp.luau", camp + bounce);
    let failed = try_at_speed(&folder, 6.0, walk).unwrap_err();
    assert_has(&format!("{failed:#}"), &["ana is held at 0.0 -1.0"]);
}

// ------------------------------------------------------------ The scripts of the templates

#[test]
fn a_blow_counts_only_with_damage_that_a_weapon_can_do() {
    let folder = Folder::of(SPARRING);
    let enter = "enter ana from yourgalaxy\nenter bo from yourgalaxy\n";
    let blow = |damage: &str, comes: &str| {
        format!(
            "command ana slash #melee at bo {{\"weapon\": \"vibroblade\"}}\n\
             reply ana {{\"max_damage\": {damage}}}\nexpect {comes}\n"
        )
    };
    for damage in ["0", "-420", "1000001", "1e300", "\"420\"", "null"] {
        let actions = enter.to_owned() + &blow(damage, "Nobody can say");
        try_in(&folder, "sparring-ring", &actions).good();
    }
    // Whatever a blow counts is from 1 to a whole bout.
    for (damage, comes) in [
        ("0.5", "\"-1\" rise from bo"),
        ("420", "\"-42\" rise from bo"),
        ("1000000", "\"-100\" rise from bo"),
        ("1000000", "wins the bout"),
    ] {
        let actions = enter.to_owned() + &blow(damage, comes);
        try_in(&folder, "sparring-ring", &actions).good();
    }
}

#[test]
fn a_blow_at_another_galaxy_does_not_count_whoever_lets_it_through() {
    let folder = Folder::of(SPARRING);
    // The module's own question is not asked, as if another package had decided before it.
    folder.replace(
        "sparring.luau",
        "space.decide(\"visitor.command\", ",
        "select(\"#\", ",
    );
    let actions = "enter ana from yourgalaxy
enter bo from yourgalaxy
enter cy from another_galaxy
command ana slash #melee at cy {\"weapon\": \"vibroblade\"}
! expect is asked for the row
command ana slash #melee at bo {\"weapon\": \"vibroblade\"}
expect is asked for the row";
    try_in(&folder, "sparring-ring", actions).good();
}

#[test]
fn a_camp_that_empties_in_a_pause_has_one_round_at_a_time() {
    let folder = Folder::of(SPACE);
    let hides = "data = { hides = true }";
    // Only the first crate is left, so everybody knows where the supplies are.
    let scene = folder.read("scene/scene.toml");
    let (first, others) = scene.split_at(scene.find(hides).unwrap() + hides.len());
    let scene = first.to_owned() + &others.replace(hides, "");
    folder.write("scene/scene.toml", scene);
    let actions = "enter ana
walk ana to crate_north
use ana crate_north
expect found
leave ana
wait 5
enter ana
expect Supplies are hidden
wait 30
! expect Supplies are hidden
walk ana to crate_north
use ana crate_north
expect found
wait 15
expect Supplies are hidden";
    try_in(&folder, "camp", actions).good();
}

#[test]
fn a_camp_without_crates_has_no_hunt() {
    let folder = Folder::of(SPACE);
    folder.replace("scene/scene.toml", "data = { hides = true }", "");
    let actions = "enter ana\n! expect Supplies are hidden\nwait 60\nleave ana\nenter ana";
    let shown = try_in(&folder, "camp", actions).good();
    assert!(!shown.contains("SCRIPT ERROR"), "{shown}");
}

#[test]
fn a_quiz_finds_room_for_its_terminal_at_the_edge_of_a_scene() {
    let quiz = Folder::of(COMMUNITY);
    let folder = Folder::of(SPACE);
    let module = "community.yourname.server.script.quiz.v1";
    let config = folder.read("shared-core.toml");
    let config = config.replace("[[spaces]]", &format!("[[spaces]]\nuses = [\"{module}\"]"));
    let path = &quiz.0;
    let entry = format!("\n[[modules]]\nid = \"{module}\"\npath = {path:?}\n");
    folder.write("shared-core.toml", config + &entry);
    let actions = "enter ana\nlook ana\nexpect Cantina quiz: \"Play\", ";
    let beside = try_in(&folder, "camp", &format!("{actions}2 m away")).good();
    assert!(!beside.contains("SCRIPT ERROR"), "{beside}");
    folder.replace("scene/scene.toml", "at = [0, 0]", "at = [59, 0]");
    try_in(&folder, "camp", &format!("{actions}0 m away")).good();
}

// ------------------------------------------------------------ Scenes

#[test]
fn a_test_field_is_ready_to_build_on_and_marked_as_made_up() {
    let folder = Folder::new();
    let field = ["scene", "test-field", "field", "--world", "my_field"];
    folder.shared_core(&field).good();
    let check = ["scene", "check", "field/scene.toml"];
    let checked = folder.shared_core(&check);
    assert_has(&checked.errors, &["made-up files"]);
    assert_has(&checked.good(), &["sg.shared.assets.world.my_field.v1"]);
    let strict = [&check[..], &["--strict"]].concat();
    assert_has(&folder.shared_core(&strict).bad(), &["has warnings"]);
    // It overwrites nobody's work.
    assert_has(&folder.shared_core(&field).bad(), &["is not empty"]);
}

#[test]
fn the_catalogue_says_what_a_check_accepts() {
    let folder = Folder::of(SPACE);
    let crates = folder.shared_core(&["scene", "catalogue", "camp_crate"]);
    let crates = crates.good();
    let known = "object/tangible/camp/shared_camp_crate_s1.iff";
    assert!(crates.lines().any(|line| line == known), "{crates}");
    assert!(crates.lines().all(|line| line.contains("camp_crate")));

    let scene = "scene/scene.toml";
    let check = ["scene", "check", scene];
    let unlisted = "object/tangible/camp/shared_no_such_crate.iff";
    assert!(!folder.shared_core(&check).errors.contains("starter list"));
    folder.replace(scene, known, unlisted);
    // It may well exist, so this only warns.
    let checked = folder.shared_core(&check);
    assert_has(&checked.errors, &["starter list", unlisted]);
    checked.good();
}

// ------------------------------------------------------------ The entry for a Platform

/// The first block of a document that begins with a line, without the fence around it.
fn example(document: &str, first_line: &str) -> String {
    let text = fs::read_to_string(repository().join(document)).unwrap();
    let begin = format!("```toml\n{first_line}\n");
    let at = text.find(&begin);
    let at = at.unwrap_or_else(|| panic!("no example in {document}"));
    let block = &text[at + "```toml\n".len()..];
    block[..block.find("```").unwrap()].to_owned()
}

#[test]
fn the_entry_for_a_platform_is_one_that_a_platform_takes() {
    let folder = Folder::new();
    let keygen = || folder.shared_core(&["keygen"]).value("public_key");
    // Every key is another one, as each is for something else.
    let mut entry = example("docs/platform-runbook.md", "[[galaxies]]");
    while entry.contains("<base64>") {
        entry = entry.replacen("<base64>", &keygen(), 1);
    }
    let platform = "bind = \"127.0.0.1:0\"
public_url = \"https://platform.example.org\"
database = \"platform.sqlite\"
audience = \"platform.example.org\"
visit_key_dir = \"visit-keys\"
";
    folder.write("platform.toml", format!("{platform}\n{entry}"));
    let config = sg_platform::config::Config::from_file(&folder.path("platform.toml"));
    let config = config.unwrap_or_else(|error| panic!("{error:#}"));
    assert_eq!(config.galaxies[0].galaxy_id, "lowlight");
    assert!(config.galaxies[0].oauth.is_some());
}

// ------------------------------------------------------------ A node with visitors

/// `shared-core serve`, in a process of its own.
struct Node {
    child: Child,
    address: SocketAddr,
    /// What it printed since it began to listen, which is its log.
    log: Arc<Mutex<String>>,
}

impl Node {
    /// Hosts what is in the folder, on a free port.
    fn serve(folder: &Folder) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shared-core"));
        let args = ["serve", "--config", "shared-core.toml"];
        let command = command.args(args).args(["--bind", "127.0.0.1:0"]);
        let command = command.env("RUST_LOG", "info").current_dir(&folder.0);
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let address = lines.find_map(|line| {
            let line = line.ok()?;
            line.strip_prefix("listening=")?.parse().ok()
        });
        let log = Arc::new(Mutex::new(String::new()));
        let written = log.clone();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                *written.lock().unwrap() += &(line + "\n");
            }
        });
        Self {
            child,
            address: address.expect("the node listens"),
            log,
        }
    }

    async fn logs(&self, text: &str) {
        for _ in 0..200 {
            if self.log.lock().unwrap().contains(text) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("`{text}` is not in:\n{}", self.log.lock().unwrap());
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The key pair of an outside galaxy, with the tokens that it signs.
struct Signer<'a> {
    folder: &'a Folder,
    galaxy: &'static str,
    audience: Option<&'static str>,
}

impl<'a> Signer<'a> {
    /// Makes the pair and puts the public half into the node's configuration.
    fn new(folder: &'a Folder, galaxy: &'static str, audience: Option<&'static str>) -> Self {
        let pair = folder.shared_core(&["keygen"]);
        folder.write("adapter.key", pair.value("private_key"));
        folder.replace("shared-core.toml", NO_KEY, &pair.value("public_key"));
        Self {
            folder,
            galaxy,
            audience,
        }
    }

    fn mint(&self, command: &str, more: &[&str]) -> String {
        let key = ["--private-key-file", "adapter.key", "--origin", self.galaxy];
        let mut args = [&[command], &key[..], more].concat();
        if let Some(audience) = self.audience {
            args.extend(["--audience", audience]);
        }
        let token = self.folder.shared_core(&args).good();
        token.trim().to_owned()
    }

    fn admission(&self, space: &str, character: &str) -> EntryAdmission {
        let entry = ["--character", character, "--space", space];
        EntryAdmission {
            canonical_character_id: character.into(),
            home_oid: home_oid(character),
            space_id: space.into(),
            visit_token: self.mint("mint-token", &entry),
            shell: CharacterShell {
                canonical_character_id: character.into(),
                origin_galaxy_id: self.galaxy.into(),
                display_name: character.into(),
                species_template: SPECIES_HUMAN_FEMALE.into(),
                scale: 1.0,
                ..Default::default()
            },
            mode: EntryMode::CharacterSelect,
            in_world: None,
            client: None,
            ship: None,
        }
    }
}

fn home_oid(character: &str) -> u64 {
    character
        .bytes()
        .fold(44_000_000_000, |oid, byte| oid + u64::from(byte))
}

/// What the galaxy was asked to do with its doubles.
#[derive(Debug, PartialEq)]
enum Asked {
    Rules(usize),
    Run(String),
    Call(String),
    Row(String, String),
    Home(String),
}

/// A galaxy that writes down what it is asked, and has one weapon.
struct Galaxy(mpsc::UnboundedSender<Asked>);

impl edge::Doubles for Galaxy {
    fn follow(&mut self, _: &str, rules: Vec<OriginRule>) {
        let _ = self.0.send(Asked::Rules(rules.len()));
    }

    fn run(&mut self, command: AllowedCommand) {
        let _ = self.0.send(Asked::Run(command.command));
    }

    fn call(&mut self, _: &str, operation: &str, _: &Value) -> Answer {
        let _ = self.0.send(Asked::Call(operation.into()));
        Err(format!("there is no `{operation}` here"))
    }

    fn row(&mut self, table: &str, row: &str) -> Answer {
        let _ = self.0.send(Asked::Row(table.into(), row.into()));
        Ok(json!({ "max_damage": 100 }))
    }

    fn go_home(&mut self, character: &str) {
        let _ = self.0.send(Asked::Home(character.into()));
    }
}

/// An outside galaxy that is connected to a node through an Edge adapter.
struct Connected {
    clients: SocketAddr,
    entries: mpsc::Sender<(Vec<u8>, EntryAdmission)>,
    asked: mpsc::UnboundedReceiver<Asked>,
}

impl Connected {
    async fn to(node: &Node, signer: &Signer<'_>, space: &str, files: Option<&Path>) -> Self {
        let token = signer.mint("mint-adapter-token", &[]);
        let url = format!("ws://{}", node.address);
        let any = "127.0.0.1:0".parse().unwrap();
        let edge = edge::start(any, &url, signer.galaxy, token, &[space], files).await;
        let edge = edge.unwrap();
        let clients = edge.local_addr();
        let (entries, arriving) = mpsc::channel(4);
        let (sender, asked) = mpsc::unbounded_channel();
        tokio::spawn(edge::serve(edge, arriving, Galaxy(sender)));
        Self {
            clients,
            entries,
            asked,
        }
    }

    /// A player starts the game with a login token and arrives in the Space.
    async fn enter(&self, admission: EntryAdmission) -> SwgSourceTestClient {
        let character = admission.canonical_character_id.clone();
        let login_token = character.clone().into_bytes();
        let entry = (login_token.clone(), admission);
        self.entries.send(entry).await.unwrap();
        // The adapter has to know the token before the client brings it.
        while self.entries.capacity() < self.entries.max_capacity() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let login = ClientLogin::new(self.clients, login_token, home_oid(&character));
        let templates = classic_files().iter();
        let templates = templates.filter(|path| path.starts_with("object/"));
        let login = templates.fold(login, |login, path| login.with_template(path));
        SwgSourceTestClient::enter(login.with_template("object/building/test/shared_hut.iff")).await
    }

    async fn is_asked(&mut self) -> Asked {
        let asked = tokio::time::timeout(Duration::from_secs(20), self.asked.recv());
        asked.await.expect("the galaxy is asked in time").unwrap()
    }
}

fn told(world: &ClientWorld, text: &str) -> bool {
    let mut messages = world.system_messages.iter();
    messages.any(|message| message.contains(text))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outside_galaxy_visits_a_self_hosted_space() {
    let folder = Folder::of(SPACE);
    // The operator of the node and the team of the galaxy follow their guides.
    let signer = Signer::new(&folder, "outside", None);
    let checked = folder
        .shared_core(&["config", "check", "shared-core.toml"])
        .good();
    // Both the classic base and the space's world are asset packs a galaxy has to say it has.
    assert_has(
        &checked,
        &["only galaxies that list sg.shared.assets.classic_base.v1 and sg.shared.assets.world.starter_field.v1 among their asset packs"],
    );
    let list = [
        "scene",
        "client-files",
        "scene/client",
        "--out",
        "client-files.json",
    ];
    folder.shared_core(&list).good();
    // The made-up client has the field, and everything on the starter list.
    let mut files: Value = serde_json::from_str(&folder.read("client-files.json")).unwrap();
    let templates = files["templates"].as_array_mut().unwrap();
    let classic = classic_files().iter();
    templates.extend(
        classic
            .filter(|path| path.starts_with("object/"))
            .map(|path| json!(path)),
    );
    folder.write("client-files.json", files.to_string());

    let node = Node::serve(&folder);
    let list = folder.path("client-files.json");
    let mut galaxy = Connected::to(&node, &signer, "camp", Some(&list)).await;
    let ana = galaxy.enter(signer.admission("camp", "ana")).await;
    let bo = galaxy.enter(signer.admission("camp", "bo")).await;
    ana.wait_until("ana is welcomed", |world| {
        told(world, "Welcome to the camp")
    })
    .await;
    ana.say("Is somebody here?");
    bo.wait_until("bo hears ana", |world| {
        world
            .chat
            .iter()
            .any(|chat| chat.text.contains("somebody here"))
    })
    .await;

    // The board is 3.6 metres away and can be used from 5. No crate can be used from the entrance.
    let board = |world: &ClientWorld| world.thing("Notice board").map(|(oid, _)| oid);
    let world = ana
        .wait_until("the board is there", |world| board(world).is_some())
        .await;
    ana.use_object(board(&world).unwrap()).await;
    ana.wait_until("the board opens", |world| {
        world
            .pages
            .values()
            .any(|page| page.title == "Notice board")
    })
    .await;
    let north = |world: &ClientWorld| {
        let mut objects = world.objects.iter();
        let found = objects.find(|(oid, object)| {
            let place = world.place_of(**oid);
            let is_there = place.is_some_and(|place| (place.position[0] + 12.0).abs() < 0.5);
            object.name == "A supply crate" && is_there
        });
        found.map(|(oid, _)| *oid)
    };
    let world = ana
        .wait_until("the crate is there", |world| north(world).is_some())
        .await;
    let crate_oid = north(&world).unwrap();
    ana.use_object(crate_oid).await;
    ana.wait_until("the crate is too far away", |world| {
        told(world, "You are too far away to use that.")
    })
    .await;
    ana.walk(
        &[Place::new(0, -11.0, GROUND, 13.0)],
        5.5,
        Duration::from_millis(80),
    )
    .await;
    ana.use_object(crate_oid).await;
    ana.wait_until("the crate is searched", |world| {
        told(world, "Nothing but straw.") || told(world, "ana of outside found")
    })
    .await;

    // One leaves, and the other loses the node. Both are their galaxy's again.
    ana.log_out();
    assert_eq!(galaxy.is_asked().await, Asked::Home("ana".into()));
    let log = node.log.lock().unwrap().clone();
    assert!(!log.contains("ERROR"), "{log}");
    drop(node);
    assert_eq!(galaxy.is_asked().await, Asked::Home("bo".into()));
    assert_eq!(bo.world().faults, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_test_node_asks_a_galaxy_about_its_doubles() {
    let folder = Folder::of(DOUBLES);
    let signer = Signer::new(&folder, "yourgalaxy", Some("integration-test"));
    let node = Node::serve(&folder);
    let mut galaxy = Connected::to(&node, &signer, "doubles", None).await;
    let ana = galaxy.enter(signer.admission("doubles", "ana")).await;

    let mut asked = Vec::new();
    while asked.len() < 3 {
        asked.push(galaxy.is_asked().await);
    }
    let row = Asked::Row("datatables/weapon/weapons.tab".into(), "rifle_e11".into());
    for expected in [Asked::Rules(1), row, Asked::Call("test.echo".into())] {
        assert!(asked.contains(&expected), "{expected:?} in {asked:?}");
    }
    // The rule is applied without a question, so only the second one runs.
    ana.use_command("rangedshot", 0, "");
    ana.wait_until("the shot is held back", |world| {
        told(world, "A rule of the Space holds this back.")
    })
    .await;
    ana.use_command("meleehit", 0, "");
    assert_eq!(galaxy.is_asked().await, Asked::Run("meleehit".into()));
    ana.log_out();
    assert_eq!(galaxy.is_asked().await, Asked::Home("ana".into()));
    node.logs("the galaxy answers").await;
    node.logs("the galaxy says no: there is no `test.echo` here")
        .await;
}
