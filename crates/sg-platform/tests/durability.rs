//! The `sg-platform` program: what it refuses to start with, and what it still knows after being
//! killed.

mod support;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

use serde_json::{json, Value};
use sg_platform::config::{init, Config, EmailConfig, GalaxyStatus, Secrets, SpaceConfig};
use sg_platform::mail::CapturedMail;
use sg_platform_api::PresenceKey;
use support::{refusal, Browser, TempDir};

const PUBLIC_URL: &str = "http://127.0.0.1:7800";

/// Writes `platform.toml` and returns its path.
fn write_config(directory: &TempDir, change: impl FnOnce(&mut Config)) -> std::path::PathBuf {
    let mut config = support::config(PUBLIC_URL);
    config.database = "platform.sqlite".into();
    config.visit_key_dir = "visit-keys".into();
    config.admin_token_file = Some("admin.token".into());
    change(&mut config);
    let path = directory.path("platform.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    path
}

fn run(command: &str, config: &Path) -> Output {
    program(command, config).output().unwrap()
}

fn program(command: &str, config: &Path) -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_sg-platform"));
    program.arg(command).arg("--config").arg(config);
    program
}

/// A running program that does not outlive its test.
struct Running(Child, SocketAddr);

impl Running {
    fn start(config: &Path) -> Self {
        let mut child = program("serve", config)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let addr = line.trim().strip_prefix("listening=").unwrap();
        let addr = addr.parse().unwrap();
        Self(child, addr)
    }

    fn browser(&self) -> Browser {
        Browser::new(self.1, PUBLIC_URL, CapturedMail::default())
    }
}

