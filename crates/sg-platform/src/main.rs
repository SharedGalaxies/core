//! `sg-platform`: the Platform as a service, its keys, and an offline check of exported history.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use sg_platform::app::{serve, App, Clock};
use sg_platform::config::{init, Config, Secrets};
use sg_platform::history::verify_export;
use sg_platform::store::{SpaceStore, SqliteStore};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "sg-platform",
    version,
    about = "Shared Galaxies Platform: Passports, Communities, Holonet and Shared Spaces"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the Platform.
    Serve(ServeArgs),
    /// Create missing keys, and print the `[visit_issuers]` block for each node's
    /// `shared-core.toml`.
    Init(ConfigArgs),
    /// Let the account that has a scheduler's handle now add dates. Needed once for each scheduler
    /// after an upgrade from before database version 5, since the handle may have changed hands.
    /// Make sure first that the account belongs to the person you mean.
    BindScheduler(BindSchedulerArgs),
    /// Check the signed history in an export without asking anyone.
    Verify(VerifyArgs),
}

#[derive(Args, Debug)]
struct ConfigArgs {
    /// Path to `platform.toml`.
    #[arg(long, short = 'c')]
    config: PathBuf,
}

#[derive(Args, Debug)]
struct ServeArgs {
    #[command(flatten)]
    config: ConfigArgs,
    /// Allow `http://127.0.0.1`, `http://[::1]`, and `http://localhost` stream manifest URLs in
    /// node heartbeats for local development and CI tests. Remote URLs remain strictly `https://`.
    #[arg(long)]
    allow_loopback_http_manifests: bool,
}

#[derive(Args, Debug)]
struct BindSchedulerArgs {
    #[command(flatten)]
    config: ConfigArgs,
    /// The handle, as in `schedulers` of `platform.toml`.
    handle: String,
}

#[derive(Args, Debug)]
struct VerifyArgs {
    /// The galaxies' keys, as saved from `/api/v1/galaxies/keys` or put together by hand. Keys in
    /// the export itself are never trusted.
    #[arg(long)]
    trust: PathBuf,
    /// The export, as saved from `/api/v1/me/export`.
    export: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Serve(args) => run_serve(&args).await,
        Command::Init(args) => {
            print!("{}", init(&Config::from_file(&args.config)?)?);
            Ok(())
        }
        Command::BindScheduler(args) => run_bind_scheduler(&args),
        Command::Verify(args) => run_verify(&args),
    }
}

async fn run_serve(args: &ServeArgs) -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
    let mut config = Config::from_file(&args.config.config)?;
    config.allow_loopback_http_manifests |= args.allow_loopback_http_manifests;
    if let Some(email) = &config.email {
        email.check_program()?;
    }
    let secrets = Secrets::load(&config)?;
    let store = SqliteStore::open(&config.database)?;
    let listener = TcpListener::bind(&config.bind)
        .await
        .with_context(|| format!("cannot listen on {}", config.bind))?;
    println!("listening={}", listener.local_addr()?);
    let _ = std::io::stdout().flush();
    let app = App::new(config, secrets, store, Clock::system());
    serve(listener, Arc::new(app), wait_for_shutdown()).await?;
    tracing::info!("stopped");
    Ok(())
}

fn run_bind_scheduler(args: &BindSchedulerArgs) -> Result<()> {
    let config = Config::from_file(&args.config.config)?;
    let handle = &args.handle;
    ensure!(
        config.schedulers().contains(&**handle),
        "no Shared Space in the configuration has `{handle}` as a scheduler"
    );
    let store = SqliteStore::open(&config.database)?;
    store.reconcile_schedulers(&config.schedulers())?;
    ensure!(
        store.bind_scheduler(handle)?,
        "`{handle}` has no account, or belonged to one that is deleted and cannot be replaced"
    );
    println!("`{handle}` can add dates.");
    Ok(())
}

async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn run_verify(args: &VerifyArgs) -> Result<()> {
    let read = |path: &Path| {
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
    };
    let verified = verify_export(&read(&args.export)?, &read(&args.trust)?)?;
    for entry in &verified {
        let record = &entry.record;
        let when = if record.when.is_empty() {
            "undated"
        } else {
            &record.when
        };
        // `Debug` keeps control characters in signed text away from the terminal.
        println!(
            "signed by {:?}{}: {:?}, {when}, for {:?}",
            record.origin_galaxy_id,
            if entry.key_retired {
                " (retired key)"
            } else {
                ""
            },
            record.title,
            record.character_name,
        );
    }
    println!("{} history entries verified", verified.len());
    println!("Everything else in the export is unsigned.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_cli_parses_loopback_http_manifests_flag() {
        let default = Cli::try_parse_from(["sg-platform", "serve", "-c", "platform.toml"]).unwrap();
        let Command::Serve(args) = default.command else {
            panic!("expected Serve subcommand");
        };
        assert!(!args.allow_loopback_http_manifests);

        let opt_in = Cli::try_parse_from([
            "sg-platform",
            "serve",
            "-c",
            "platform.toml",
            "--allow-loopback-http-manifests",
        ])
        .unwrap();
        let Command::Serve(args) = opt_in.command else {
            panic!("expected Serve subcommand");
        };
        assert!(args.allow_loopback_http_manifests);
    }
}
