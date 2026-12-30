//! What a Shared Space arranges with the doubles of visitors through
//! `sg.server.capability.double_hooks.v1`, as an adapter passes it on.
//!
//! An adapter runs no command and reads no table itself. The Origin Galaxy does that with the
//! visitor's double, which is never saved (see `docs/home-write-guards.md`).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use sg_proto::{HookFrame, HookVerdict, OriginReply, OriginRule};

pub type JsonObject = Map<String, Value>;

/// What came of an [`OriginCall`](sg_proto::OriginCall) or a [`TableLookup`](sg_proto::TableLookup):
/// data for the script, or why there is none.
pub type Answer = Result<Value, String>;

/// Most calls of one visit that wait for the galaxy, as the Shared Core has it. A script gives up on
/// the older ones long before.
const MAX_CALLS: usize = 64;
/// Most commands of one visitor that wait for the Shared Core, and as many triggers.
pub(crate) const MAX_WAITING: usize = 32;
/// Longest JSON that the Shared Core takes from a galaxy in one message.
pub const MAX_JSON_BYTES: usize = 16 * 1024;

/// Whether something that the galaxy asked about goes ahead.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub hook_id: u64,
    pub allowed: bool,
    /// What goes ahead, which scripts may have changed: `command` and `args` for a command, and its
    /// data for a trigger.
    pub data: JsonObject,
}

impl Verdict {
    pub(crate) fn refusal(hook_id: u64) -> Self {
        Self {
            hook_id,
            allowed: false,
            data: JsonObject::new(),
        }
    }
}

impl From<&HookVerdict> for Verdict {
    /// What cannot be read does not go ahead.
    fn from(verdict: &HookVerdict) -> Self {
        let data = object(&verdict.data_json);
        Self {
            hook_id: verdict.hook_id,
            allowed: verdict.allowed && data.is_some(),
            data: data.unwrap_or_default(),
        }
    }
}

/// Reads a JSON object, or nothing as an empty one.
pub(crate) fn object(json: &str) -> Option<JsonObject> {
    if json.is_empty() {
        return Some(JsonObject::new());
    }
    serde_json::from_str(json).ok()
}

/// Writes a JSON object for the Shared Core, unless it is longer than that takes.
pub(crate) fn json(object: JsonObject) -> Option<String> {
    let json = Value::Object(object).to_string();
    (json.len() <= MAX_JSON_BYTES).then_some(json)
}

/// The first rule that keeps a galaxy from running a command.
pub fn blocking<'a>(
    rules: &'a [OriginRule],
    command: &str,
    tags: &[String],
) -> Option<&'a OriginRule> {
    let mut rules = rules.iter();
    rules.find(|rule| rule.block && rule.covers(command, tags))
}

pub(crate) fn reply(call_id: u64, answer: Answer) -> HookFrame {
    let answer = answer.and_then(|data| {
        let json = data.to_string();
        if json.len() > MAX_JSON_BYTES {
            return Err(format!("the answer is longer than {MAX_JSON_BYTES} bytes"));
        }
        Ok(json)
    });
    let (ok, error, data_json) = match answer {
        Ok(data) => (true, String::new(), data),
        Err(error) => (false, error, String::new()),
    };
    HookFrame::OriginReply(OriginReply {
        call_id,
        ok,
        error,
        data_json,
    })
}

/// The calls that wait for the galaxy.
///
/// A Shared Core that restarts counts its calls from the start again, so the galaxy only gets ids
/// that are used once. A late answer then fits no other call.
#[derive(Default)]
pub(crate) struct Calls {
    last: u64,
    /// The visit and the id that the Shared Core gave, by the id for the galaxy.
    waiting: BTreeMap<u64, (u64, u64)>,
}

impl Calls {
    /// The id for the galaxy of a call that the Shared Core made.
    pub fn open(&mut self, visit_id: u64, call_id: u64) -> u64 {
        let own = self.waiting.iter().filter(|(_, (of, _))| *of == visit_id);
        let own: Vec<u64> = own.map(|(id, _)| *id).collect();
        if own.len() >= MAX_CALLS {
            self.waiting.remove(&own[0]);
        }
        self.last += 1;
        self.waiting.insert(self.last, (visit_id, call_id));
        self.last
    }

    /// The visit and the id of the call that an answer is for. `None` if nobody waits for it.
    pub fn close(&mut self, id: u64) -> Option<(u64, u64)> {
        self.waiting.remove(&id)
    }

    /// The same for an answer from a certain visit, which has to be the one that was asked.
    pub fn close_for(&mut self, id: u64, visit_id: u64) -> Option<u64> {
        let (asked, call_id) = *self.waiting.get(&id)?;
        (asked == visit_id).then(|| self.waiting.remove(&id))?;
        Some(call_id)
    }

    pub fn forget_visit(&mut self, visit_id: u64) {
        self.waiting.retain(|_, (of, _)| *of != visit_id);
    }
}

/// Something that waits for a verdict of the Shared Core.
struct Question {
    visit_id: u64,
    hook_id: u64,
    asked_at: Instant,
}