impl Drop for Running {
    /// `SIGKILL`: no handler runs and nothing is flushed.
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn an_acknowledged_write_survives_being_killed() {
    let directory = TempDir::new();
    // Stands for the machine's `sendmail`.
    let (mailer, mail) = (directory.path("mailer"), directory.path("mail.txt"));
    let script = format!(
        "#!/bin/sh\nset -e\necho \"$@\" > '{0}'\ncat >> '{0}'\n",
        mail.display()
    );
    std::fs::write(&mailer, script).unwrap();
    std::fs::set_permissions(&mailer, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = write_config(&directory, |config| {
        config.email = Some(EmailConfig {
            from: "Shared Galaxies <no-reply@example.org>".into(),
            sendmail: mailer,
        });
    });
    assert!(run("init", &config).status.success());
    let prove = async |browser: &mut Browser| {
        let start = json!({"method": "email", "address": "mirren@example.org"});
        browser.post("/api/v1/sign-in", start).await.ok();
        let mail = std::fs::read_to_string(&mail).unwrap();
        assert!(mail.starts_with("-i -- mirren@example.org\nFrom: Shared Galaxies <"));
        assert!(mail.contains(&format!("{PUBLIC_URL}/passport#email=")));
        let (_, code) = mail.split_once("#email=").unwrap();
        let answer = browser.finish_email(code.lines().next().unwrap()).await;
        answer.ok().json::<Value>()["outcome"].clone()
    };

    let platform = Running::start(&config);
    let mut browser = platform.browser();
    assert_eq!(prove(&mut browser).await, "choose_handle");
    browser.choose_handle("mirren").await.ok();
    browser.publish().await;
    let entry = json!({"title": "Plays slitherhorn, badly"});
    browser.post("/api/v1/me/history", entry).await.ok();
    let session = browser.cookies.clone();
    drop(platform);

    let platform = Running::start(&config);
    let mut browser = platform.browser();
    let public = browser.get("/api/v1/passports/mirren").await.ok();
    assert!(public.body.contains("Plays slitherhorn, badly"));
    assert_eq!(prove(&mut browser).await, "signed_in");
    browser.cookies = session;
    browser.delete("/api/v1/me").await.ok();
    drop(platform);

    // So does a deletion.
    let platform = Running::start(&config);
    let gone = platform.browser().get("/api/v1/passports/mirren").await;
    assert_eq!(gone.error(), refusal(404, "not_found"));
}

#[test]
fn init_makes_missing_keys_once_and_prints_the_public_halves() {
    let directory = TempDir::new();
    let config = write_config(&directory, |config| {
        config.galaxies[3].status = GalaxyStatus::Closed;
    });
    let refused = run("serve", &config);
    assert!(!refused.status.success());
    let complaint = String::from_utf8(refused.stderr).unwrap();
    assert!(complaint.contains("sg-platform init"), "{complaint}");

    let first = run("init", &config);
    assert!(first.status.success());
    let block = String::from_utf8(first.stdout).unwrap();
    assert_eq!(
        String::from_utf8(run("init", &config).stdout).unwrap(),
        block
    );

    let parsed: toml::Table = block.parse().unwrap();
    let issuers = parsed["visit_issuers"].as_table().unwrap();
    let galaxies: Vec<&str> = issuers.keys().map(String::as_str).collect();
    assert_eq!(galaxies, ["emberwake", "lowlight", "tidewater"]);
    let private = std::fs::read_to_string(directory.path("visit-keys/lowlight.key")).unwrap();
    assert!(!block.contains(private.trim()));

    let shared = std::fs::read_to_string(directory.path("visit-keys/presence/node-1.key"));
    let shared = shared.unwrap();
    assert!(!block.contains(shared.trim()));

    let config = Config::from_file(&config).unwrap();
    let secrets = Secrets::load(&config).unwrap();
    assert_eq!(format!("{secrets:?}"), "Secrets(..)");
    assert_eq!(
        secrets.presence_key("node-1"),
        PresenceKey::parse(&shared).as_ref()
    );
    assert!(secrets.presence_key("node-2").is_none());
    assert!(secrets.visit_key("lowlight").is_some());
    assert!(secrets.visit_key("northstar").is_none());
}

/// A Platform from before there were presence keys starts as it did, and counts no nights.
#[test]
fn a_presence_key_may_be_missing_but_not_wrong() {
    let directory = TempDir::new();
    let path = write_config(&directory, |_| {});
    let config = Config::from_file(&path).unwrap();
    init(&config).unwrap();
    let key = directory.path("visit-keys/presence/node-1.key");
    std::fs::write(&key, "no key at all").unwrap();
    let refused = format!("{:#}", Secrets::load(&config).unwrap_err());
    assert!(refused.contains("holds no presence key"), "{refused}");
    assert!(!refused.contains("no key at all"));
    std::fs::remove_file(&key).unwrap();
    let secrets = Secrets::load(&config).unwrap();
    assert!(secrets.presence_key("node-1").is_none());
}

#[test]
fn secrets_that_others_can_read_are_refused() {
    let directory = TempDir::new();
    let path = write_config(&directory, |_| {});
    let config = Config::from_file(&path).unwrap();
    init(&config).unwrap();
    for secret in [
        "visit-keys/tidewater.key",
        "visit-keys/presence/node-1.key",
        "admin.token",
    ] {
        let secret = directory.path(secret);
        let set_mode = |mode| {
            std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        assert!(Secrets::load(&config).is_ok());
        for mode in [0o640, 0o604] {
            set_mode(mode);
            let refused = Secrets::load(&config).unwrap_err().to_string();
            assert!(refused.contains("chmod 600"), "{refused}");
        }
        assert!(!run("serve", &path).status.success());
        set_mode(0o600);
    }
}

/// A Shared Space with these tags.
fn tagged(tags: &[&str]) -> SpaceConfig {
    let space = json!({
        "space_id": "cantina",
        "node_id": "node-1",
        "name": "Cantina",
        "scene_id": "classic/cantina_s01",
        "opening": "always",
        "access": { "kind": "public" },
        "tags": tags,
    });
    serde_json::from_value(space).unwrap()
}

#[test]
fn an_unsafe_configuration_is_refused() {
    let base = support::config(PUBLIC_URL);
    assert!(base.check().is_ok());
    let refused = |change: fn(&mut Config), reason: &str| {
        let mut config = base.clone();
        change(&mut config);
        let error = format!("{:#}", config.check().expect_err(reason));
        assert!(error.contains(reason), "{error}");
    };
    refused(|c| c.bind = "0.0.0.0:7800".into(), "beyond loopback");
    refused(|c| c.bind = "localhost".into(), "`bind`");
    refused(
        |c| c.public_url = "http://platform.example.org".into(),
        "`public_url`",
    );
    refused(
        |c| c.public_url = "https://platform.example.org/".into(),
        "as browsers do",
    );
    refused(
        |c| c.public_url = "https://platform.example.org/x".into(),
        "as browsers do",
    );
    refused(|c| c.audience = String::new(), "`audience`");
    refused(
        |c| c.galaxies[1].galaxy_id = "lowlight".into(),
        "listed twice",
    );
    refused(|c| c.galaxies[0].galaxy_id = "../etc".into(), "`galaxy_id`");
    refused(|c| c.galaxies[0].color = "red".into(), "`color`");
    refused(
        |c| c.galaxies[0].adapter_public_keys = vec!["x".into()],
        "adapter_public_keys",
    );
    refused(
        |c| c.galaxies[0].history_public_keys[0].key = "x".into(),
        "history_public_keys",
    );
    refused(
        |c| c.nodes[0].gateway_url = "ws://node.example.org".into(),
        "`gateway_url`",
    );
    for node_id in ["", "../lowlight", ".key", "node 1"] {
        let mut config = base.clone();
        config.nodes[0].node_id = node_id.into();
        let error = format!("{:#}", config.check().expect_err(node_id));
        assert!(error.contains("`node_id`"), "{error}");
    }
    refused(
        |c| {
            let mut other = c.nodes[0].clone();
            other.node_id = "Node-1".into();
            c.nodes.push(other);
        },
        "differ only in case",
    );
    refused(
        |c| c.nodes[0].node_audience = String::new(),
        "`node_audience`",
    );
    refused(
        |c| c.spaces = vec![tagged(&["entertainers", "gambling"])],
        "gambling",
    );
    refused(
        |c| {
            c.spaces = vec![tagged(&[
                "lowlight/a",
                "lowlight/b",
                "lowlight/c",
                "pvp",
                "crafting",
                "pilots",
            ])]
        },
        "At most 5",
    );
    let mut tagged_well = base.clone();
    tagged_well.spaces = vec![tagged(&[
        "entertainers",
        "lowlight/a",
        "pvp",
        "crafting",
        "pilots",
    ])];
    assert!(tagged_well.check().is_ok());

    let mut open_to_all = base.clone();
    open_to_all.bind = "0.0.0.0:7800".into();
    open_to_all.allow_non_loopback_plaintext = true;
    assert!(open_to_all.check().is_ok());

    for endpoint in [
        "authorization_endpoint",
        "token_endpoint",
        "characters_endpoint",
    ] {
        for (url, accepted) in [
            ("https://lowlight.example/oauth", true),
            ("http://127.0.0.1:9000/oauth", true),
            ("http://lowlight.example/oauth", false),
            ("https://user:pass@lowlight.example/oauth", false),
            ("file:///etc/passwd", false),
        ] {
            let mut oauth = json!({
                "client_id": "shared-galaxies",
                "authorization_endpoint": "https://lowlight.example/a",
                "token_endpoint": "https://lowlight.example/t",
                "characters_endpoint": "https://lowlight.example/c",
            });
            oauth[endpoint] = json!(url);
            let mut config = base.clone();
            config.galaxies[0].oauth = Some(serde_json::from_value(oauth).unwrap());
            assert_eq!(config.check().is_ok(), accepted, "{endpoint} {url}");
        }
    }
}

#[test]
fn the_example_configuration_can_be_read() {
    let key = support::config(PUBLIC_URL).nodes[0].public_keys[0].clone();
    let example = include_str!("support/platform.toml").replace("<base64>", &key);
    let directory = TempDir::new();
    let path = directory.path("platform.toml");
    std::fs::write(&path, &example).unwrap();
    let config = Config::from_file(&path).unwrap();
    assert!(config.is_https());
    assert!(!config.allow_loopback_http_manifests);
    assert_eq!(config.public_url, "https://app.sharedgalaxies.org");
    assert_eq!(config.audience, "app.sharedgalaxies.org");
    assert_eq!(config.sign_in_provider("discord").unwrap().name, "Discord");
    let mail = example.replace("/usr/sbin/sendmail", "bin/mail");
    std::fs::write(&path, mail).unwrap();
    let email = Config::from_file(&path).unwrap().email.unwrap();
    assert_eq!(email.sendmail, directory.path("bin/mail"), "from the file");
    // A bare name in a file that was given by a relative path is not one to look for in `PATH`.
    let root = std::env::current_dir().unwrap();
    let mut relative: std::path::PathBuf = root.components().skip(1).map(|_| "..").collect();
    relative.push(path.strip_prefix("/").unwrap());
    let bare = example.replace("/usr/sbin/sendmail", "mail");
    std::fs::write(&path, bare).unwrap();
    let bare = Config::from_file(&relative).unwrap().email.unwrap();
    assert!(bare.sendmail.is_absolute() && bare.sendmail.ends_with("mail"));
    let missing = email.check_program().unwrap_err().to_string();
    assert!(missing.contains("cannot find"), "{missing}");
    std::fs::create_dir(directory.path("bin")).unwrap();
    std::fs::write(directory.path("bin/mail"), "").unwrap();
    assert!(email.check_program().is_err(), "nobody can run it");
    let anyone = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(directory.path("bin/mail"), anyone).unwrap();
    email.check_program().unwrap();
    assert!(config.galaxies[0].links_by_code() && config.galaxies[0].login().is_some());
    assert!(config.galaxies[0].history_public_keys[1].retired);
    assert_eq!(config.spaces[0].schedulers, ["mirren"]);
    assert_eq!(config.database, directory.path("platform.sqlite"));

    // What a file says nothing about: a code in the game is fine, signing in with a galaxy is not.
    let left_out = ["link_codes = true", "sign_in = true "].iter();
    let silent = left_out.fold(example.clone(), |text, line| {
        assert!(text.contains(line));
        text.replace(line, "#")
    });
    std::fs::write(&path, silent).unwrap();
    let silent = Config::from_file(&path).unwrap();
    assert!(silent.galaxies[0].links_by_code());
    assert!(!silent.galaxies[0].login().unwrap().sign_in);

    let with_loopback = format!("allow_loopback_http_manifests = true\n{example}");
    std::fs::write(&path, with_loopback).unwrap();
    assert!(
        Config::from_file(&path)
            .unwrap()
            .allow_loopback_http_manifests
    );

    let misspelled = example.replace("retired", "retried");
    std::fs::write(&path, misspelled).unwrap();
    assert!(Config::from_file(&path).is_err());
}
