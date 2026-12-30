//! The Runner Protocol between a [`RunnerSession`] and a [`Worker`].

use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use sg_runner::*;

fn catalog() -> Arc<CatalogSnapshot> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/restoration");
    Arc::new(CatalogSnapshot::new(source::soe("restoration", &root).unwrap()).unwrap())
}

/// Writes down what it is told, and proposes its buff for whoever acts.
struct Recorder {
    buff: SymbolRef,
    log: Vec<String>,
}

impl Engine for Recorder {
    fn sync(&mut self, patches: &[ShadowPatch]) {
        self.log.push(format!("sync {}", patches.len()));
    }

    fn resync(&mut self, patches: &[ShadowPatch]) {
        self.log.push(format!("resync {}", patches.len()));
    }

    fn run(&mut self, invoke: &Invoke) -> ProposedEffects {
        self.log.push(format!("run {}", invoke.tx_id));
        ProposedEffects {
            effects: vec![Effect::BuffApplied {
                target: invoke.actor,
                buff: self.buff.clone(),
                seconds: 2.0,
            }],
            ..ProposedEffects::default()
        }
    }

    fn commit(&mut self, applied: &[Effect]) {
        self.log.push(format!("commit {}", applied.len()));
    }

    fn abort(&mut self) {
        self.log.push("abort".into());
    }
}

struct Pair {
    core: RunnerSession,
    runner: Worker<Recorder>,
    /// Everything that the core sent.
    sent: Vec<Message>,
}

impl Pair {
    fn new() -> Self {
        let catalog = catalog();
        let engine = Recorder {
            buff: catalog.symbol(SymbolKind::Buffs, "ember_ward").unwrap(),
            log: Vec::new(),
        };
        let mut pair = Self {
            core: RunnerSession::new("arena", catalog.clone()),
            runner: Worker::new(engine, catalog, "test"),
            sent: Vec::new(),
        };
        assert_eq!(pair.exchange(), []);
        pair
    }

    /// Passes messages on until neither side has any, and returns the proposals.
    fn exchange(&mut self) -> Vec<ProposedEffects> {
        let mut proposals = Vec::new();
        loop {
            let sent = self.core.take_outbox();
            if sent.is_empty() {
                return proposals;
            }
            for message in sent {
                self.sent.push(message.clone());
                let (answer, ok) = self.runner.handle(message);
                ok.unwrap();
                if let Some(answer) = answer {
                    proposals.extend(self.core.receive(answer).unwrap());
                }
            }
        }
    }

    fn log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.runner.engine.log)
    }
}

const ANA: Subject = Subject::Visitor(7);

fn call() -> Call {
    Call::MenuSelect {
        object: Subject::Object(3),
        item: "use".into(),
    }
}

#[test]
fn messages_are_lines_of_json() {
    let buff = catalog().symbol(SymbolKind::Buffs, "ember_ward").unwrap();
    let symbol = json!({
        "origin": "restoration", "kind": "buffs", "name": "ember_ward", "crc": 1724399863u32
    });
    let applied = Effect::BuffApplied {
        target: ANA,
        buff,
        seconds: 6.0,
    };
    let effect = json!({
        "kind": "buff_applied", "target": { "visitor": 7 }, "buff": symbol, "seconds": 6.0
    });
    let messages = [
        (
            Message::Invoke(Invoke {
                tx_id: 1,
                revision: 4,
                actor: ANA,
                call: call(),
            }),
            json!({
                "type": "Invoke", "tx_id": 1, "revision": 4, "actor": { "visitor": 7 },
                "kind": "menu_select", "payload": { "object": { "object": 3 }, "item": "use" }
            }),
        ),
        (
            Message::CommitDelta(CommitDelta {
                tx_id: 1,
                epoch: 5,
                applied_effects: vec![applied],
            }),
            json!({ "type": "CommitDelta", "tx_id": 1, "epoch": 5, "applied_effects": [effect] }),
        ),
        (
            Message::Abort(Abort {
                tx_id: 2,
                reason: "no".into(),
            }),
            json!({ "type": "Abort", "tx_id": 2, "reason": "no" }),
        ),
    ];
    let mut stream = Vec::new();
    for (message, expected) in &messages {
        assert_eq!(serde_json::to_value(message).unwrap(), *expected);
        write_message(&mut stream, message).unwrap();
    }
    assert_eq!(stream.iter().filter(|byte| **byte == b'\n').count(), 3);
    let mut stream = BufReader::new(&stream[..]);
    for (message, _) in messages {
        assert_eq!(read_message(&mut stream).unwrap(), Some(message));
    }
    assert_eq!(read_message(&mut stream).unwrap(), None);

    // Neither side guesses what the other means.
    for wrong in [
        r#"{"type":"Abort","tx_id":2,"why":"no"}"#,
        r#"{"type":"Rollback","tx_id":2}"#,
        r#"{"type":"ProposedEffects","tx_id":2,"effects":[{"kind":"teleported","target":{"visitor":7}}]}"#,
    ] {
        let line = format!("{wrong}\n");
        assert!(read_message(&mut line.as_bytes()).is_err(), "{wrong}");
    }
    assert!(read_message(&mut &b"{\"type\":\"Abort\",\"tx_id\":2}"[..]).is_err());
}