/// What visits have asked and the Shared Core has yet to answer.
#[derive(Default)]
pub(crate) struct Questions {
    /// By the number of the frame that asks, so the oldest first.
    waiting: BTreeMap<u64, Question>,
}

impl Questions {
    /// Adds a question. If the visit has too many, its oldest is given up.
    pub fn ask(&mut self, frame: u64, visit_id: u64, hook_id: u64, now: Instant) {
        let own = self.waiting.iter().filter(|(_, q)| q.visit_id == visit_id);
        let own: Vec<u64> = own.map(|(frame, _)| *frame).collect();
        if own.len() >= MAX_WAITING {
            self.waiting.remove(&own[0]);
        }
        let question = Question {
            visit_id,
            hook_id,
            asked_at: now,
        };
        self.waiting.insert(frame, question);
    }

    /// Takes the question that a verdict for this visit answers. Returns whether there is one.
    pub fn answered(&mut self, visit_id: u64, hook_id: u64) -> bool {
        let mut waiting = self.waiting.iter();
        let found = waiting.find(|(_, q)| (q.visit_id, q.hook_id) == (visit_id, hook_id));
        let frame = found.map(|(frame, _)| *frame);
        frame.is_some_and(|frame| self.waiting.remove(&frame).is_some())
    }

    /// Takes the question that the Shared Core refused to read, and returns its hook id.
    pub fn refused(&mut self, visit_id: u64, frame: u64) -> Option<u64> {
        let question = self.waiting.get(&frame);
        let hook_id = question.filter(|q| q.visit_id == visit_id)?.hook_id;
        self.waiting.remove(&frame);
        Some(hook_id)
    }

    /// Gives up those that have waited for `timeout`.
    pub fn expire(&mut self, now: Instant, timeout: Duration) {
        self.waiting
            .retain(|_, q| now.saturating_duration_since(q.asked_at) < timeout);
    }

    pub fn forget_visit(&mut self, visit_id: u64) {
        self.waiting.retain(|_, q| q.visit_id != visit_id);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_answer_fits_one_call_of_a_visit_that_goes_on() {
        let mut calls = Calls::default();
        let first = calls.open(1, 1);
        let other = calls.open(2, 2);
        assert_eq!(calls.close(first), Some((1, 1)));
        assert_eq!(calls.close(first), None);
        calls.forget_visit(2);
        assert_eq!(calls.close(other), None);
        // After a restart of the Shared Core, both of its ids begin again.
        assert!(calls.open(1, 1) > other);
    }

    #[test]
    fn calls_that_nobody_answers_do_not_pile_up() {
        let mut calls = Calls::default();
        let oldest = calls.open(1, 1);
        for call_id in 2..=1000 {
            calls.open(1, call_id);
        }
        assert_eq!(calls.waiting.len(), MAX_CALLS);
        assert_eq!(calls.close(oldest), None);
    }

    #[test]
    fn a_verdict_answers_only_a_question_of_its_own_visit() {
        let now = Instant::now();
        let mut questions = Questions::default();
        questions.ask(1, 10, 7, now);
        assert!(!questions.answered(20, 7));
        assert_eq!(questions.refused(20, 1), None);
        assert!(questions.answered(10, 7));
        assert!(!questions.answered(10, 7));

        questions.ask(2, 10, 8, now);
        assert_eq!(questions.refused(10, 3), None);
        assert_eq!(questions.refused(10, 2), Some(8));
        assert!(!questions.answered(10, 8));
        questions.ask(3, 10, 9, now);
        questions.forget_visit(10);
        assert!(questions.waiting.is_empty());
    }

    #[test]
    fn questions_that_nobody_answers_do_not_pile_up() {
        let now = Instant::now();
        let timeout = Duration::from_millis(500);
        let mut questions = Questions::default();
        questions.ask(1, 20, 1, now);
        for frame in 2..=1000 {
            questions.ask(frame, 10, frame, now);
        }
        assert_eq!(questions.waiting.len(), MAX_WAITING + 1);
        assert!(!questions.answered(10, 2), "the oldest are given up");
        assert!(questions.answered(10, 1000));
        assert!(questions.answered(20, 1), "others keep theirs");

        questions.ask(1001, 10, 1001, now + timeout / 2);
        questions.expire(now + timeout, timeout);
        assert_eq!(questions.waiting.len(), 1);
        questions.expire(now + timeout * 2, timeout);
        assert!(questions.waiting.is_empty());
    }

    #[test]
    fn an_answer_that_is_too_long_becomes_an_error() {
        let answer = reply(7, Ok(json!("x".repeat(MAX_JSON_BYTES))));
        let HookFrame::OriginReply(answer) = answer else {
            panic!("no reply");
        };
        assert!(!answer.ok && answer.data_json.is_empty() && !answer.error.is_empty());
    }

    #[test]
    fn a_verdict_that_cannot_be_read_lets_nothing_go_ahead() {
        let mut verdict = HookVerdict {
            hook_id: 1,
            allowed: true,
            data_json: "[]".into(),
        };
        assert!(!Verdict::from(&verdict).allowed);
        verdict.data_json = r#"{"command":"burstrun"}"#.into();
        assert!(Verdict::from(&verdict).allowed);
    }
}
