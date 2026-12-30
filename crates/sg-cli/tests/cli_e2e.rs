//! End-to-end tests for the `shared-core` CLI (`keygen`, `mint-token`, `serve` with TOML config
//! and `.sgcol` files, and `serve --dev-demo`) connected to real WebSocket Origin Adapters.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use sg_assets::{
    BundleBuildConfig, BundleBuilder, ManifestSigner, ManifestTemplateKind, SignedAssetManifest,
};
use sg_cli::config::{start_from_file, ServerConfig};
use sg_cli::keys::{generate_keypair, parse_verifying_key, GeneratedKeypair};
use sg_collision::classic_cantina_collision;
use sg_modules::{AssetPackRequirement, ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_proto::{
    AdapterHello, AssetPackClaim, CharacterShell, ClientSupport, EnterSpaceRequest, ErrorCode,
    ModerationAction, ModerationCommand, ModuleFrame, Payload, SgEnvelope, SpatialChat, SuiKind,
    VisitRole, VisitorKicked, WireFormat,
};
use sg_space::{AdapterTokenVerifier, VisitTokenVerifier};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const BIN: &str = env!("CARGO_BIN_EXE_shared-core");
const SYS_ENTERTAIN_V1: &str = "sg.shared.capability.entertain.v1";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("sg-cli-test-{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct WsAdapter {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    format: WireFormat,
    next_seq: u64,
}

impl WsAdapter {
    async fn connect(
        addr: SocketAddr,
        format: WireFormat,
        galaxy: &str,
        caps: &[&str],
        auth_token: String,
    ) -> Self {
        let (adapter, reply) = Self::say_hello(addr, format, galaxy, caps, auth_token).await;
        assert!(
            matches!(reply, Some(Payload::CoreWelcome(_))),
            "expected CoreWelcome, got {reply:?}"
        );
        adapter
    }

    /// Opens a connection and returns the reply to its `AdapterHello`.
    async fn say_hello(
        addr: SocketAddr,
        format: WireFormat,
        galaxy: &str,
        caps: &[&str],
        auth_token: String,
    ) -> (Self, Option<Payload>) {
        let query = match format {
            WireFormat::Protobuf => "",
            WireFormat::Json => "?format=json",
        };
        let (socket, _) = tokio::time::timeout(
            Duration::from_secs(5),
            tokio_tungstenite::connect_async(format!("ws://{addr}/{query}")),
        )
        .await
        .expect("connect timeout")
        .expect("ws connect");

        let mut adapter = Self {
            socket,
            format,
            next_seq: 1,
        };
        adapter
            .send(
                0,
                AdapterHello {
                    origin_galaxy_id: galaxy.into(),
                    adapter_name: "cli-test".into(),
                    adapter_version: "0.1.0".into(),
                    supports: caps.iter().map(|s| (*s).to_owned()).collect(),
                    asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()],
                    auth_token,
                    ..Default::default()
                },
            )
            .await;
        let reply = adapter.recv().await.payload;
        (adapter, reply)
    }

    async fn send(&mut self, visit_id: u64, payload: impl Into<Payload>) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        let envelope = SgEnvelope::new(seq, visit_id, payload);
        let bytes = self.format.encode(&envelope).unwrap();
        let msg = match self.format {
            WireFormat::Protobuf => Message::Binary(bytes),
            WireFormat::Json => Message::Text(String::from_utf8(bytes).unwrap()),
        };
        self.socket.send(msg).await.unwrap();
        seq
    }

    async fn recv(&mut self) -> SgEnvelope {
        let msg = tokio::time::timeout(Duration::from_secs(5), self.socket.next())
            .await
            .expect("recv timeout")
            .expect("stream closed")
            .expect("ws error");
        let bytes = match (self.format, msg) {
            (WireFormat::Protobuf, Message::Binary(b)) => b,
            (WireFormat::Json, Message::Text(t)) => t.into_bytes(),
            other => panic!("unexpected ws message: {other:?}"),
        };
        self.format.decode(&bytes).unwrap()
    }

    /// The next envelope that fits. Others are dropped.
    async fn recv_until(&mut self, fits: impl Fn(&Payload) -> bool) -> SgEnvelope {
        loop {
            let envelope = self.recv().await;
            if envelope.payload.as_ref().is_some_and(&fits) {
                return envelope;
            }
        }
    }
}