#[test]
fn a_runner_with_another_catalog_is_never_admitted() {
    let pinned = catalog();
    let mut changed = Catalog::clone(&pinned);
    changed.buffs.remove("ember_ward");
    let changed = Arc::new(CatalogSnapshot::new(changed).unwrap());
    let engine = Recorder {
        buff: pinned.symbol(SymbolKind::Buffs, "dazzled").unwrap(),
        log: Vec::new(),
    };
    let mut core = RunnerSession::new("arena", pinned.clone());
    let mut runner = Worker::new(engine, changed.clone(), "test");

    let hello = core.take_outbox().remove(0);
    let (answer, refused) = runner.handle(hello);
    assert!(matches!(refused, Err(WorkerError::OtherCatalog { .. })));
    let error = core.receive(answer.unwrap()).unwrap_err().to_string();
    assert!(error.contains("catalog_digest"), "{error}");
    assert!(
        error.contains(pinned.digest()) && error.contains(changed.digest()),
        "{error}"
    );

    assert!(core.catalog().is_err());
    assert!(core.invoke(ANA, call()).is_err() && core.sync(Vec::new()).is_err());
    assert_eq!(core.take_outbox(), []);
}

#[test]
fn one_transaction_is_open_at_a_time_and_epochs_only_grow() {
    let mut pair = Pair::new();
    let first = pair.core.invoke(ANA, call()).unwrap();
    pair.core.sync(Vec::new()).unwrap();
    let second = pair.core.invoke(ANA, call()).unwrap();
    let proposals = pair.exchange();
    assert_eq!(proposals.len(), 1);
    assert_eq!(
        (proposals[0].tx_id, pair.log()),
        (first, vec!["run 1".to_owned()])
    );

    pair.core
        .commit(first, proposals[0].effects.clone())
        .unwrap();
    assert_eq!(pair.exchange()[0].tx_id, second);
    assert_eq!(pair.log(), ["commit 1", "sync 0", "run 2"]);
    assert!(pair.core.abort(second, "no"));
    assert_eq!(pair.exchange(), []);
    assert_eq!(pair.log(), ["abort"]);

    let epochs: Vec<u64> = pair
        .sent
        .iter()
        .filter_map(|message| match message {
            Message::SyncShadow(sync) => Some(sync.epoch),
            Message::CommitDelta(delta) => Some(delta.epoch),
            _ => None,
        })
        .collect();
    assert_eq!(epochs, [1, 2]);
}

#[test]
fn everything_that_comes_twice_counts_once() {
    let mut pair = Pair::new();
    pair.core.sync(Vec::new()).unwrap();
    let tx = pair.core.invoke(ANA, call()).unwrap();
    let proposal = pair.exchange().remove(0);
    pair.core.commit(tx, proposal.effects.clone()).unwrap();
    pair.exchange();
    let aborted = pair.core.invoke(ANA, call()).unwrap();
    pair.exchange();
    pair.core.abort(aborted, "no");
    pair.exchange();
    assert_eq!(
        pair.log(),
        ["sync 0", "run 1", "commit 1", "run 2", "abort"]
    );

    // The Runner hears all of it again.
    for message in pair.sent.clone().into_iter().skip(1) {
        let (answer, ok) = pair.runner.handle(message);
        assert_eq!(ok, Ok(()));
        // So does the core, which has settled both transactions.
        if let Some(answer) = answer {
            assert_eq!(pair.core.receive(answer), Ok(None));
        }
    }
    assert_eq!(pair.log(), [""; 0]);
    assert!(pair.core.commit(tx, proposal.effects).is_err());
    assert!(!pair.core.abort(aborted, "no") && !pair.core.abort(tx, "no"));
    assert_eq!(pair.core.take_outbox(), []);
}

