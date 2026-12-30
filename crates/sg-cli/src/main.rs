//! `shared-core`: standalone Shared Core server binary and local dev Ed25519 token CLI.

mod mods;

use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use ed25519_dalek::SigningKey;
use sg_assets::{
    terrain_scene_path, verify_tre_v5_against_manifest, AssetManifest, BundleBuildConfig,
    BundleBuilder, DevAssetServer, ManifestSigner, ManifestTrustStore, ManifestVerifier,
    SignedAssetManifest, MAX_BUNDLE_CHUNK_BYTES,
};
use sg_cli::check::{Runnable, Setup};
use sg_cli::config::{ServerConfig, DEFAULT_BIND_ADDR};
use sg_cli::keys::{
    encode_verifying_key, generate_keypair, parse_signing_key, parse_verifying_key,
};
use sg_cli::try_space::{self, Session};
use sg_cli::{generate_admission_id, mint_adapter_token, mint_visit_token, scenes};
use sg_collision::{Area, Ground};
use sg_gateway::trial::Trial;
use sg_space::scene::catalogue;
use tracing_subscriber::EnvFilter;

const DEFAULT_ASSETS_SERVE_BIND: &str = "127.0.0.1:8780";

#[derive(Parser, Debug)]
#[command(
    name = "shared-core",
    version,
    about = "Shared Galaxies standalone Shared Core server and dev token CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the Shared Core WebSocket gateway from a TOML config file or in `--dev-demo` mode.
    Serve(ServeArgs),
    /// Generate a fresh Ed25519 issuer keypair in base64 for config and local token minting.
    Keygen(KeygenArgs),
    /// Mint a signed Ed25519 visit token (single-use `sgvt2.<claims>.<sig>` by default).
    #[command(visible_alias = "mint-visit-token")]
    MintToken(MintTokenArgs),
    /// Mint the signed Ed25519 token an Origin Adapter connects with
    /// (`sg-adapter-v2:<claims>.<sig>` with `--audience`, else `sg-adapter-v1:<claims>.<sig>`).
    MintAdapterToken(MintAdapterTokenArgs),
    /// Build, verify, or serve signed asset pack asset bundles
    /// (`sg.client.capability.assets_stream.v1`).
    Assets(AssetsArgs),
    /// Check scenes, and prepare what they need.
    #[command(subcommand)]
    Scene(SceneCommand),
    /// Check a configuration without starting a node.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Try a Shared Space out with simulated visitors, without a node.
    #[command(subcommand)]
    Space(SpaceCommand),
}

#[derive(Subcommand, Debug)]
enum ConfigCommand {
    /// Check every scene, module, script, asset pack and option, and say what visitors need for each
    /// Shared Space. Nothing is listened on, and nobody is asked.
    Check {
        /// The node's configuration, such as `shared-core.toml`.
        config: PathBuf,
        /// A file with the `[hosting]` table and its `[[modules]]`, if it is not in the configuration.
        #[arg(long)]
        hosting: Option<PathBuf>,
        /// Fail for warnings as well.
        #[arg(long)]
        strict: bool,
    },
}

#[derive(Subcommand, Debug)]
enum SpaceCommand {
    /// Run a Shared Space here and now, and have simulated visitors do what a list of actions says.
    Try {
        /// The node's configuration, such as `shared-core.toml`.
        config: PathBuf,
        /// The `space_id` of the Space, or the `id` of a scene that `[hosting]` offers.
        space_id: String,
        /// The file with the actions, one in each line. Without it, they are read as they are typed.
        #[arg(long)]
        script: Option<PathBuf>,
        /// A file with the `[hosting]` table and its `[[modules]]`, if it is not in the configuration.
        #[arg(long)]
        hosting: Option<PathBuf>,
        /// Makes scripts draw other random numbers, which are the same each time for the same seed.
        #[arg(long, default_value_t = 1)]
        seed: i32,
    },
    /// List the actions that visitors can be made to do.
    Actions,
}

