//! `cargo run -p sg-platform-demo`: the whole network on this machine, with the invented content of
//! the mock-ups. It runs until Ctrl-C and leaves nothing behind.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, Result};
use sg_platform_demo::network::{CODE_ONLY, GUEST};
use sg_platform_demo::{content, crowd::Crowd, Network};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: platform-demo [port]

Starts the web app on localhost, on a free port unless one is given.";

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let argument = std::env::args().nth(1);
    if argument
        .as_deref()
        .is_some_and(|word| word.starts_with('-'))
    {
        println!("{USAGE}");
        return Ok(());
    }
    let port = argument.map_or(Ok(0), |port| port.parse()).context(USAGE)?;

    // Listened for from the start, so that stopping it halfway cleans up as well.
    let stop = stopped()?;
    tokio::pin!(stop);
    let network = tokio::select! {
        network = Network::start(SocketAddr::from((Ipv4Addr::LOCALHOST, port))) => network?,
        () = &mut stop => return Ok(()),
    };
    let result = tokio::select! {
        result = show(&network) => result,
        () = &mut stop => Ok(()),
    };
    println!("Stopping.");
    let stopped = network.stop().await;
    result.and(stopped)
}

/// Fills the network, says where it is, and keeps the visitors moving.
async fn show(network: &Network) -> Result<()> {
    content::fill(network).await?;
    let _crowd = Crowd::start(network).await?;
    println!(
        "
Shared Galaxies, with demo data

  Web app       {url}
  Sign in       as Mirren, with Discord
  Or by email   mirren@example.org, or any other address for a new Passport. The mail appears here.
  Terminals     {lowlight} (Lowlight)
                {northstar} (Northstar)

  Try this on the Passport page:
  - Get a code for Northstar, which has no website, and type it at its terminal.
  - Link Emberwake on its website as the player \"{GUEST}\", and show a character.
  - Unlink a character, link them again, and see their history come back.
  - Sign out, and make a new Passport by signing in with Emberwake as \"{GUEST}\".
  Follow a tag on the Holonet, ask to be told about a room, and watch the cantina's visitors.

  Everything here is invented and gone when you stop it with Ctrl-C.
",
        url = network.url,
        lowlight = network.terminal("lowlight"),
        northstar = network.terminal(CODE_ONLY),
    );
    show_mail(network).await
}

/// Prints what the Platform sends from here on.
async fn show_mail(network: &Network) -> Result<()> {
    let mut seen = network.mail.all().len();
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        for mail in network.mail.all().into_iter().skip(seen) {
            seen += 1;
            let text = mail.text.trim_end().replace('\n', "\n  | ");
            println!("  Mail to {}\n  | {text}\n", mail.to.as_str());
        }
    }
}

/// Completes when the terminal or the system asks this to stop.
#[cfg(unix)]
fn stopped() -> Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hang_up = signal(SignalKind::hangup())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hang_up.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn stopped() -> Result<impl std::future::Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}