fn cli_keygen_json() -> GeneratedKeypair {
    let output = Command::new(BIN)
        .args(["keygen", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "keygen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn cli_mint_token(private_key: &str, origin: &str, character: &str, space: &str) -> String {
    let output = Command::new(BIN)
        .args([
            "mint-token",
            "--private-key",
            private_key,
            "--origin",
            origin,
            "--character",
            character,
            "--space",
            space,
            "--ttl-secs",
            "300",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mint-token failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn cli_mint_adapter_token(private_key: &str, origin: &str) -> String {
    let output = Command::new(BIN)
        .args(["mint-adapter-token", "--origin", origin])
        .env("SG_PRIVATE_KEY", private_key)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mint-adapter-token failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn unix_now() -> u64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since_epoch.as_secs()
}

fn shell(galaxy: &str, character: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy.into(),
        display_name: format!("{character}@{galaxy}"),
        species_template: "object/creature/player/shared_human_male.iff".into(),
        scale: 1.0,
        ..Default::default()
    }
}

#[test]
fn keygen_and_mint_token_cli_round_trip() {
    // Plain text keygen output format.
    let plain = Command::new(BIN).arg("keygen").output().unwrap();
    assert!(plain.status.success());
    let stdout = String::from_utf8(plain.stdout).unwrap();
    assert!(stdout.contains("public_key="));
    assert!(stdout.contains("private_key="));

    // JSON keygen + mint-token (single-use by default -> sgvt2.) + verification.
    let pair = cli_keygen_json();
    let token = cli_mint_token(&pair.private_key, "restoration", "resto:han", "cantina");
    assert!(token.starts_with("sgvt2."), "{token}");

    let verifier = VisitTokenVerifier::new([parse_verifying_key(&pair.public_key).unwrap()]);
    let now = unix_now();
    let claims = verifier
        .verify(&token, "restoration", "cantina", now)
        .unwrap();
    assert_eq!(claims.canonical_character_id, "resto:han");
    assert_eq!(claims.origin_galaxy_id, "restoration");
    assert_eq!(claims.space_id, "cantina");
    assert!(
        claims
            .admission_id
            .as_deref()
            .is_some_and(|id| !id.is_empty()),
        "CLI-minted visit tokens must carry an auto-generated admission_id by default"
    );
    // Replaying the default CLI-minted visit token must be rejected.
    assert!(verifier
        .verify(&token, "restoration", "cantina", now)
        .is_err());

    // `--reusable` omits `admission_id` and produces a legacy `sgvt1.` token when no audience is set.
    let reusable_out = Command::new(BIN)
        .args([
            "mint-visit-token",
            "--private-key",
            &pair.private_key,
            "--origin",
            "restoration",
            "--character",
            "resto:han",
            "--space",
            "cantina",
            "--reusable",
        ])
        .output()
        .unwrap();
    assert!(
        reusable_out.status.success(),
        "mint-visit-token --reusable failed: {}",
        String::from_utf8_lossy(&reusable_out.stderr)
    );
    let reusable_token = String::from_utf8(reusable_out.stdout)
        .unwrap()
        .trim()
        .to_owned();
    assert!(reusable_token.starts_with("sgvt1."), "{reusable_token}");
    let reusable_claims = verifier
        .verify(&reusable_token, "restoration", "cantina", now)
        .unwrap();
    assert_eq!(reusable_claims.admission_id, None);
    assert!(verifier
        .verify(&reusable_token, "restoration", "cantina", now)
        .is_ok());

    // Also test `--private-key-file`.
    let dir = TempDir::new("keyfile");
    let key_file = dir.path().join("issuer.key");
    fs::write(&key_file, format!("{}\n", pair.private_key)).unwrap();
    let from_file = Command::new(BIN)
        .args([
            "mint-token",
            "--private-key-file",
            key_file.to_str().unwrap(),
            "--origin",
            "swg-source",
            "--character",
            "src:greedo",
            "--space",
            "cantina",
            "--ttl-secs",
            "120",
        ])
        .output()
        .unwrap();
    assert!(from_file.status.success());
    let file_token = String::from_utf8(from_file.stdout)
        .unwrap()
        .trim()
        .to_owned();
    let file_claims = verifier
        .verify(&file_token, "swg-source", "cantina", now)
        .unwrap();
    assert_eq!(file_claims.canonical_character_id, "src:greedo");
}

#[test]
fn mint_adapter_token_cli_issues_a_token_for_one_origin_galaxy() {
    let pair = cli_keygen_json();
    let verifier = AdapterTokenVerifier::new([parse_verifying_key(&pair.public_key).unwrap()]);

    let token = cli_mint_adapter_token(&pair.private_key, "restoration");

    assert!(verifier.verify(&token, "restoration", unix_now()).is_ok());
    assert!(verifier.verify(&token, "swg-source", unix_now()).is_err());
}

/// What an adapter says about a client that shows performances and has the classic content.
fn entertaining_client() -> ClientSupport {
    ClientSupport {
        capabilities: vec![SYS_SPATIAL_V1.into(), SYS_ENTERTAIN_V1.into()],
        asset_packs: vec![AssetPackClaim {
            pack_id: ASSETS_CLASSIC_BASE_V1.into(),
            catalog_hash: String::new(),
        }],
    }
}

#[tokio::test]
async fn toml_config_loads_sgcol_and_builtin_fixture_and_serves_full_flow() {
    let dir = TempDir::new("toml-serve");
    let pair = cli_keygen_json();

    // Write a compiled `.sgcol` file beside the TOML config to exercise relative path loading.
    let sgcol_bytes = classic_cantina_collision().to_bytes().unwrap();
    fs::write(dir.path().join("cantina.sgcol"), sgcol_bytes).unwrap();

    let config_path = dir.path().join("shared-core.toml");
    let toml_text = format!(
        r#"
bind = "127.0.0.1:0"
issuer_public_keys = ["{}"]

[[spaces]]
space_id = "cantina"
scene_id = "classic/tatooine_cantina_s01"
collision_path = "cantina.sgcol"
max_visitors = 16
spatial_chat_range = 24.0
uses = ["{SYS_ENTERTAIN_V1}"]
scene = {{ asset_packs = ["{ASSETS_CLASSIC_BASE_V1}"] }}

[[spaces.moderators]]
origin_galaxy_id = "restoration"
canonical_character_id = "resto:mod"

[[spaces]]
space_id = "lounge"
builtin_fixture = "classic-cantina"
"#,
        pair.public_key
    );
    fs::write(&config_path, toml_text).unwrap();

    let server = start_from_file(&config_path, None).await.unwrap();
    let addr = server.local_addr();

    let caps = &[SYS_SPATIAL_V1, SYS_ENTERTAIN_V1];
    let resto_auth = cli_mint_adapter_token(&pair.private_key, "restoration");
    let source_auth = cli_mint_adapter_token(&pair.private_key, "swg-source");
    let (_, reply) = WsAdapter::say_hello(
        addr,
        WireFormat::Json,
        "restoration",
        caps,
        source_auth.clone(),
    )
    .await;
    let Some(Payload::ErrorResponse(refusal)) = reply else {
        panic!("expected ErrorResponse, got {reply:?}");
    };
    assert_eq!(refusal.code(), ErrorCode::InvalidAdapterToken);

    let mut resto =
        WsAdapter::connect(addr, WireFormat::Protobuf, "restoration", caps, resto_auth).await;
    let mut source =
        WsAdapter::connect(addr, WireFormat::Json, "swg-source", caps, source_auth).await;

    // Mint real tokens via the CLI binary.
    let mod_token = cli_mint_token(&pair.private_key, "restoration", "resto:mod", "cantina");
    let greedo_token = cli_mint_token(&pair.private_key, "swg-source", "src:greedo", "cantina");

    resto
        .send(
            0,
            EnterSpaceRequest {
                space_id: "cantina".into(),
                visit_token: mod_token,
                character_shell: Some(shell("restoration", "resto:mod")),
                client_support: Some(entertaining_client()),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(mod_resp)) = resto.recv().await.payload else {
        panic!("expected mod EnterSpaceResp");
    };
    assert_eq!(mod_resp.rejection, None);
    let mod_visit = mod_resp.visit_id;

    source
        .send(
            0,
            EnterSpaceRequest {
                space_id: "cantina".into(),
                visit_token: greedo_token,
                character_shell: Some(shell("swg-source", "src:greedo")),
                client_support: Some(entertaining_client()),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(greedo_resp)) = source.recv().await.payload else {
        panic!("expected greedo EnterSpaceResp");
    };
    assert_eq!(greedo_resp.rejection, None);
    let greedo_visit = greedo_resp.visit_id;
    let _ = resto.recv().await; // VisitorJoined

    // Frames of a Capability that the space uses are routed.
    let module_frame = ModuleFrame {
        module_id: SYS_ENTERTAIN_V1.into(),
        message_type: 9,
        payload: vec![10, 20, 30],
    };
    resto.send(mod_visit, module_frame.clone()).await;
    let delivered = source.recv().await;
    assert_eq!(delivered.visit_id, mod_visit);
    assert_eq!(delivered.payload, Some(module_frame.into()));

    // Configured moderator bans Greedo from `cantina`.
    resto
        .send(
            mod_visit,
            ModerationCommand {
                action: ModerationAction::BanFromSpace.into(),
                target_visit_id: greedo_visit,
                reason: "disruptive".into(),
            },
        )
        .await;
    let kicked = source.recv().await;
    assert_eq!(
        kicked.payload,
        Some(
            VisitorKicked {
                reason: "disruptive".into(),
                banned_from_space: true,
            }
            .into()
        )
    );
    let _ = resto.recv().await; // VisitorLeft

    // Greedo is still admitted to `lounge` (built-in fixture space).
    let lounge_token = cli_mint_token(&pair.private_key, "swg-source", "src:greedo", "lounge");
    source
        .send(
            0,
            EnterSpaceRequest {
                space_id: "lounge".into(),
                visit_token: lounge_token,
                character_shell: Some(shell("swg-source", "src:greedo")),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(lounge_resp)) = source.recv().await.payload else {
        panic!("expected lounge EnterSpaceResp");
    };
    assert_eq!(lounge_resp.rejection, None);

    server.shutdown().await;
}

#[tokio::test]
async fn serve_dev_demo_binary_accepts_minted_token_and_serves_sui() {
    let mut child = Command::new(BIN)
        .args(["serve", "--dev-demo", "--bind", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shared-core serve --dev-demo");

    let stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout);
    let mut listening: Option<SocketAddr> = None;
    let mut private_key: Option<String> = None;

    for _ in 0..8 {
        let mut line = String::new();
        let read = reader.read_line(&mut line).unwrap();
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("listening=") {
            listening = Some(val.parse().unwrap());
        } else if let Some(val) = trimmed.strip_prefix("private_key=") {
            private_key = Some(val.to_owned());
        }
        if listening.is_some() && private_key.is_some() {
            break;
        }
    }

    let addr = listening.expect("dev-demo printed listening=<addr>");
    let priv_key = private_key.expect("dev-demo printed private_key=<b64>");

    let token = cli_mint_token(&priv_key, "restoration", "resto:demo", "classic-cantina");
    let mut adapter = WsAdapter::connect(
        addr,
        WireFormat::Json,
        "restoration",
        &[SYS_SPATIAL_V1],
        cli_mint_adapter_token(&priv_key, "restoration"),
    )
    .await;

    adapter
        .send(
            0,
            EnterSpaceRequest {
                space_id: "classic-cantina".into(),
                visit_token: token,
                character_shell: Some(shell("restoration", "resto:demo")),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(entered)) = adapter.recv().await.payload else {
        panic!("expected EnterSpaceResp");
    };
    assert_eq!(entered.rejection, None);

    // Trigger `/info` SUI against the live `shared-core` child process.
    adapter
        .send(
            entered.visit_id,
            SpatialChat {
                text: "/info".into(),
                ..Default::default()
            },
        )
        .await;
    let sui_frame = adapter.recv().await;
    let Some(Payload::SuiOpen(sui)) = sui_frame.payload else {
        panic!("expected SuiOpen, got {sui_frame:?}");
    };
    assert_eq!(sui.kind(), SuiKind::MessageBox);
    assert!(sui.title.contains("classic-cantina"));

    // Send a bad module frame to confirm clean error handling in the live binary.
    adapter
        .send(
            entered.visit_id,
            ModuleFrame {
                module_id: "sg.shared.capability.unknown.v1".into(),
                message_type: 1,
                payload: vec![],
            },
        )
        .await;
    let err_frame = adapter.recv().await;
    let Some(Payload::ErrorResponse(err)) = err_frame.payload else {
        panic!("expected ErrorResponse, got {err_frame:?}");
    };
    assert_eq!(err.code(), ErrorCode::ModuleNotDeclared);

    // Gracefully terminate the child process (SIGTERM on Unix, kill fallback elsewhere).
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        let status = child.wait().unwrap();
        assert!(
            status.success(),
            "expected clean SIGTERM exit, got {status}"
        );
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Runs `serve --dev-demo` with extra arguments and returns all it printed before being stopped.
fn dev_demo_stdout(extra: &[&str]) -> String {
    let mut child = Command::new(BIN)
        .args(["serve", "--dev-demo", "--bind", "127.0.0.1:0"])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut printed = String::new();
    while !printed.contains("public_key=") {
        assert_ne!(reader.read_line(&mut printed).unwrap(), 0, "{printed}");
    }
    // Everything is flushed before the server waits to be stopped, but only the end of the stream
    // proves that nothing follows.
    std::thread::sleep(Duration::from_millis(200));
    child.kill().unwrap();
    reader.read_to_string(&mut printed).unwrap();
    child.wait().unwrap();
    printed
}

#[test]
fn dev_demo_prints_only_a_private_key_it_generated() {
    let pair = generate_keypair();

    let supplied = dev_demo_stdout(&["--dev-private-key", &pair.private_key]);
    assert!(supplied.contains(&pair.public_key), "{supplied}");
    assert!(!supplied.contains(&pair.private_key), "{supplied}");
    assert!(!supplied.contains("private_key="), "{supplied}");

    assert!(dev_demo_stdout(&[]).contains("private_key="));
}

#[tokio::test]
async fn a_non_loopback_bind_must_be_configured_as_behind_tls() {
    let config = |allowance: &str| {
        let public_key = generate_keypair().public_key;
        ServerConfig::from_toml_str(&format!(
            r#"
            bind = "0.0.0.0:0"
            issuer_public_keys = ["{public_key}"]
            {allowance}
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            "#
        ))
        .unwrap()
    };

    let refused = config("").start_server(None).await.err().expect("refused");
    assert!(
        format!("{refused:#}").contains("TLS is required"),
        "{refused:#}"
    );

    let allowed = config("allow_non_loopback_plaintext = true");
    allowed.start_server(None).await.unwrap().shutdown().await;
}

#[tokio::test]
async fn a_space_that_uses_nothing_still_requires_the_base_contract() {
    let pair = generate_keypair();
    let config = ServerConfig::from_toml_str(&format!(
        r#"
        bind = "127.0.0.1:0"
        issuer_public_keys = ["{}"]
        [[spaces]]
        space_id = "cantina"
        builtin_fixture = "classic-cantina"
        "#,
        pair.public_key
    ))
    .unwrap();
    let server = config.start_server(None).await.unwrap();
    let auth = cli_mint_adapter_token(&pair.private_key, "restoration");
    let mut adapter = WsAdapter::connect(
        server.local_addr(),
        WireFormat::Json,
        "restoration",
        &[SYS_ENTERTAIN_V1],
        auth,
    )
    .await;

    let request = EnterSpaceRequest {
        space_id: "cantina".into(),
        visit_token: cli_mint_token(&pair.private_key, "restoration", "resto:han", "cantina"),
        character_shell: Some(shell("restoration", "resto:han")),
        ..Default::default()
    };
    adapter.send(0, request).await;

    let Some(Payload::EnterSpaceResp(answer)) = adapter.recv().await.payload else {
        panic!("expected EnterSpaceResp");
    };
    let rejection = answer.rejection.expect("entry refused");
    assert_eq!(rejection.code(), ErrorCode::AdmissionRejected);
    let missing = rejection.missing_from_galaxy.expect("the galaxy lacks it");
    assert_eq!(missing.requirements, [SYS_SPATIAL_V1]);
    server.shutdown().await;
}

/// Requirements follow from the scene, the scripts and every module that these lead to.
#[tokio::test]
async fn requirements_are_worked_out_from_what_a_space_is_made_of() {
    let pair = generate_keypair();
    let config = |modules: &str, space: &str| {
        ServerConfig::from_toml_str(&format!(
            r#"
            bind = "127.0.0.1:0"
            issuer_public_keys = ["{}"]
            [[asset_packs]]
            id = "sg.shared.assets.stage.v1"
            [[asset_packs]]
            id = "sg.shared.assets.costumes.v1"
            {modules}
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            {space}
            "#,
            pair.public_key
        ))
    };
    let modules = r#"
        [[modules]]
        id = "sg.server.script.revue.v1"
        requires = ["sg.server.script.dance.v2"]
        [[modules]]
        id = "sg.server.script.dance.v2"
        requires = ["sg.shared.capability.mail.v1"]
        asset_packs = ["sg.shared.assets.costumes.v1"]
        [[modules]]
        id = "sg.server.script.unused.v1"
        requires = ["sg.shared.capability.unused.v1"]
    "#;
    let space = r#"
        scene = { asset_packs = ["sg.shared.assets.stage.v1"] }
        [[spaces.scripts]]
        name = "opening_night"
        requires = ["sg.server.script.revue.v1"]
    "#;
    let server = config(modules, space).unwrap().start_server(None).await;
    let server = server.unwrap();
    let auth = cli_mint_adapter_token(&pair.private_key, "restoration");
    let mut adapter = WsAdapter::connect(
        server.local_addr(),
        WireFormat::Json,
        "restoration",
        &[],
        auth,
    )
    .await;
    let request = EnterSpaceRequest {
        space_id: "cantina".into(),
        visit_token: cli_mint_token(&pair.private_key, "restoration", "resto:han", "cantina"),
        character_shell: Some(shell("restoration", "resto:han")),
        ..Default::default()
    };
    adapter.send(0, request).await;
    let Some(Payload::EnterSpaceResp(answer)) = adapter.recv().await.payload else {
        panic!("expected EnterSpaceResp");
    };
    let missing = answer.rejection.unwrap().missing_from_galaxy.unwrap();
    assert_eq!(
        missing.requirements,
        [
            SYS_SPATIAL_V1,
            "sg.server.script.dance.v2",
            "sg.server.script.revue.v1",
            "sg.shared.capability.mail.v1"
        ]
    );
    // The classic files come with the fixture, and the test's galaxy has those.
    assert_eq!(
        missing.asset_packs,
        ["sg.shared.assets.costumes.v1", "sg.shared.assets.stage.v1"]
    );
    server.shutdown().await;

    for (modules, space, expected) in [
        (
            "",
            r#"uses = ["sg.server.script.dance.v2"]"#,
            "the space needs the Script Module `sg.server.script.dance.v2`, which is not defined",
        ),
        (
            "",
            r#"scene = { asset_packs = ["sg.shared.assets.lights.v1"] }"#,
            "its scene uses the asset pack `sg.shared.assets.lights.v1`, which is not defined",
        ),
        (
            "[[modules]]\nid = \"sg.shared.capability.dance.v1\"",
            "",
            "`sg.shared.capability.dance.v1` is a capability of the platform",
        ),
        (
            "[[asset_packs]]\nid = \"sg.shared.assets.stage.v1\"",
            "",
            "`sg.shared.assets.stage.v1` is defined twice",
        ),
    ] {
        let config = config(modules, space).unwrap();
        let refused = config.build_gateway_config(None).err().expect(expected);
        let refused = format!("{refused:#}");
        assert!(refused.contains(expected), "{expected:?} not in {refused}");
    }
    // A list of requirements that nothing would read must not look as if it worked.
    for space in [
        r#"capability_modules = ["sg.shared.capability.mail.v1"]"#,
        r#"uses = ["dance"]"#,
    ] {
        assert!(config("", space).is_err(), "{space}");
    }
}

/// Writes the files of a package into a directory of its own.
fn write_package(root: &Path, name: &str, files: &[(&str, &str)]) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        fs::write(dir.join(path), text).unwrap();
    }
}

#[tokio::test]
async fn a_node_runs_the_modules_and_scripts_in_its_configuration() {
    let pair = generate_keypair();
    let dir = TempDir::new("scripts");
    let decides = |id: &str| format!("id = \"{id}\"\ndecides = [\"visitor.say\"]");
    let attached = "attach = [{ script = \"main.luau\", to = \"space\" }]";
    write_package(
        dir.path(),
        "polite",
        &[
            (
                "module.toml",
                &format!("{}\n{attached}", decides("sg.server.script.polite.v1")),
            ),
            (
                "main.luau",
                "space.decide('visitor.say', function(input)
                     return { text = input.data.text .. ', please' }
                 end)",
            ),
        ],
    );
    write_package(
        dir.path(),
        "opening",
        &[
            (
                "module.toml",
                &format!("{}\n{attached}", decides("opening")),
            ),
            (
                "main.luau",
                "local scene = require('sg.shared.capability.scene.v1')
                 space.decide('visitor.say', function() return false end)
                 space.on('visitor.entered', function(event)
                     event.visitor:open_window{ title = `Welcome, {event.visitor.name}` }
                 end)",
            ),
        ],
    );
    write_package(
        dir.path(),
        "broken",
        &[
            ("module.toml", &format!("id = \"broken\"\n{attached}")),
            ("main.luau", "error('no luck today')"),
        ],
    );
    let config = |script: &str, decisions: &str| {
        let toml = format!(
            r#"
            bind = "127.0.0.1:0"
            issuer_public_keys = ["{}"]
            [[modules]]
            id = "sg.server.script.polite.v1"
            path = "polite"
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            uses = ["sg.server.script.polite.v1"]
            {decisions}
            [[spaces.scripts]]
            {script}
            "#,
            pair.public_key
        );
        ServerConfig::from_toml_str(&toml).unwrap()
    };

    let opening = "name = \"opening\"\npath = \"opening\"";
    let settled = "decisions = { \"visitor.say\" = [\"sg.server.script.polite.v1\"] }";
    for (script, decisions, expected) in [
        (
            opening,
            "",
            "`opening`, `sg.server.script.polite.v1` all want to decide `visitor.say`",
        ),
        (
            "name = \"closing\"\npath = \"opening\"",
            settled,
            "`closing` is configured with the path",
        ),
        (
            "name = \"missing\"\npath = \"missing\"",
            settled,
            "failed to load `missing`",
        ),
        ("name = \"broken\"\npath = \"broken\"", "", "no luck today"),
    ] {
        let config = config(script, decisions);
        let refused = config.build_gateway_config(Some(dir.path()));
        let refused = format!("{:#}", refused.err().expect(expected));
        assert!(refused.contains(expected), "{expected:?} not in {refused}");
    }

    let config = config(opening, settled);
    let server = config.start_server(Some(dir.path())).await.unwrap();
    let mut adapters = Vec::new();
    for galaxy in ["restoration", "lowlight"] {
        let auth = cli_mint_adapter_token(&pair.private_key, galaxy);
        let supports = [
            SYS_SPATIAL_V1,
            "sg.server.script.polite.v1",
            "sg.shared.capability.scene.v1",
        ];
        let mut adapter = WsAdapter::connect(
            server.local_addr(),
            WireFormat::Protobuf,
            galaxy,
            &supports,
            auth,
        )
        .await;
        let request = EnterSpaceRequest {
            space_id: "cantina".into(),
            visit_token: cli_mint_token(&pair.private_key, galaxy, "han", "cantina"),
            character_shell: Some(shell(galaxy, "han")),
            client_support: Some(ClientSupport {
                capabilities: vec![
                    SYS_SPATIAL_V1.into(),
                    "sg.shared.capability.scene.v1".into(),
                ],
                ..entertaining_client()
            }),
            ..Default::default()
        };
        adapter.send(0, request).await;
        let entered = adapter
            .recv_until(|payload| matches!(payload, Payload::EnterSpaceResp(_)))
            .await;
        let visit_id = entered.visit_id;
        let window = adapter
            .recv_until(|payload| matches!(payload, Payload::SuiOpen(_)))
            .await;
        let Some(Payload::SuiOpen(window)) = window.payload else {
            unreachable!()
        };
        assert!(window.title.starts_with("Welcome, "));
        adapters.push((adapter, visit_id));
    }
    let [(speaker, visit_id), (listener, _)] = &mut adapters[..] else {
        unreachable!()
    };
    let said = SpatialChat {
        text: "a drink".into(),
        ..Default::default()
    };
    speaker.send(*visit_id, said).await;
    let heard = listener
        .recv_until(|payload| matches!(payload, Payload::SpatialChat(_)))
        .await;
    assert!(matches!(
        heard.payload,
        Some(Payload::SpatialChat(chat)) if chat.text == "a drink, please"
    ));
    server.shutdown().await;
}

/// A module that is bound to a galaxy, one that runs on the node alone, and visitors with and without
/// what the space asks of them.
#[tokio::test]
async fn a_configured_space_has_optional_modules_and_spectators() {
    const MECHANICS: &str = "restoration.server.script.mechanics.v1";
    const HOOKS: &str = "sg.server.capability.double_hooks.v1";
    let pair = generate_keypair();
    let dir = TempDir::new("roles");
    let attached = "attach = [{ script = \"main.luau\", to = \"space\" }]";
    let hooks = "local hooks = require('sg.server.capability.double_hooks.v1')";
    let write = |name: &str, manifest: &str| {
        let files = [("module.toml", manifest), ("main.luau", hooks)];
        write_package(dir.path(), name, &files);
    };
    let bound = format!("id = \"{MECHANICS}\"\norigin_bound = true\n{attached}");
    write("mechanics", &bound);
    write(
        "dice",
        &format!("id = \"sg.server.script.dice.v1\"\n{attached}"),
    );
    let config = |space: &str| {
        let toml = format!(
            r#"
            bind = "127.0.0.1:0"
            issuer_public_keys = ["{}"]
            [[modules]]
            id = "{MECHANICS}"
            path = "mechanics"
            [[modules]]
            id = "sg.server.script.dice.v1"
            path = "dice"
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            {space}
            "#,
            pair.public_key
        );
        ServerConfig::from_toml_str(&toml).unwrap()
    };
    let enter = |addr, galaxy: &'static str, supports: &'static [&'static str]| {
        let auth = cli_mint_adapter_token(&pair.private_key, galaxy);
        let capabilities = supports.iter().filter(|id| id.contains(".capability."));
        let request = EnterSpaceRequest {
            space_id: "cantina".into(),
            visit_token: cli_mint_token(&pair.private_key, galaxy, "han", "cantina"),
            character_shell: Some(shell(galaxy, "han")),
            client_support: Some(ClientSupport {
                capabilities: capabilities.map(|id| (*id).into()).collect(),
                ..entertaining_client()
            }),
            ..Default::default()
        };
        async move {
            let format = WireFormat::Json;
            let mut adapter = WsAdapter::connect(addr, format, galaxy, supports, auth).await;
            adapter.send(0, request).await;
            let entered = |payload: &Payload| matches!(payload, Payload::EnterSpaceResp(_));
            match adapter.recv_until(entered).await.payload {
                Some(Payload::EnterSpaceResp(answer)) => answer,
                _ => unreachable!(),
            }
        }
    };

    // The dice take no galaxy's support, and the mechanics are for those who have them.
    let space = format!("uses = [\"sg.server.script.dice.v1\"]\nuses_optional = [\"{MECHANICS}\"]");
    let server = config(&space).start_server(Some(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let ours = enter(addr, "restoration", &[SYS_SPATIAL_V1, HOOKS, MECHANICS]).await;
    assert_eq!(
        (ours.role(), ours.rejection),
        (VisitRole::Participant, None)
    );
    assert_eq!(ours.active_modules, [MECHANICS]);
    let theirs = enter(addr, "lowlight", &[SYS_SPATIAL_V1, HOOKS]).await;
    assert_eq!(
        (theirs.role(), theirs.rejection),
        (VisitRole::Participant, None)
    );
    assert_eq!(theirs.active_modules, [""; 0]);
    server.shutdown().await;

    // Here nobody fights without them, and whoever has none of it may watch.
    let space = format!("uses = [\"{MECHANICS}\"]\nspectators = []");
    let server = config(&space).start_server(Some(dir.path())).await.unwrap();
    let theirs = enter(server.local_addr(), "lowlight", &[SYS_SPATIAL_V1, HOOKS]).await;
    assert_eq!(
        (theirs.role(), theirs.rejection),
        (VisitRole::Spectator, None)
    );
    let missing = theirs.missing_from_galaxy.unwrap();
    assert_eq!(missing.requirements, [MECHANICS]);
    assert_eq!(theirs.missing_from_client, None);
    server.shutdown().await;
}

#[test]
fn a_streamable_asset_pack_needs_a_signed_https_manifest() {
    let public_key = generate_keypair().public_key;
    let build = |manifest: &str| {
        ServerConfig::from_toml_str(&format!(
            r#"
            issuer_public_keys = ["{public_key}"]
            manifest_signing_keys = {{ armory = ["{public_key}"] }}
            asset_packs = [{{ id = "sg.shared.assets.armor.v1"{manifest} }}]
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            scene = {{ asset_packs = ["sg.shared.assets.armor.v1"] }}
            "#
        ))
        .unwrap()
        .build_gateway_config(None)
    };
    let url = r#", stream_manifest_origin = "armory", stream_manifest_url = "https://assets.example/armor.json""#;
    let signature = r#", stream_manifest_signature = "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA""#;

    assert!(build("").is_ok());
    assert!(build(&format!("{url}{signature}")).is_ok());
    for manifest in [
        url.to_owned(),
        signature.to_owned(),
        format!("{url}, stream_manifest_signature = ''"),
        format!(", stream_manifest_url = ''{signature}"),
        r#", stream_manifest_origin = "armory""#.to_owned(),
        r#", stream_manifest_path = "armor.json""#.to_owned(),
        format!(
            r#", stream_manifest_origin = "armory", stream_manifest_url = "http://assets.example/armor.json"{signature}"#
        ),
    ] {
        assert!(build(&manifest).is_err(), "accepted {manifest}");
    }

    // Requirements read directly are held to the same rule.
    let read = |manifest: &str| toml::from_str::<AssetPackRequirement>(manifest);
    let manifest = |url: &str| {
        format!("id = \"sg.shared.assets.armor.v1\"\nstream_manifest = {{ url = \"{url}\", signature = \"c2ln\" }}")
    };
    assert!(read(&manifest("https://assets.example/armor.json")).is_ok());
    assert!(read(&manifest("")).is_err());
}

#[tokio::test]
async fn stream_manifests_must_be_from_a_pinned_origin_and_verify_on_startup() {
    const PACK: &str = "lowlight.shared.assets.festival_wear.v1";
    let dir = TempDir::new("stream-manifest");
    let signer = ManifestSigner::from_seed([9; 32]);
    let build = |issued_at: u64, ttl: u64| -> SignedAssetManifest {
        let blobs = "https://cdn.lowlight.example/blobs";
        let mut config = BundleBuildConfig::new(PACK, "lowlight", blobs, issued_at);
        config.expires_at_unix = Some(issued_at + ttl);
        let mut builder = BundleBuilder::new(config).unwrap();
        let robe = "object/tangible/wearables/robe/shared_festival.iff";
        let iff = b"FORM\0\0\0\x04SHOT".to_vec();
        builder
            .add_template(robe, ManifestTemplateKind::Wearable, iff)
            .unwrap();
        builder.build(&signer).unwrap().signed_manifest
    };
    let good = build(unix_now() - 10, 3_600);
    let save = |name: &str, bytes: Vec<u8>| fs::write(dir.path().join(name), bytes).unwrap();
    save("good.json", good.to_json_bytes().unwrap());
    let expired = build(unix_now() - 100, 10);
    save("expired.json", expired.to_json_bytes().unwrap());
    let mut tampered = good.clone();
    tampered.manifest.bundles[0].url = "https://elsewhere.example/blob.tre".into();
    save("tampered.json", tampered.to_json_bytes().unwrap());
    save("garbage.json", b"{}".to_vec());

    let issuer = generate_keypair().public_key;
    let start = |keys: String, id: &str, signature: &str, more: &str| {
        let toml = format!(
            r#"
            bind = "127.0.0.1:0"
            issuer_public_keys = ["{issuer}"]
            manifest_signing_keys = {{ {keys} }}
            asset_packs = [{{ id = "{id}", stream_manifest_url = "https://cdn.lowlight.example/festival.json", stream_manifest_signature = "{signature}"{more} }}]
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            scene = {{ asset_packs = ["{id}"] }}
            "#
        );
        let path = dir.path().join("server.toml");
        fs::write(&path, toml).unwrap();
        async move {
            let started = start_from_file(&path, None).await;
            match started {
                Ok(server) => {
                    server.shutdown().await;
                    Ok(())
                }
                Err(error) => Err(format!("{error:#}")),
            }
        }
    };
    let pin = |galaxy: &str, key: &ManifestSigner| {
        let key = sg_assets::encode_verifying_key(&key.verifying_key());
        format!("{galaxy} = [\"{key}\"]")
    };
    let lowlight = pin("lowlight", &signer);
    let copy = |name: &str| format!(", stream_manifest_path = \"{name}\"");
    let hash = good.manifest.catalog_hash().unwrap();
    let files_hash = good.manifest.files_hash();

    for more in [
        String::new(),
        copy("good.json"),
        format!(
            "{}, stream_manifest_origin = \"lowlight\", catalog_hash = \"{hash}\"",
            copy("good.json")
        ),
        format!(
            "{}, stream_manifest_publisher = \"lowlight\", catalog_hash = \"{files_hash}\"",
            copy("good.json")
        ),
        format!(
            ", files_hash = \"{files_hash}\", files = [\"clienteffect/lantern.cef\"], \
             buffs = [{{ name = \"glow\", crc = 5 }}]"
        ),
    ] {
        let started = start(lowlight.clone(), PACK, &good.signature, &more).await;
        assert_eq!(started, Ok(()), "{more}");
    }

    let other_signer = ManifestSigner::from_seed([10; 32]);
    let tarkin_signed = {
        let issued_at = unix_now() - 10;
        let mut config = BundleBuildConfig::new(
            PACK,
            "tarkin",
            "https://cdn.tarkin.example/blobs",
            issued_at,
        );
        config.expires_at_unix = Some(issued_at + 3_600);
        let mut builder = BundleBuilder::new(config).unwrap();
        let robe = "object/tangible/wearables/robe/shared_festival.iff";
        let iff = b"FORM\0\0\0\x04SHOT".to_vec();
        builder
            .add_template(robe, ManifestTemplateKind::Wearable, iff)
            .unwrap();
        builder.build(&other_signer).unwrap().signed_manifest
    };
    save("tarkin_signed.json", tarkin_signed.to_json_bytes().unwrap());
    let elsewhere = ", stream_manifest_origin = \"tarkin\"";
    for (keys, id, signature, more, expected) in [
        // Clients look buffs up by their CRC.
        (
            lowlight.clone(),
            PACK,
            &good,
            format!(", files_hash = \"{files_hash}\", buffs = [{{ name = \"glow\", crc = 0 }}]"),
            "needs a `crc` of its own",
        ),
        // Clients may have another version of the pack.
        (
            lowlight.clone(),
            PACK,
            &good,
            ", files = [\"clienteffect/lantern.cef\"]".into(),
            "without saying which version has them",
        ),
        // Nobody could verify what these announce.
        (String::new(), PACK, &good, String::new(), "has no key"),
        (
            pin("tarkin", &signer),
            PACK,
            &good,
            String::new(),
            "has no key",
        ),
        (
            lowlight.clone(),
            PACK,
            &good,
            elsewhere.into(),
            "has no key",
        ),
        (
            lowlight.clone(),
            "sg.shared.assets.festival.v1",
            &good,
            String::new(),
            "stream_manifest_origin",
        ),
        // The copy shows that the announcement is wrong.
        (
            pin("lowlight", &other_signer),
            PACK,
            &good,
            copy("good.json"),
            "did not verify",
        ),
        (
            pin("tarkin", &signer),
            PACK,
            &good,
            copy("good.json"),
            "not authorized",
        ),
        (
            lowlight.clone(),
            PACK,
            &tampered,
            copy("tampered.json"),
            "did not verify",
        ),
        (
            lowlight.clone(),
            PACK,
            &expired,
            copy("good.json"),
            "does not match",
        ),
        (
            lowlight.clone(),
            PACK,
            &expired,
            copy("expired.json"),
            "expired",
        ),
        (
            lowlight.clone(),
            "lowlight.shared.assets.other.v1",
            &good,
            copy("good.json"),
            "does not match",
        ),
        (
            lowlight.clone(),
            PACK,
            &good,
            copy("garbage.json"),
            "failed to parse",
        ),
        (
            lowlight.clone(),
            PACK,
            &good,
            copy("missing.json"),
            "failed to read",
        ),
        (
            lowlight.clone(),
            PACK,
            &good,
            format!("{}{elsewhere}", copy("good.json")),
            "does not match expected `tarkin`",
        ),
        (
            format!("{lowlight}, {}", pin("tarkin", &other_signer)),
            PACK,
            &tarkin_signed,
            copy("tarkin_signed.json"),
            "does not match expected `lowlight`",
        ),
        (
            lowlight.clone(),
            PACK,
            &good,
            format!("{}, catalog_hash = \"sha256:0123\"", copy("good.json")),
            "catalog_hash",
        ),
        (
            "lowlight = [\"bm90IGEga2V5\"]".into(),
            PACK,
            &good,
            String::new(),
            "manifest_signing_keys.lowlight[0]",
        ),
    ] {
        let refused = start(keys, id, &signature.signature, &more).await;
        let refused = refused.expect_err(expected);
        assert!(refused.contains(expected), "{expected:?} not in {refused}");
    }
}

#[test]
fn invalid_toml_configs_are_rejected_with_clear_errors() {
    let pair = generate_keypair();
    let pub_key = pair.public_key;

    let cases = [
        (
            "no issuer keys",
            r#"
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            "#,
        ),
        (
            "no spaces",
            &format!(r#"issuer_public_keys = ["{pub_key}"]"#),
        ),
        (
            "invalid base64 key",
            r#"
            issuer_public_keys = ["not-valid-base64!!!"]
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            "#,
        ),
        (
            "both collision_path and builtin_fixture",
            &format!(
                r#"
                issuer_public_keys = ["{pub_key}"]
                [[spaces]]
                space_id = "cantina"
                collision_path = "a.sgcol"
                builtin_fixture = "classic-cantina"
                "#
            ),
        ),
        (
            "neither collision_path nor builtin_fixture",
            &format!(
                r#"
                issuer_public_keys = ["{pub_key}"]
                [[spaces]]
                space_id = "cantina"
                "#
            ),
        ),
        (
            "unknown builtin_fixture",
            &format!(
                r#"
                issuer_public_keys = ["{pub_key}"]
                [[spaces]]
                space_id = "cantina"
                builtin_fixture = "unknown-scene"
                "#
            ),
        ),
    ];

    for (label, raw) in cases {
        let cfg = ServerConfig::from_toml_str(raw).unwrap();
        assert!(
            cfg.build_gateway_config(None).is_err(),
            "case `{label}` should have failed"
        );
    }
}

#[tokio::test]
async fn cli_audience_bound_and_single_use_tokens_work_against_serve_and_reject_replay() {
    let dir = TempDir::new("audience-replay");
    let pair = cli_keygen_json();
    let audience = "core-us-west-1";

    let config_path = dir.path().join("shared-core.toml");
    fs::write(
        &config_path,
        format!(
            r#"
bind = "127.0.0.1:0"
issuer_public_keys = ["{}"]
node_audience = "{audience}"

[[spaces]]
space_id = "cantina"
builtin_fixture = "classic-cantina"
"#,
            pair.public_key
        ),
    )
    .unwrap();

    let mut child = Command::new(BIN)
        .args([
            "serve",
            "--config",
            config_path.to_str().unwrap(),
            "--bind",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shared-core serve --config");

    let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut listening: Option<SocketAddr> = None;
    for _ in 0..8 {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
        if let Some(val) = line.trim().strip_prefix("listening=") {
            listening = Some(val.parse().unwrap());
            break;
        }
    }
    let addr = listening.expect("serve printed listening=<addr>");

    // Adapter token WITHOUT --audience is rejected by the audience-configured server.
    let no_aud_adapter = cli_mint_adapter_token(&pair.private_key, "restoration");
    assert!(no_aud_adapter.starts_with("sg-adapter-v1:"));
    let (_, reply) = WsAdapter::say_hello(
        addr,
        WireFormat::Json,
        "restoration",
        &[SYS_SPATIAL_V1],
        no_aud_adapter,
    )
    .await;
    let Some(Payload::ErrorResponse(err)) = reply else {
        panic!("expected ErrorResponse for missing audience, got {reply:?}");
    };
    assert_eq!(err.code(), ErrorCode::InvalidAdapterToken);

    // Adapter token WITH matching --audience connects cleanly.
    let aud_adapter_out = Command::new(BIN)
        .args([
            "mint-adapter-token",
            "--private-key",
            &pair.private_key,
            "--origin",
            "restoration",
            "--audience",
            audience,
        ])
        .output()
        .unwrap();
    assert!(aud_adapter_out.status.success());
    let aud_adapter = String::from_utf8(aud_adapter_out.stdout)
        .unwrap()
        .trim()
        .to_owned();
    assert!(aud_adapter.starts_with("sg-adapter-v2:"), "{aud_adapter}");
    let mut adapter = WsAdapter::connect(
        addr,
        WireFormat::Protobuf,
        "restoration",
        &[SYS_SPATIAL_V1],
        aud_adapter,
    )
    .await;

    // Visit token minted via CLI with --audience (auto-generated random admission_id by default).
    let visit_out = Command::new(BIN)
        .args([
            "mint-visit-token",
            "--private-key",
            &pair.private_key,
            "--origin",
            "restoration",
            "--character",
            "resto:han",
            "--space",
            "cantina",
            "--audience",
            audience,
        ])
        .output()
        .unwrap();
    assert!(visit_out.status.success());
    let visit_token = String::from_utf8(visit_out.stdout)
        .unwrap()
        .trim()
        .to_owned();
    assert!(visit_token.starts_with("sgvt2."), "{visit_token}");

    // First redemption succeeds.
    adapter
        .send(
            0,
            EnterSpaceRequest {
                space_id: "cantina".into(),
                visit_token: visit_token.clone(),
                character_shell: Some(shell("restoration", "resto:han")),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(first)) = adapter.recv().await.payload else {
        panic!("expected EnterSpaceResp");
    };
    assert_eq!(first.rejection, None);

    // Replaying the exact same CLI-minted visit token is rejected.
    adapter
        .send(
            0,
            EnterSpaceRequest {
                space_id: "cantina".into(),
                visit_token,
                character_shell: Some(shell("restoration", "resto:han")),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(replay)) = adapter.recv().await.payload else {
        panic!("expected replay EnterSpaceResp");
    };
    let rejection = replay.rejection.expect("replay must be rejected");
    assert_eq!(rejection.code(), ErrorCode::InvalidVisitToken);

    // Explicit --admission-id also works once and rejects replay.
    let explicit_out = Command::new(BIN)
        .args([
            "mint-visit-token",
            "--private-key",
            &pair.private_key,
            "--origin",
            "restoration",
            "--character",
            "resto:chewie",
            "--space",
            "cantina",
            "--audience",
            audience,
            "--admission-id",
            "adm-explicit-42",
        ])
        .output()
        .unwrap();
    assert!(explicit_out.status.success());
    let explicit_token = String::from_utf8(explicit_out.stdout)
        .unwrap()
        .trim()
        .to_owned();
    adapter
        .send(
            0,
            EnterSpaceRequest {
                space_id: "cantina".into(),
                visit_token: explicit_token.clone(),
                character_shell: Some(shell("restoration", "resto:chewie")),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(ok_explicit)) = adapter.recv().await.payload else {
        panic!("expected EnterSpaceResp");
    };
    assert_eq!(ok_explicit.rejection, None);
    // Because Han is already in `cantina` on this same adapter, Chewie's arrival also emits
    // VisitorJoined to this adapter.
    let joined = adapter.recv().await;
    assert!(matches!(joined.payload, Some(Payload::VisitorJoined(_))));

    adapter
        .send(
            0,
            EnterSpaceRequest {
                space_id: "cantina".into(),
                visit_token: explicit_token,
                character_shell: Some(shell("restoration", "resto:chewie")),
                ..Default::default()
            },
        )
        .await;
    let Some(Payload::EnterSpaceResp(replay_explicit)) = adapter.recv().await.payload else {
        panic!("expected replay EnterSpaceResp");
    };
    assert_eq!(
        replay_explicit.rejection.expect("replay rejected").code(),
        ErrorCode::InvalidVisitToken
    );

    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        let status = child.wait().unwrap();
        assert!(
            status.success(),
            "expected clean SIGTERM exit, got {status}"
        );
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn mint_token_rejects_oversized_admission_id_without_panicking() {
    let pair = generate_keypair();
    let oversized = "a".repeat(129);
    let out = Command::new(BIN)
        .args([
            "mint-token",
            "--private-key",
            &pair.private_key,
            "--origin",
            "restoration",
            "--character",
            "resto:han",
            "--space",
            "cantina",
            "--admission-id",
            &oversized,
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "expected oversized admission-id failure"
    );
    assert_ne!(
        out.status.code(),
        Some(101),
        "CLI must not panic on oversized admission-id"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("panicked at"),
        "unexpected panic stderr: {stderr}"
    );
    assert!(
        stderr.contains("invalid visit token claims"),
        "expected clean validation error, got: {stderr}"
    );
}