#[test]
fn a_proposal_with_a_symbol_that_is_not_pinned_is_aborted() {
    let mut pair = Pair::new();
    pair.runner.engine.buff.name = "made_up".into();
    let tx = pair.core.invoke(ANA, call()).unwrap();
    let proposal = pair.exchange().remove(0);
    assert!(proposal.effects.is_empty() && proposal.error.unwrap().contains("made_up"));
    assert_eq!(pair.log(), ["run 1", "abort"]);
    assert!(pair.core.commit(tx, Vec::new()).is_err());
}

#[test]
fn a_new_connection_loses_what_was_open_and_counts_on() {
    let mut pair = Pair::new();
    pair.core.sync(Vec::new()).unwrap();
    let open = pair.core.invoke(ANA, call()).unwrap();
    let waiting = pair.core.invoke(ANA, call()).unwrap();
    pair.exchange();
    assert_eq!(pair.core.reconnect(), [open, waiting]);
    assert!(pair.core.invoke(ANA, call()).is_err());

    // Nothing runs before the new Runner knows what the shadows are.
    let buff = pair.runner.engine.buff.clone();
    let engine = Recorder {
        buff,
        log: Vec::new(),
    };
    pair.runner = Worker::new(engine, catalog(), "test");
    pair.exchange();
    let stale = SessionError::Stale {
        origin: "restoration".into(),
    };
    assert_eq!(pair.core.invoke(ANA, call()), Err(stale.clone()));
    assert_eq!(pair.core.sync(Vec::new()), Err(stale));
    pair.core.resync(Vec::new()).unwrap();
    pair.core.release();
    let next = pair.core.invoke(ANA, call()).unwrap();
    assert_eq!(pair.exchange()[0].tx_id, next);
    assert!(next > waiting && pair.core.epoch() == 2);
}

/// A Runner without a change that it never got would run on shadows that nobody has.
#[test]
fn a_runner_goes_on_only_with_the_next_epoch_or_after_a_resync() {
    let sync = |epoch, resync| {
        Message::SyncShadow(SyncShadow {
            space_id: "arena".into(),
            epoch,
            resync,
            patches: Vec::new(),
        })
    };
    let mut pair = Pair::new();
    assert_eq!(pair.runner.handle(sync(1, false)), (None, Ok(())));
    let missed = |last, next| (None, Err(WorkerError::MissedEpoch { last, next }));
    assert_eq!(pair.runner.handle(sync(3, false)), missed(1, 3));
    // It has not taken the wrong one for the last, and duplicates still change nothing.
    assert_eq!(pair.runner.handle(sync(1, false)), (None, Ok(())));
    assert_eq!(pair.runner.handle(sync(2, false)), (None, Ok(())));
    assert_eq!(pair.runner.handle(sync(9, true)), (None, Ok(())));
    assert_eq!(pair.runner.handle(sync(9, true)), (None, Ok(())));
    assert_eq!(pair.log(), ["sync 0", "sync 0", "resync 0"]);

    // A commit counts as well, and one that is refused has settled nothing.
    let invoke = Message::Invoke(Invoke {
        tx_id: 1,
        revision: 9,
        actor: ANA,
        call: call(),
    });
    pair.runner.handle(invoke).1.unwrap();
    let commit = |epoch| {
        Message::CommitDelta(CommitDelta {
            tx_id: 1,
            epoch,
            applied_effects: Vec::new(),
        })
    };
    assert_eq!(pair.runner.handle(commit(11)), missed(9, 11));
    assert_eq!(pair.runner.handle(commit(10)), (None, Ok(())));
    assert_eq!(pair.runner.handle(sync(11, false)), (None, Ok(())));
    assert_eq!(pair.log(), ["run 1", "commit 0", "sync 0"]);
}