#[derive(Subcommand, Debug)]
enum SceneCommand {
    /// Check a scene against the client files it uses, and say what visitors need for it.
    Check {
        /// The `scene.toml`.
        scene: PathBuf,
        /// Fail for warnings as well.
        #[arg(long)]
        strict: bool,
    },
    /// List some of the object templates, sounds, effects and animations that clients of the classic
    /// game have (`sg.shared.assets.classic_base.v1`).
    Catalogue {
        /// Only those with this in their name.
        filter: Option<String>,
    },
    /// Make a small field with a hut to try a scene outdoors on. Only simulated visitors can enter it.
    TestField {
        /// The folder to make, with a `scene.toml` and the made-up client files.
        folder: PathBuf,
        /// What the made-up world is called.
        #[arg(long, default_value = "test_field")]
        world: String,
    },
    /// Make the heights of the ground for a scene out of samples of a terrain.
    Ground {
        /// A text file with a line `x z height` for each point of a square grid, and a 1 at the end
        /// of a line where nobody can walk.
        samples: PathBuf,
        /// The `.sgground` file to write.
        out: PathBuf,
    },
    /// List the worlds and object templates in the game client of a galaxy, for its adapter. Once is
    /// enough for each version of the client, whatever scenes come after.
    ClientFiles {
        /// Folders with the files of the galaxy's game client. The first one that has a file wins.
        #[arg(required = true)]
        folders: Vec<PathBuf>,
        /// The JSON file to write.
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Args, Debug)]
struct ServeArgs {
    /// Path to a TOML configuration file.
    #[arg(long, short = 'c', conflicts_with = "dev_demo")]
    config: Option<PathBuf>,
    /// Override the listen address (e.g. `127.0.0.1:7700` or `127.0.0.1:0`).
    #[arg(long, short = 'b')]
    bind: Option<String>,
    /// Boot a ready-to-use `classic-cantina` Shared Space with a local dev Ed25519 key.
    #[arg(long)]
    dev_demo: bool,
    /// Optional base64 Ed25519 public key to trust in `--dev-demo` mode.
    #[arg(long, requires = "dev_demo", conflicts_with = "dev_private_key")]
    dev_public_key: Option<String>,
    /// Optional base64 Ed25519 private key whose public key is trusted in `--dev-demo` mode.
    #[arg(long, requires = "dev_demo", conflicts_with = "dev_public_key")]
    dev_private_key: Option<String>,
}

