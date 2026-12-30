//! An Edge adapter for the clients of an SWG Source galaxy: it speaks the game's own protocol, so
//! players reach a Shared Space without a game server.
//!
//! It is for a lab and for tests. Clients of another version than `20100225-17:43` need a dialect of
//! their own: `sg-profile check-rust` says where the codecs differ from a galaxy.

use std::error::Error;
use std::net::SocketAddr;
use std::path::Path;

use serde_json::Value;
use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::installed::InstalledFiles;
use sg_adapter_restoration::edge::{
    AllowedCommand, EdgeAdapter, EdgeCommand, EdgeConfig, EdgeEvent,
};
use sg_adapter_restoration::hooks::Answer;
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_swg_source::SwgSourceEdgeAdapter;
use sg_modules::SYS_DOUBLE_HOOKS_V1;
use sg_proto::OriginRule;
use tokio::sync::mpsc;

/// What the galaxy does with the double of a visitor, which is never saved.
pub trait Doubles {
    /// Rules that the galaxy applies by itself. They replace all earlier ones of this visit.
    fn follow(&mut self, character: &str, rules: Vec<OriginRule>);
    /// Runs a command that no script or rule kept back.
    fn run(&mut self, command: AllowedCommand);
    /// Carries out an operation of the galaxy's own list, or says why not.
    fn call(&mut self, character: &str, operation: &str, args: &Value) -> Answer;
    /// Reads a row of a table that the server runs with at this moment.
    fn row(&mut self, table: &str, row: &str) -> Answer;
    /// The visit is over.
    fn go_home(&mut self, character: &str);
}

/// Connects to a Shared Core and listens for game clients. `client_files` is what
/// `shared-core scene client-files` made from the files of the galaxy's client.
pub async fn start(
    listen: SocketAddr,
    core_url: &str,
    galaxy: &str,
    adapter_token: String,
    spaces: &[&str],
    client_files: Option<&Path>,
) -> Result<EdgeAdapter, Box<dyn Error>> {
    let name = format!("{galaxy}-edge");
    let mut core = AdapterClientConfig::new(core_url, galaxy, name, adapter_token)
        .with_handler(SYS_DOUBLE_HOOKS_V1);
    if let Some(path) = client_files {
        core = core.with_installed(InstalledFiles::from_json(&std::fs::read(path)?)?);
    }
    let mut config = EdgeConfig::classic(listen, core, "");
    config.spaces = spaces.iter().map(|space| (*space).to_owned()).collect();
    // Only the commands that the galaxy has tested on doubles. The adapter refuses all others.
    config.commands = vec![
        EdgeCommand {
            name: "rangedshot".into(),
            tags: vec!["ranged".into()],
        },
        EdgeCommand {
            name: "meleehit".into(),
            tags: vec!["melee".into()],
        },
    ];
    Ok(SwgSourceEdgeAdapter::start(config).await?.into_inner())
}

/// Serves visits until the adapter stops or nobody can enter any more. Each entry is the login token
/// that the game client brings, with the character it is for and the visit token from the Platform.
pub async fn serve(
    mut edge: EdgeAdapter,
    mut entries: mpsc::Receiver<(Vec<u8>, EntryAdmission)>,
    mut doubles: impl Doubles,
) {
    loop {
        let event = tokio::select! {
            entry = entries.recv() => {
                let Some((login_token, admission)) = entry else { break };
                let character = admission.canonical_character_id.clone();
                if let Err(error) = edge.authorize_entry(login_token, admission).await {
                    eprintln!("{character} cannot enter: {error}");
                }
                continue;
            }
            event = edge.next_event() => event,
        };
        let Some(event) = event else { break };
        let (call_id, answer) = match event {
            EdgeEvent::RulesChanged {
                canonical_character_id,
                rules,
            } => {
                doubles.follow(&canonical_character_id, rules);
                continue;
            }
            EdgeEvent::CommandAllowed(command) => {
                doubles.run(command);
                continue;
            }
            EdgeEvent::OriginCall {
                canonical_character_id,
                call,
            } => {
                let args = serde_json::from_str(&call.args_json).unwrap_or_default();
                let answer = doubles.call(&canonical_character_id, &call.operation, &args);
                (call.call_id, answer)
            }
            EdgeEvent::TableLookup { lookup, .. } => {
                (lookup.call_id, doubles.row(&lookup.table, &lookup.row))
            }
            EdgeEvent::Returned(home) => {
                doubles.go_home(&home.canonical_character_id);
                continue;
            }
            // What a scripted trigger may do, who came in, and what the Shared Core refused.
            _ => continue,
        };
        if edge.answer(call_id, answer).await.is_err() {
            break;
        }
    }
    edge.shutdown().await;
}