#[test]
fn a_commit_that_cannot_be_said_stops_everything_until_a_resync() {
    let mut pair = Pair::new();
    let tx = pair.core.invoke(ANA, call()).unwrap();
    let proposal = pair.exchange().remove(0);
    let waiting = pair.core.invoke(ANA, call()).unwrap();
    pair.core.sync(Vec::new()).unwrap();
    let mut applied = proposal.effects;
    let Effect::BuffApplied { buff, .. } = &mut applied[0] else {
        panic!("a buff, not {applied:?}");
    };
    buff.name = "made_up".into();
    assert!(pair.core.commit(tx, applied).is_err());
    assert_eq!(pair.exchange(), []);
    assert_eq!(pair.log(), ["run 1", "abort"]);
    let stale = pair.core.invoke(ANA, call());
    assert!(matches!(stale, Err(SessionError::Stale { .. })));

    let enter = ShadowPatch::Enter {
        subject: ANA,
        name: "Ana".into(),
        home: "core3".into(),
        snapshot: None,
    };
    pair.core.resync(vec![enter]).unwrap();
    pair.core.release();
    // The change that waited is in the new state, and what was to run goes ahead on it.
    assert_eq!(pair.exchange()[0].tx_id, waiting);
    assert_eq!(pair.log(), ["resync 1", "run 2"]);
}

#[test]
fn a_symbol_of_another_kind_is_not_taken_for_a_buff_or_a_command() {
    let mut pair = Pair::new();
    let command = catalog()
        .symbol(SymbolKind::Commands, "ember_ward")
        .unwrap();
    let as_command = |symbol: &SymbolRef| Call::Command {
        command: symbol.clone(),
        target: None,
        args: json!(null),
    };
    let buff = pair.runner.engine.buff.clone();
    assert!(pair.core.invoke(ANA, as_command(&buff)).is_err());
    pair.runner.engine.buff = command.clone();
    pair.core.invoke(ANA, as_command(&command)).unwrap();
    let error = pair.exchange().remove(0).error.unwrap();
    assert!(error.contains("one of the buffs belongs"), "{error}");
}

#[test]
fn someone_enters_with_what_is_known_of_the_character_or_without() {
    let enter = |snapshot| ShadowPatch::Enter {
        subject: ANA,
        name: "Ana".into(),
        home: "core3".into(),
        snapshot,
    };
    let bare = json!({
        "op": "enter", "subject": { "visitor": 7 }, "name": "Ana", "home": "core3"
    });
    assert_eq!(serde_json::to_value(enter(None)).unwrap(), bare);
    let mut null = bare.clone();
    null["snapshot"] = json!(null);
    assert_eq!(
        serde_json::from_value::<ShadowPatch>(null).unwrap(),
        enter(None)
    );

    let known = json!({
        "template": "object/creature/player/shared_lamplighter.iff",
        "attributes": { "health": { "current": 700.0, "maximum": 1000.0 } },
        "posture": "sitting",
        "stats": { "night_vision": 15.0 },
        "equipment": [{
            "template": "object/tangible/shared_lantern.iff", "slot": "hold_l", "name": "Old Lantern",
            "stats": { "wick": 3.0 }, "native": { "charges": 4 }
        }],
        "native": { "level": 90 }
    });
    let snapshot: Snapshot = serde_json::from_value(known.clone()).unwrap();
    assert_eq!(snapshot.attributes["health"].maximum, 1000.0);
    assert_eq!(snapshot.equipment[0].slot.as_deref(), Some("hold_l"));
    let message = Message::SyncShadow(SyncShadow {
        space_id: "arena".into(),
        epoch: 1,
        resync: false,
        patches: vec![enter(Some(snapshot))],
    });
    let mut line = Vec::new();
    write_message(&mut line, &message).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(json["patches"][0]["snapshot"], known);
    assert_eq!(json.get("resync"), None);
    assert_eq!(read_message(&mut &line[..]).unwrap(), Some(message));
    // A misspelt field is not lost on anyone.
    let wrong = serde_json::from_value::<Snapshot>(json!({ "atributes": {} }));
    assert!(wrong.is_err());
}

fn enter_as(name: String) -> ShadowPatch {
    ShadowPatch::Enter {
        subject: ANA,
        name,
        home: "core3".into(),
        snapshot: None,
    }
}