#[derive(Args, Debug)]
struct KeygenArgs {
    /// Emit the generated keypair as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct SigningKeyArgs {
    /// Base64-encoded 32-byte Ed25519 private signing key (also reads `SG_PRIVATE_KEY` env var).
    #[arg(long, conflicts_with = "private_key_file")]
    private_key: Option<String>,
    /// File containing the base64-encoded 32-byte Ed25519 private signing key.
    #[arg(long, conflicts_with = "private_key")]
    private_key_file: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct MintTokenArgs {
    #[command(flatten)]
    key: SigningKeyArgs,
    /// Origin Galaxy ID the token is bound to.
    #[arg(long)]
    origin: String,
    /// Canonical character ID within the Origin Galaxy.
    #[arg(long)]
    character: String,
    /// Shared Space ID the token grants entry to.
    #[arg(long)]
    space: String,
    /// Token lifetime in seconds.
    #[arg(long, default_value_t = 300)]
    ttl_secs: u64,
    /// Optional Unix timestamp (seconds) for `issued_at_unix`.
    #[arg(long)]
    issued_at: Option<u64>,
    /// Optional Shared Core node audience binding (`aud`).
    #[arg(long, value_name = "NODE_AUDIENCE")]
    audience: Option<String>,
    /// Explicit single-use admission identifier (`jti`). When omitted (and `--reusable` is not
    /// set), a fresh unpredictable random ID is generated automatically.
    #[arg(long, value_name = "ID", conflicts_with = "reusable")]
    admission_id: Option<String>,
    /// Omit `admission_id` to mint a reusable visit token instead of a single-use token.
    #[arg(long, conflicts_with = "admission_id")]
    reusable: bool,
}

#[derive(Args, Debug)]
struct MintAdapterTokenArgs {
    #[command(flatten)]
    key: SigningKeyArgs,
    /// Origin Galaxy ID the holder may connect as.
    #[arg(long)]
    origin: String,
    /// Token lifetime in seconds. The adapter also needs a valid token whenever it reconnects.
    #[arg(long, default_value_t = 86_400)]
    ttl_secs: u64,
    /// Optional Unix timestamp (seconds) for `issued_at_unix`.
    #[arg(long)]
    issued_at: Option<u64>,
    /// Optional Shared Core node audience binding (`aud`).
    #[arg(long, value_name = "NODE_AUDIENCE")]
    audience: Option<String>,
}

#[derive(Args, Debug)]
struct AssetsArgs {
    #[command(subcommand)]
    command: AssetsCommand,
}

#[derive(Subcommand, Debug)]
enum AssetsCommand {
    /// Pack SWG asset files into namespaced `.tre` v5 chunks and a signed manifest.
    Build(AssetsBuildArgs),
    /// Verify a signed asset pack manifest (and optionally every `.tre` v5 blob on disk).
    Verify(AssetsVerifyArgs),
    /// Turn asset packs into a mod that players install, or check one.
    Mod(mods::ModArgs),
    /// Run a loopback-only HTTP/1.1 dev asset server for local testing and demos.
    Serve(AssetsServeArgs),
}

#[derive(Args, Debug)]
struct AssetsBuildArgs {
    /// Who publishes the pack: an Origin Galaxy by its ID, or the creator of a Shared Space or
    /// module by a name of their own. Owns the virtual namespace `shared/<publisher>/`.
    #[arg(long, visible_alias = "publisher")]
    origin: String,
    /// Versioned asset pack ID (e.g. `lowlight.shared.assets.festival_wear.v1`).
    #[arg(long)]
    pack_id: String,
    /// Directory containing canonical SWG asset files (`object/...`, `appearance/...`, etc.).
    #[arg(long)]
    input_dir: PathBuf,
    /// Base URL where `<sha256>.tre` chunk blobs will be hosted.
    #[arg(long)]
    base_url: String,
    #[command(flatten)]
    key: SigningKeyArgs,
    /// Output directory where `manifest.json` and `blobs/<sha256>.tre` will be written.
    #[arg(long)]
    out_dir: PathBuf,
    /// Permit loopback `http://` (`127.0.0.1`, `[::1]`, `localhost`) base URLs for local dev/CI.
    #[arg(long)]
    allow_loopback_http: bool,
    /// Optional Unix timestamp (seconds) for `issued_at_unix`.
    #[arg(long)]
    issued_at: Option<u64>,
    /// Optional manifest lifetime in seconds (`expires_at_unix = issued_at + ttl_secs`).
    #[arg(long)]
    ttl_secs: Option<u64>,
    /// Maximum byte size per `.tre` v5 chunk.
    #[arg(long, default_value_t = MAX_BUNDLE_CHUNK_BYTES)]
    max_chunk_bytes: u64,
}

#[derive(Args, Debug)]
struct AssetsVerifyArgs {
    /// Path to the signed manifest JSON file.
    #[arg(long)]
    manifest: PathBuf,
    /// Base64 or base64url-encoded 32-byte Ed25519 verifying key.
    #[arg(long)]
    public_key: String,
    /// Optional directory containing `<sha256>.tre` chunk blobs to verify against the manifest.
    #[arg(long)]
    blobs_dir: Option<PathBuf>,
    /// Optional publisher to pin the verifying key to (defaults to the manifest's own).
    #[arg(long, visible_alias = "publisher")]
    origin: Option<String>,
    /// Permit loopback `http://` bundle URLs during verification.
    #[arg(long)]
    allow_loopback_http: bool,
    /// Optional Unix timestamp (seconds) used for expiry verification.
    #[arg(long)]
    now_unix: Option<u64>,
}

#[derive(Args, Debug)]
struct AssetsServeArgs {
    /// Root directory containing `manifests/` (or `manifest.json`) and `blobs/`.
    #[arg(long)]
    dir: PathBuf,
    /// Loopback listen address (`127.0.0.1:<port>` or `[::1]:<port>`).
    #[arg(long, default_value = DEFAULT_ASSETS_SERVE_BIND)]
    bind: SocketAddr,
}

#[tokio::main]
async fn main() -> Result<()> {
    run_cli(Cli::parse()).await
}

async fn run_cli(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Keygen(args) => run_keygen(args),
        Command::MintToken(args) => run_mint_token(args),
        Command::MintAdapterToken(args) => run_mint_adapter_token(args),
        Command::Serve(args) => {
            init_tracing();
            run_serve(args).await
        }
        Command::Assets(args) => run_assets(args).await,
        Command::Scene(command) => run_scene(command),
        Command::Config(ConfigCommand::Check {
            config,
            hosting,
            strict,
        }) => on_script_stack(move || check_config(&config, hosting.as_deref(), strict)),
        Command::Space(SpaceCommand::Try {
            config,
            space_id,
            script,
            hosting,
            seed,
        }) => on_script_stack(move || {
            let run = Setup::open(&config, hosting.as_deref())?.runnable(&space_id)?;
            try_out(run, script.as_deref(), seed)
        }),
        Command::Space(SpaceCommand::Actions) => {
            println!("{}", try_space::ACTIONS);
            Ok(())
        }
    }
}

/// Runs something on a thread with room for scripts that call each other as deeply as they may.
fn on_script_stack(run: impl FnOnce() -> Result<()> + Send + 'static) -> Result<()> {
    let thread = std::thread::Builder::new().stack_size(Trial::STACK_BYTES);
    let ended = thread.spawn(run)?.join();
    ended.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn check_config(config: &Path, hosting: Option<&Path>, strict: bool) -> Result<()> {
    let report = Setup::open(config, hosting)?.check();
    println!("{report}");
    if !report.passes(strict) {
        bail!("`{}` does not pass the check", config.display());
    }
    Ok(())
}

fn try_out(run: Runnable, script: Option<&Path>, seed: i32) -> Result<()> {
    let mut session = Session::begin(run, seed, std::io::stdout())?;
    match script {
        Some(script) => {
            let actions = fs::read_to_string(script)
                .with_context(|| format!("failed to read `{}`", script.display()))?;
            session.run(&actions)?;
        }
        None => {
            eprintln!("One action in each line. `shared-core space actions` lists them.");
            for line in std::io::stdin().lines() {
                // Whoever types can try again.
                if let Err(error) = session.act(&line?) {
                    println!("  {error:#}");
                }
            }
        }
    }
    if !session.end()? {
        bail!("something went wrong in the scripts, see above");
    }
    Ok(())
}

fn run_scene(command: SceneCommand) -> Result<()> {
    match command {
        SceneCommand::Check { scene, strict } => {
            let built = scenes::load(&scene)?;
            for warning in &built.warnings {
                eprintln!("warning: {warning}");
            }
            let list = |ids: Vec<&str>| ids.join(",");
            let requires = built.requires.iter().map(|id| id.as_str());
            println!("scene={}", built.scene_id);
            println!("buildings={}", built.scene.buildings.len());
            println!("objects={}", built.scene.objects.len());
            println!("requires={}", list(requires.collect()));
            for pack in &built.asset_packs {
                let hash = pack.catalog_hash.as_deref();
                let hash = hash.map(|hash| format!(" {hash}")).unwrap_or_default();
                println!("asset_pack={}{hash}", pack.id);
            }
            if strict && !built.warnings.is_empty() {
                bail!("the scene has warnings");
            }
        }
        SceneCommand::Catalogue { filter } => {
            let filter = filter.unwrap_or_default().to_lowercase();
            let files = catalogue::classic_files().iter().copied();
            let entries = files
                .map(str::to_owned)
                .chain(catalogue::classic_animations().map(|name| format!("animation {name}")));
            for entry in entries.filter(|entry| entry.contains(&filter)) {
                println!("{entry}");
            }
        }
        SceneCommand::TestField { folder, world } => {
            scenes::write_test_field(&folder, &world)?;
            println!("scene={}", folder.join("scene.toml").display());
            eprintln!("Only simulated visitors can enter it: no player's client has this world.");
        }
        SceneCommand::Ground { samples, out } => {
            let shown = samples.display();
            let text = fs::read_to_string(&samples)
                .with_context(|| format!("failed to read `{shown}`"))?;
            let ground = Ground::from_samples(&text)
                .with_context(|| format!("`{shown}` does not describe a ground"))?;
            fs::write(&out, ground.to_bytes())
                .with_context(|| format!("failed to write `{}`", out.display()))?;
            let Area { min, max } = ground.area;
            println!("area={},{},{},{}", min[0], min[1], max[0], max[1]);
        }
        SceneCommand::ClientFiles { folders, out } => {
            let found = scenes::client_files(&scenes::ClientFolders::new(folders)?)?;
            for (world, problem) in &found.unusable {
                eprintln!("warning: leaves out `{world}`: {problem}");
            }
            let listed =
                serde_json::json!({ "worlds": found.worlds, "templates": found.templates });
            let json = serde_json::to_string_pretty(&listed)?;
            fs::write(&out, json + "\n")
                .with_context(|| format!("failed to write `{}`", out.display()))?;
            println!("worlds={}", found.worlds.len());
            println!("templates={}", found.templates.len());
        }
    }
    Ok(())
}

async fn run_assets(args: AssetsArgs) -> Result<()> {
    match args.command {
        AssetsCommand::Build(build_args) => run_assets_build(build_args),
        AssetsCommand::Verify(verify_args) => run_assets_verify(verify_args),
        AssetsCommand::Mod(mod_args) => mods::run(mod_args),
        AssetsCommand::Serve(serve_args) => {
            init_tracing();
            run_assets_serve(serve_args).await
        }
    }
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn run_assets_build(args: AssetsBuildArgs) -> Result<()> {
    let signing_key = read_signing_key(args.key)?;
    let issued_at = args.issued_at.unwrap_or_else(current_unix_secs);
    let mut cfg = BundleBuildConfig::new(
        args.pack_id.as_str(),
        args.origin.as_str(),
        args.base_url.as_str(),
        issued_at,
    );
    cfg.expires_at_unix = args.ttl_secs.map(|ttl| issued_at.saturating_add(ttl));
    cfg.max_chunk_bytes = args.max_chunk_bytes;
    cfg.allow_loopback_http = args.allow_loopback_http;

    let mut builder = BundleBuilder::new(cfg).context("invalid bundle build configuration")?;
    builder.add_directory(&args.input_dir).with_context(|| {
        format!(
            "failed to ingest assets from `{}`",
            args.input_dir.display()
        )
    })?;
    let signer = ManifestSigner::new(signing_key);
    let built = builder
        .build(&signer)
        .context("failed to build and sign asset pack bundle")?;
    let written = built
        .write_to_dir(&args.out_dir)
        .with_context(|| format!("failed to write bundle to `{}`", args.out_dir.display()))?;

    println!("manifest={}", written.manifest_path.display());
    println!("signature={}", built.signed_manifest.signature);
    print_hashes(&built.signed_manifest.manifest);
    println!("chunks={}", written.blob_paths.len());
    Ok(())
}

/// What a Space can pin the pack by, and the names under which its scenes are loaded.
fn print_hashes(manifest: &AssetManifest) {
    if let Some(hash) = manifest.catalog_hash() {
        println!("catalog_hash={hash}");
    }
    println!("files_hash={}", manifest.files_hash());
    for file in &manifest.files {
        let canonical = file.path.strip_prefix(&manifest.namespace_prefix);
        let publisher = &manifest.origin_galaxy_id;
        if let Some(scene) = canonical.and_then(|path| terrain_scene_path(publisher, path)) {
            println!("scene={scene}");
        }
    }
}

fn run_assets_verify(args: AssetsVerifyArgs) -> Result<()> {
    let raw = fs::read(&args.manifest)
        .with_context(|| format!("failed to read manifest `{}`", args.manifest.display()))?;
    let signed = SignedAssetManifest::from_json_bytes(&raw)
        .with_context(|| format!("failed to parse manifest `{}`", args.manifest.display()))?;

    let verifying_key = parse_verifying_key(&args.public_key)?;
    let pinned_origin = args
        .origin
        .as_deref()
        .unwrap_or(signed.manifest.origin_galaxy_id.as_str());
    let mut trust = ManifestTrustStore::empty();
    trust
        .pin_origin_key(pinned_origin, verifying_key)
        .with_context(|| format!("invalid origin `{pinned_origin}`"))?;

    let verifier = ManifestVerifier::new(trust).with_allow_loopback_http(args.allow_loopback_http);
    let now_unix = args.now_unix.unwrap_or_else(current_unix_secs);
    verifier
        .verify_standalone(&signed, now_unix)
        .context("manifest signature or schema verification failed")?;

    if let Some(blobs_dir) = &args.blobs_dir {
        for chunk in &signed.manifest.bundles {
            let blob_path = blobs_dir.join(format!("{}.tre", chunk.sha256));
            let bytes = fs::read(&blob_path)
                .with_context(|| format!("failed to read chunk blob `{}`", blob_path.display()))?;
            verify_tre_v5_against_manifest(&bytes, &signed.manifest, &chunk.id)
                .with_context(|| format!("chunk `{}` failed verification", chunk.id))?;
        }
    }

    println!("verified=ok");
    println!("pack_id={}", signed.manifest.asset_pack_id);
    println!("origin_galaxy_id={}", signed.manifest.origin_galaxy_id);
    print_hashes(&signed.manifest);
    println!("chunks={}", signed.manifest.bundles.len());
    println!("templates={}", signed.manifest.templates.len());
    Ok(())
}

async fn run_assets_serve(args: AssetsServeArgs) -> Result<()> {
    let server = DevAssetServer::bind(args.bind, &args.dir)
        .await
        .with_context(|| format!("failed to bind dev asset server on `{}`", args.bind))?;
    let addr = server.local_addr();
    let base_url = server.base_url();
    tracing::info!(%addr, dir = %args.dir.display(), "shared-core assets server ready");
    println!("listening={addr}");
    println!("base_url={base_url}");
    let _ = std::io::stdout().flush();

    wait_for_shutdown().await;
    server.shutdown().await;
    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn run_keygen(args: KeygenArgs) -> Result<()> {
    let pair = generate_keypair();
    if args.json {
        println!("{}", serde_json::to_string(&pair)?);
    } else {
        println!("public_key={}", pair.public_key);
        println!("private_key={}", pair.private_key);
    }
    Ok(())
}

fn read_signing_key(args: SigningKeyArgs) -> Result<SigningKey> {
    let raw_key = match (args.private_key, args.private_key_file) {
        (Some(key), None) => key,
        (None, Some(path)) => fs::read_to_string(&path)
            .with_context(|| format!("failed to read private key file `{}`", path.display()))?,
        (None, None) => std::env::var("SG_PRIVATE_KEY").map_err(|_| {
            anyhow::anyhow!("provide `--private-key` (or `SG_PRIVATE_KEY`) or `--private-key-file`")
        })?,
        (Some(_), Some(_)) => unreachable!("clap conflicts_with prevents both"),
    };
    parse_signing_key(&raw_key)
}

fn run_mint_token(args: MintTokenArgs) -> Result<()> {
    let admission_id = if args.reusable {
        None
    } else {
        Some(args.admission_id.unwrap_or_else(generate_admission_id))
    };
    let token = mint_visit_token(
        read_signing_key(args.key)?,
        args.origin,
        args.character,
        args.space,
        args.ttl_secs,
        args.issued_at,
        args.audience,
        admission_id,
    )?;
    println!("{token}");
    Ok(())
}

fn run_mint_adapter_token(args: MintAdapterTokenArgs) -> Result<()> {
    let token = mint_adapter_token(
        read_signing_key(args.key)?,
        args.origin,
        args.ttl_secs,
        args.issued_at,
        args.audience,
    )?;
    println!("{token}");
    Ok(())
}

async fn run_serve(args: ServeArgs) -> Result<()> {
    let (mut config, base_dir, dev_keys) = if args.dev_demo {
        let bind = args
            .bind
            .clone()
            .unwrap_or_else(|| DEFAULT_BIND_ADDR.to_owned());
        // Only a key generated here is printed: nobody has it yet, and it dies with the process.
        let (verifying_key, generated_private) = if let Some(pub_b64) = args.dev_public_key {
            (parse_verifying_key(&pub_b64)?, None)
        } else if let Some(priv_b64) = args.dev_private_key {
            (parse_signing_key(&priv_b64)?.verifying_key(), None)
        } else {
            let pair = generate_keypair();
            let vk = parse_verifying_key(&pair.public_key)?;
            (vk, Some(pair.private_key))
        };
        let pub_b64 = encode_verifying_key(&verifying_key);
        (
            ServerConfig::dev_demo(bind, &verifying_key),
            None,
            Some((pub_b64, generated_private)),
        )
    } else if let Some(config_path) = args.config {
        let config = ServerConfig::from_file(&config_path)?;
        let base_dir = config_path.parent().map(PathBuf::from);
        (config, base_dir, None)
    } else {
        bail!("provide `--config <PATH>` or pass `--dev-demo`");
    };

    if let Some(bind) = args.bind {
        config.bind = bind;
    }

    let space_ids: Vec<String> = config.spaces.iter().map(|s| s.space_id.clone()).collect();
    let server = config.start_server(base_dir.as_deref()).await?;
    let addr = server.local_addr();

    tracing::info!(%addr, spaces = ?space_ids, "shared-core ready");
    println!("listening={addr}");
    println!("spaces={}", space_ids.join(","));
    if let Some((public_key, generated_private)) = dev_keys {
        tracing::info!(%public_key, "dev-demo issuer public key configured");
        println!("public_key={public_key}");
        if let Some(private_key) = generated_private {
            println!("private_key={private_key}");
        }
    }
    let _ = std::io::stdout().flush();

    wait_for_shutdown().await;
    tracing::info!("shutdown signal received, draining connections");
    server.shutdown().await;
    tracing::info!("shared-core stopped");
    Ok(())
}

async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                match term.as_mut() {
                    Some(sig) => {
                        sig.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sg-cli-assets-test-{prefix}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_iff_chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn make_iff_form(form_type: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
        let body_len: usize = 4 + children.iter().map(Vec::len).sum::<usize>();
        let mut out = Vec::with_capacity(8 + body_len);
        out.extend_from_slice(b"FORM");
        out.extend_from_slice(&(body_len as u32).to_be_bytes());
        out.extend_from_slice(form_type);
        for child in children {
            out.extend_from_slice(child);
        }
        out
    }

    fn write_asset(root: &Path, rel: &str, bytes: &[u8]) {
        let full = root.join(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, bytes).unwrap();
    }

    #[tokio::test]
    async fn cli_assets_build_and_verify_end_to_end() {
        let work = temp_dir("build-verify");
        let input_dir = work.join("input");
        let out_dir = work.join("out");
        let key_file = work.join("signing.key");

        let pair = generate_keypair();
        fs::write(&key_file, &pair.private_key).unwrap();

        let robe_iff = make_iff_form(
            b"SHOT",
            &[
                make_iff_form(
                    b"DERV",
                    &[make_iff_chunk(
                        b"XXXX",
                        b"object/tangible/wearables/robe/shared_robe_base.iff\0",
                    )],
                ),
                make_iff_chunk(
                    b"XXXX",
                    b"appearanceFilename\0\x01appearance/festival_robe.apt\0",
                ),
            ],
        );
        let apt_iff = make_iff_form(
            b"APT ",
            &[make_iff_chunk(
                b"NAME",
                b"appearance/mesh/festival_robe_l0.msh\0",
            )],
        );
        let msh_iff = make_iff_form(
            b"MESH",
            &[make_iff_form(
                b"SPS ",
                &[make_iff_chunk(b"NAME", b"texture/festival_robe.dds\0")],
            )],
        );

        write_asset(
            &input_dir,
            "object/tangible/wearables/robe/shared_festival.iff",
            &robe_iff,
        );
        write_asset(&input_dir, "appearance/festival_robe.apt", &apt_iff);
        write_asset(&input_dir, "appearance/mesh/festival_robe_l0.msh", &msh_iff);
        write_asset(&input_dir, "texture/festival_robe.dds", b"DDS fake-texture");

        let build_cli = Cli::try_parse_from([
            "shared-core",
            "assets",
            "build",
            "--origin",
            "lowlight",
            "--pack-id",
            "lowlight.shared.assets.festival_wear.v1",
            "--input-dir",
            input_dir.to_str().unwrap(),
            "--base-url",
            "https://cdn.lowlight.example/blobs",
            "--private-key-file",
            key_file.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--issued-at",
            "1766500000",
            "--ttl-secs",
            "31536000",
        ])
        .unwrap();
        run_cli(build_cli).await.unwrap();

        let manifest_path = out_dir.join("manifest.json");
        let blobs_dir = out_dir.join("blobs");
        assert!(manifest_path.is_file());

        // End-to-end verify with --blobs-dir succeeds.
        let verify_cli = Cli::try_parse_from([
            "shared-core",
            "assets",
            "verify",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--public-key",
            &pair.public_key,
            "--blobs-dir",
            blobs_dir.to_str().unwrap(),
            "--now-unix",
            "1766500010",
        ])
        .unwrap();
        run_cli(verify_cli).await.unwrap();

        // Wrong public key is rejected.
        let other = generate_keypair();
        let bad_key_cli = Cli::try_parse_from([
            "shared-core",
            "assets",
            "verify",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--public-key",
            &other.public_key,
            "--now-unix",
            "1766500010",
        ])
        .unwrap();
        assert!(run_cli(bad_key_cli).await.is_err());

        // Tampered blob is rejected when --blobs-dir is supplied.
        let mut blob_entries: Vec<PathBuf> = fs::read_dir(&blobs_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert!(!blob_entries.is_empty());
        let first_blob = blob_entries.remove(0);
        let mut blob_bytes = fs::read(&first_blob).unwrap();
        blob_bytes[0] ^= 0xff;
        fs::write(&first_blob, &blob_bytes).unwrap();

        let tampered_cli = Cli::try_parse_from([
            "shared-core",
            "assets",
            "verify",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--public-key",
            &pair.public_key,
            "--blobs-dir",
            blobs_dir.to_str().unwrap(),
            "--now-unix",
            "1766500010",
        ])
        .unwrap();
        let refused = run_cli(tampered_cli).await.unwrap_err();
        assert!(
            matches!(
                refused.downcast_ref::<sg_assets::TreError>(),
                Some(sg_assets::TreError::ChunkDigestMismatch { .. })
            ),
            "{refused:?}"
        );

        let _ = fs::remove_dir_all(&work);
    }

    /// The list of object templates of a client that knows only `known`.
    fn client_table(known: &str) -> Vec<u8> {
        let crc = sg_assets::swg_crc32_normalized(known).to_le_bytes();
        let form = make_iff_form(
            b"0000",
            &[
                make_iff_chunk(b"DATA", &1u32.to_le_bytes()),
                make_iff_chunk(b"CRCT", &crc),
                make_iff_chunk(b"STRT", &0u32.to_le_bytes()),
                make_iff_chunk(b"STNG", format!("{known}\0").as_bytes()),
            ],
        );
        make_iff_form(b"CSTB", &[form])
    }

    async fn cli(args: &[&str]) -> Result<()> {
        let line = ["shared-core", "assets"].iter().chain(args);
        run_cli(Cli::try_parse_from(line).unwrap()).await
    }

    #[tokio::test]
    async fn packs_of_a_galaxy_and_a_creator_become_one_verified_mod() {
        let work = temp_dir("mod");
        let path = |name: &str| work.join(name).to_str().unwrap().to_owned();
        let robe = "object/tangible/wearables/robe/shared_festival.iff";
        let robe_iff = make_iff_form(b"SHOT", &[make_iff_chunk(b"DATA", b"\0")]);
        let mut trust = Vec::new();
        for (publisher, pack_id, name, file, bytes) in [
            (
                "lowlight",
                "lowlight.shared.assets.wear.v1",
                "wear",
                robe,
                robe_iff,
            ),
            // Somebody who has no galaxy, and nothing but a tune.
            (
                "ada",
                "community.ada.shared.assets.tunes.v1",
                "tunes",
                "sound/night_market.wav",
                b"RIFF".to_vec(),
            ),
        ] {
            let pair = generate_keypair();
            let key = path(&format!("{name}.key"));
            fs::write(&key, &pair.private_key).unwrap();
            trust.push(format!("{publisher}={}", pair.public_key));
            let input = work.join(format!("{name}-in"));
            write_asset(&input, file, &bytes);
            cli(&[
                "build",
                "--publisher",
                publisher,
                "--pack-id",
                pack_id,
                "--input-dir",
                input.to_str().unwrap(),
                "--base-url",
                "https://files.example/blobs",
                "--private-key-file",
                &key,
                "--out-dir",
                &path(name),
            ])
            .await
            .unwrap();
        }
        fs::write(path("table.iff"), client_table("object/stock.iff")).unwrap();

        let (wear, tunes, table) = (path("wear"), path("tunes"), path("table.iff"));
        let (one, two) = (path("one.tre"), path("two.tre"));
        let build = |packs: [&str; 2], out: &str| {
            let line = ["mod", "build", "--pack", packs[0], "--pack", packs[1]];
            let rest = ["--trust", &trust[0], "--trust", &trust[1], "--out", out];
            let line = line.into_iter().chain(rest);
            line.map(str::to_owned).collect::<Vec<_>>()
        };
        let with_table = |mut line: Vec<String>| {
            line.extend(["--client-table".to_owned(), table.clone()]);
            line
        };
        async fn run(line: Vec<String>) -> Result<()> {
            let line: Vec<&str> = line.iter().map(String::as_str).collect();
            cli(&line).await
        }
        // New templates have to be added to those the client has.
        assert!(run(build([&wear, &tunes], &one)).await.is_err());
        run(with_table(build([&wear, &tunes], &one))).await.unwrap();
        run(with_table(build([&tunes, &wear], &two))).await.unwrap();
        assert_eq!(fs::read(&one).unwrap(), fs::read(&two).unwrap());

        let receipt = fs::read(path("one.receipt.json")).unwrap();
        let receipt: sg_assets::ModReceipt = serde_json::from_slice(&receipt).unwrap();
        let packs: Vec<&str> = receipt.packs.iter().map(|pack| &*pack.pack_id).collect();
        assert_eq!(
            packs,
            [
                "community.ada.shared.assets.tunes.v1",
                "lowlight.shared.assets.wear.v1"
            ]
        );

        let verify = |archive: &str, trusted: &[String]| {
            let mut line = ["mod", "verify", "--archive", archive]
                .map(str::to_owned)
                .to_vec();
            for pin in trusted {
                line.extend(["--trust".to_owned(), pin.clone()]);
            }
            with_table(line)
        };
        run(verify(&one, &trust)).await.unwrap();
        // One publisher is not known here.
        assert!(run(verify(&one, &trust[..1])).await.is_err());
        let mut bytes = fs::read(&two).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xff;
        fs::write(&two, bytes).unwrap();
        assert!(run(verify(&two, &trust)).await.is_err());

        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn server_config_supports_loopback_http_manifests_and_manifest_signing_keys() {
        let issuer = generate_keypair();
        let manifest_key = generate_keypair();
        let valid_sig = "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

        // Loopback HTTP manifest is rejected by default.
        let default_toml = format!(
            r#"
            issuer_public_keys = ["{issuer_pub}"]
            asset_packs = [
                {{ id = "lowlight.shared.assets.festival_wear.v1", stream_manifest_url = "http://127.0.0.1:8780/manifests/festival.json", stream_manifest_signature = "{valid_sig}" }}
            ]
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            "#,
            issuer_pub = issuer.public_key,
        );
        assert!(ServerConfig::from_toml_str(&default_toml)
            .unwrap()
            .build_gateway_config(None)
            .is_err());

        // Opting in enables loopback HTTP manifests and parses origin-pinned manifest_signing_keys.
        let opt_in_toml = format!(
            r#"
            allow_loopback_http_manifests = true
            issuer_public_keys = ["{issuer_pub}"]
            manifest_signing_keys = {{ lowlight = ["{manifest_pub}"] }}
            asset_packs = [
                {{ id = "lowlight.shared.assets.festival_wear.v1", stream_manifest_url = "http://127.0.0.1:8780/manifests/festival.json", stream_manifest_signature = "{valid_sig}" }}
            ]
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            prepare_timeout_ms = 60000
            "#,
            issuer_pub = issuer.public_key,
            manifest_pub = manifest_key.public_key,
        );
        let cfg = ServerConfig::from_toml_str(&opt_in_toml).unwrap();
        assert!(cfg.allow_loopback_http_manifests);
        let trust = cfg.build_manifest_trust_store().unwrap();
        assert_eq!(trust.keys_for_origin("lowlight").len(), 1);
        assert!(cfg.build_gateway_config(None).is_ok());

        // Remote plaintext HTTP remains rejected even with allow_loopback_http_manifests = true.
        let remote_http_toml = format!(
            r#"
            allow_loopback_http_manifests = true
            issuer_public_keys = ["{issuer_pub}"]
            asset_packs = [
                {{ id = "lowlight.shared.assets.festival_wear.v1", stream_manifest_url = "http://cdn.lowlight.example/festival.json", stream_manifest_signature = "{valid_sig}" }}
            ]
            [[spaces]]
            space_id = "cantina"
            builtin_fixture = "classic-cantina"
            "#,
            issuer_pub = issuer.public_key,
        );
        assert!(ServerConfig::from_toml_str(&remote_http_toml)
            .unwrap()
            .build_gateway_config(None)
            .is_err());
    }
}