#[test]
fn a_frozen_session_sends_nothing_that_waits_when_the_open_transaction_ends() {
    for is_committed in [false, true] {
        let mut pair = Pair::new();
        let open = pair.core.invoke(ANA, call()).unwrap();
        let proposal = pair.exchange().remove(0);
        let waiting = pair.core.invoke(ANA, call()).unwrap();
        pair.core.freeze();
        if is_committed {
            pair.core.commit(open, proposal.effects).unwrap();
        } else {
            assert!(pair.core.abort(open, "it missed the commit"));
        }
        assert_eq!(pair.exchange(), []);
        let end = if is_committed { "commit 1" } else { "abort" };
        assert_eq!(pair.log(), ["run 1", end]);

        pair.core.resync(vec![enter_as("Ana".into())]).unwrap();
        pair.core.release();
        assert_eq!(pair.exchange()[0].tx_id, waiting);
        assert_eq!(pair.log(), ["resync 1", "run 2"]);
    }
}

#[test]
fn what_waits_runs_after_all_that_is_put_on_the_shadows_before_the_release() {
    let mut pair = Pair::new();
    let open = pair.core.invoke(ANA, call()).unwrap();
    pair.exchange();
    let waiting = pair.core.invoke(ANA, call()).unwrap();
    pair.core.freeze();
    pair.core.abort(open, "it was lost");
    pair.core.resync(vec![enter_as("Ana".into())]).unwrap();
    assert_eq!(pair.exchange(), []);
    pair.core.invoke(ANA, call()).unwrap();
    pair.core.sync(Vec::new()).unwrap();
    pair.core.sync(vec![enter_as("Bea".into())]).unwrap();
    assert_eq!(pair.exchange(), []);
    assert_eq!(
        pair.log(),
        ["run 1", "abort", "resync 1", "sync 0", "sync 1"]
    );
    pair.core.release();
    assert_eq!(pair.exchange()[0].tx_id, waiting);
    // From then on, changes wait their turn again.
    pair.core.sync(Vec::new()).unwrap();
    pair.core.abort(waiting, "enough");
    pair.exchange();
    assert_eq!(pair.log(), ["run 2", "abort", "run 3"]);
}

/// What it says would be from before the transaction, and take back what that one comes to.
#[test]
fn a_resync_is_refused_while_a_transaction_is_open() {
    let mut pair = Pair::new();
    let open = pair.core.invoke(ANA, call()).unwrap();
    let busy = SessionError::Busy {
        origin: "restoration".into(),
        tx_id: open,
    };
    assert_eq!(pair.core.resync(Vec::new()), Err(busy.clone()));
    let proposal = pair.exchange().remove(0);
    assert!(pair.core.is_busy());
    assert_eq!(pair.core.resync(Vec::new()), Err(busy));
    // Changes that wait are still there afterwards.
    pair.core.sync(Vec::new()).unwrap();
    pair.core.commit(open, proposal.effects).unwrap();
    assert!(!pair.core.is_busy());
    pair.core.resync(Vec::new()).unwrap();
    pair.exchange();
    assert_eq!(pair.log(), ["run 1", "commit 1", "sync 0", "resync 0"]);
}

#[test]
fn a_change_that_fits_into_no_message_leaves_a_stale_session_stale() {
    let mut pair = Pair::new();
    let large = || enter_as("x".repeat(MAX_MESSAGE_BYTES - 40));
    let is_too_large =
        |done| matches!(done, Err(SessionError::TooLarge { bytes, most }) if bytes > most);
    assert!(is_too_large(pair.core.sync(vec![large()])));
    pair.core.freeze();
    let small = enter_as("Ana".into());
    assert!(is_too_large(pair.core.resync(vec![small.clone(), large()])));
    let stale = pair.core.invoke(ANA, call());
    assert!(matches!(stale, Err(SessionError::Stale { .. })));
    assert_eq!(pair.core.take_outbox(), []);

    // The largest one that fits is sent, and is one that the other side reads.
    let bare = serde_json::to_vec(&enter_as(String::new())).unwrap().len();
    let Err(SessionError::TooLarge { most, .. }) = pair.core.resync(vec![large()]) else {
        panic!("it is too large");
    };
    let largest = enter_as("x".repeat(most - bare - 1));
    pair.core.resync(vec![small, largest]).unwrap();
    let sent = pair.core.take_outbox();
    assert_eq!(sent.len(), 2);
    for message in sent {
        let mut line = Vec::new();
        write_message(&mut line, &message).unwrap();
        assert_eq!(read_message(&mut &line[..]).unwrap(), Some(message));
    }
}
