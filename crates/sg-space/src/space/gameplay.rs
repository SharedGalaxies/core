//! What scripts arrange with the doubles of visitors, `sg.server.capability.double_hooks.v1`, and
//! what they show of a game, `sg.shared.capability.gameplay_display.v1`. The space passes names and
//! numbers on and gives them no meaning.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};
use sg_modules::SYS_GAMEPLAY_DISPLAY_V1;
use sg_proto::{
    ActionShown, AttributesShown, CommandIntent, DisplayAttribute, DisplayFrame, FlightFrame,
    FlyText, HookFrame, HookVerdict, OriginCall, OriginReply, OriginRule, OriginRules,
    OriginTrigger, StateShown, TableLookup,
};
use sg_runner::{Effect, Equipment, Gauge, Snapshot, SymbolRef};

use super::commit::{state_name, subject_of};
use super::scene::{
    check_galaxy_name, check_path, check_text, json_object, refused, visitor_gone, MAX_JSON_BYTES,
};
use super::*;
use crate::event::engine_posture_name;

/// Most rules of one package at the same time, and their size together.
const MAX_RULES: usize = 256;
const MAX_RULE_BYTES: usize = 16 * 1024;
/// Most calls and lookups that one visitor's galaxy has yet to answer.
const MAX_CALLS_PER_VISIT: usize = 64;
/// Most attributes, and most states, that are shown of one visitor or entity.
const MAX_SHOWN: usize = 32;
const MAX_ID_BYTES: usize = 64;
const MAX_TAGS: usize = 16;
const MAX_ROW_BYTES: usize = 255;
pub(super) const MAX_LABEL_CHARS: usize = 127;
const MAX_FLY_TEXT_CHARS: usize = 127;
const MAX_ERROR_CHARS: usize = 512;
/// Longest that a state is shown, which is a day.
const MAX_STATE_SECONDS: f32 = 86_400.0;

/// A visitor or an entity, as something that a game is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subject {
    Visit(u64),
    Entity(u64),
}

impl Subject {
    /// Its visit and its entity as messages have them, of which one is 0.
    pub(super) fn ids(subject: Option<Self>) -> (u64, u64) {
        match subject {
            Some(Self::Visit(id)) => (id, 0),
            Some(Self::Entity(id)) => (0, id),
            None => (0, 0),
        }
    }
}

/// Rules of one package that hold together, until they are removed or the visit is over.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuleSet {
    pub package: String,
    /// The visitor they are for, or everyone who takes part.
    pub visit_id: Option<u64>,
    /// Only for those who have one of these modules.
    pub modules: Option<BTreeSet<String>>,
    pub rules: Vec<OriginRule>,
}

/// What to show of an attribute from now on.
#[derive(Clone, Debug, PartialEq)]
pub struct AttributeChange {
    pub name: String,
    /// The current number, and the maximum if that changes. `None` to show it no longer.
    pub shown: Option<(f32, Option<f32>)>,
    /// What players read in place of the name, if that changes.
    pub label: Option<String>,
}

/// What came of a call to an Origin Galaxy, or of a lookup.
#[derive(Clone, Debug, PartialEq)]
pub struct OriginAnswer {
    pub visit_id: u64,
    pub call_id: u64,
    pub result: Result<Value, String>,
}

/// One of the states of someone, without its recipients, and when it ends.
#[derive(Clone, Debug)]
struct State {
    shown: StateShown,
    /// The Origin Galaxy of the Runner whose buff it is, and what the Runner knows it as.
    buff: Option<(String, Effect)>,
    looks: BuffLooks,
    until: Option<Instant>,
}

impl State {
    /// How many seconds it lasts from now, or 0 if it has no end. `None` once it is over.
    fn seconds_left(&self, now: Instant) -> Option<f32> {
        let Some(until) = self.until else {
            return Some(0.0);
        };
        let left = until.saturating_duration_since(now);
        (!left.is_zero()).then_some(left.as_secs_f32())
    }
}

/// A buff as each visitor's client is to know it, by the id of the visit. `None` for one that is to see
/// nothing of it. A visitor who is missing here sees nothing until somebody decides. Without any looks,
/// everyone knows it as the state says.
pub(super) type BuffLooks = Option<BTreeMap<u64, Option<SymbolRef>>>;

#[derive(Clone, Debug, Default)]
pub(super) struct Shown {
    /// By name, each with all that is known of it.
    attributes: BTreeMap<String, DisplayAttribute>,
    states: BTreeMap<String, State>,
}

#[derive(Default)]
pub(super) struct Gameplay {
    last_rules: u64,
    /// In the order in which they were set up.
    rules: BTreeMap<u64, RuleSet>,
    /// The rules that each visit was told last, if there are any.
    told: BTreeMap<u64, Vec<OriginRule>>,
    /// The visits of the calls that wait for an answer.
    calls: BTreeMap<u64, u64>,
    answers: Vec<OriginAnswer>,
    pub(super) shown: BTreeMap<Subject, Shown>,
    /// The last transaction of each Origin Runner that was applied, with what it changed.
    pub(super) last_commits: BTreeMap<String, (u64, Vec<Effect>)>,
}

impl Gameplay {
    pub fn attribute(&self, subject: Subject, name: &str) -> Option<&DisplayAttribute> {
        self.shown.get(&subject)?.attributes.get(name)
    }

    pub fn forget_visits(&mut self, visit_ids: &[u64]) {
        let ended = |id: &u64| visit_ids.contains(id);
        self.rules
            .retain(|_, set| !set.visit_id.as_ref().is_some_and(ended));
        self.told.retain(|id, _| !ended(id));
        self.calls.retain(|_, visit_id| !ended(visit_id));
        self.answers.retain(|answer| !ended(&answer.visit_id));
        self.shown
            .retain(|subject, _| !matches!(subject, Subject::Visit(id) if ended(id)));
        let states = self
            .shown
            .values_mut()
            .flat_map(|of| of.states.values_mut());
        for looks in states.filter_map(|state| state.looks.as_mut()) {
            looks.retain(|id, _| !ended(id));
        }
    }

    pub fn forget_entities(&mut self, entities: &BTreeMap<u64, SceneEntity>) {
        self.shown.retain(|subject, _| match subject {
            Subject::Visit(_) => true,
            Subject::Entity(id) => entities.contains_key(id),
        });
    }

    /// The rules for a visitor, in the order in which they were set up.
    fn rules_for(&self, visit_id: u64, visit: &Visit) -> Vec<OriginRule> {
        if visit.role == Role::Spectator {
            let block = OriginRule {
                block: true,
                ..Default::default()
            };
            return visit.has_hooks.then_some(block).into_iter().collect();
        }
        if !visit.takes_commands() {
            return Vec::new();
        }
        let sets = self.rules.values().filter(|set| {
            let modules = set.modules.as_ref();
            set.visit_id.is_none_or(|id| id == visit_id)
                && modules.is_none_or(|modules| modules.iter().any(|id| visit.supports(id)))
        });
        sets.flat_map(|set| &set.rules).cloned().collect()
    }
}

/// Call ids stay unique over every Shared Space of the process.
fn next_call_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// Checks what a galaxy calls a command, a kind of command, an operation or a number.
pub(super) fn check_id(what: &str, id: &str) -> Result<(), ErrorResponse> {
    let plain = |b: u8| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'/')
    };
    if !(1..=MAX_ID_BYTES).contains(&id.len()) || !id.bytes().all(plain) {
        return Err(refused(format!(
            "{what} `{id}` is not a name of up to {MAX_ID_BYTES} lowercase letters, digits and \
             `_-./`"
        )));
    }
    Ok(())
}

fn check_number(what: &str, number: f32) -> Result<(), ErrorResponse> {
    if !number.is_finite() {
        return Err(refused(format!("{what} needs a finite number")));
    }
    Ok(())
}

fn check_rule(rule: &OriginRule) -> Result<(), ErrorResponse> {
    for command in &rule.commands {
        match command.strip_suffix('*') {
            Some("") => {}
            Some(start) => check_id("the command", start)?,
            None => check_id("the command", command)?,
        }
    }
    for tag in &rule.command_tags {
        check_id("the kind of command", tag)?;
    }
    if rule.suppress.len() > MAX_TAGS {
        return Err(refused(format!(
            "a rule cannot suppress more than {MAX_TAGS} things"
        )));
    }
    for tag in &rule.suppress {
        check_id("what a rule suppresses", tag)?;
    }
    for number in &rule.numbers {
        check_id("the number", &number.name)?;
        check_number("a rule", number.number)?;
    }
    check_text("the notice of a rule", &rule.notice, MAX_ERROR_CHARS)
}

/// What an Origin Galaxy asks about, once it is checked.
struct Asked {
    hook_id: u64,
    event: SpaceEvent,
    /// Whether it cannot go ahead, whatever scripts say.
    is_blocked: bool,
}

impl Asked {
    /// What goes ahead, as the galaxy reads it.
    fn verdict(&self) -> HookVerdict {
        let mut data = self.event.data.clone();
        if self.event.name == SpaceEvent::VISITOR_COMMAND {
            data.retain(|field, _| field == "command" || field == "args");
        }
        HookVerdict {
            hook_id: self.hook_id,
            allowed: true,
            data_json: Value::Object(data).to_string(),
        }
    }
}

fn refusal(hook_id: u64) -> HookVerdict {
    HookVerdict {
        hook_id,
        allowed: false,
        data_json: String::new(),
    }
}

impl Space {
    /// Sets rules up that the galaxies of visitors apply by themselves. They hold until
    /// [`Self::remove_rules`] gets the returned id.
    pub fn add_rules(&mut self, set: RuleSet) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        self.check_used(SYS_DOUBLE_HOOKS_V1)?;
        set.rules.iter().try_for_each(check_rule)?;
        if let Some(visit_id) = set.visit_id {
            self.check_takes_part(visit_id, SYS_DOUBLE_HOOKS_V1)?;
        }
        let known = self.gameplay.rules.values();
        let own = known.filter(|known| known.package == set.package);
        let rules = own.chain([&set]).flat_map(|set| &set.rules);
        let rules: Vec<OriginRule> = rules.cloned().collect();
        let count = rules.len();
        let all = HookFrame::OriginRules(OriginRules {
            rules,
            ..Default::default()
        });
        let bytes = ModuleFrame::from(all).payload.len();
        if count > MAX_RULES || bytes > MAX_RULE_BYTES {
            return Err(refused(format!(
                "`{}` has more than {MAX_RULES} rules or {MAX_RULE_BYTES} bytes of them",
                set.package
            )));
        }
        self.gameplay.last_rules += 1;
        let id = self.gameplay.last_rules;
        self.gameplay.rules.insert(id, set);
        Ok((id, self.tell_rules()))
    }

    pub fn remove_rules(&mut self, id: u64) -> Vec<Delivery> {
        self.gameplay.rules.remove(&id);
        self.tell_rules()
    }

    /// Tells the galaxies the rules of every visitor for whom they are not what they were.
    pub(super) fn tell_rules(&mut self) -> Vec<Delivery> {
        let mut changed: BTreeMap<&str, Vec<(Vec<OriginRule>, Vec<u64>)>> = BTreeMap::new();
        for (&visit_id, visit) in &self.visits {
            let rules = self.gameplay.rules_for(visit_id, visit);
            let told = self.gameplay.told.get(&visit_id);
            if told.map_or(&[][..], Vec::as_slice) == rules {
                continue;
            }
            if rules.is_empty() {
                self.gameplay.told.remove(&visit_id);
            } else {
                self.gameplay.told.insert(visit_id, rules.clone());
            }
            let groups = changed.entry(&visit.origin_galaxy_id).or_default();
            match groups.iter_mut().find(|(known, _)| *known == rules) {
                Some((_, visits)) => visits.push(visit_id),
                None => groups.push((rules, vec![visit_id])),
            }
        }
        let mut deliveries = Vec::new();
        for (galaxy, groups) in changed {
            for (rules, recipient_visit_ids) in groups {
                let about = recipient_visit_ids[0];
                let frame = HookFrame::OriginRules(OriginRules {
                    recipient_visit_ids,
                    rules,
                });
                deliveries.push(Delivery::new(galaxy, about, frame));
            }
        }
        deliveries
    }

    /// Checks that a visitor is here who takes part, and does so with this Capability.
    pub(super) fn check_takes_part(
        &self,
        visit_id: u64,
        capability: &str,
    ) -> Result<&Visit, ErrorResponse> {
        self.check_used(capability)?;
        let visit = self.visits.get(&visit_id).filter(|visit| visit.is_active());
        let visit = visit.ok_or_else(|| refused("the visitor is gone"))?;
        if visit.role == Role::Spectator {
            return Err(refused("the visitor is a spectator"));
        }
        if !visit.supports(capability) {
            return Err(self.not_supported(visit_id, capability));
        }
        Ok(visit)
    }

    /// Asks the galaxy of a visitor to do something with the double. The answer comes with
    /// [`Self::take_answers`] under the returned id.
    pub fn call_origin(
        &mut self,
        visit_id: u64,
        call: OriginCall,
        target: Option<Subject>,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        check_id("the operation", &call.operation)?;
        json_object("what a call is about", &call.args_json)?;
        if let Some(target) = target {
            self.place_of(target)?;
        }
        let (target_visit_id, target_entity_id) = Subject::ids(target);
        self.ask_origin(visit_id, |call_id| {
            HookFrame::OriginCall(OriginCall {
                call_id,
                target_visit_id,
                target_entity_id,
                ..call
            })
        })
    }

    /// Reads a row of a table of a visitor's galaxy, as [`Self::call_origin`] calls it.
    pub fn look_up(
        &mut self,
        visit_id: u64,
        lookup: TableLookup,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        check_path("the table", &lookup.table)?;
        if lookup.table.is_empty() || lookup.row.len() > MAX_ROW_BYTES {
            return Err(refused("a lookup needs a table and the name of a row"));
        }
        self.ask_origin(visit_id, |call_id| {
            HookFrame::TableLookup(TableLookup { call_id, ..lookup })
        })
    }

    fn ask_origin(
        &mut self,
        visit_id: u64,
        frame: impl FnOnce(u64) -> HookFrame,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        let visit = self.check_takes_part(visit_id, SYS_DOUBLE_HOOKS_V1)?;
        let origin = visit.origin_galaxy_id.clone();
        let calls = self.gameplay.calls.values();
        if calls.filter(|caller| **caller == visit_id).count() >= MAX_CALLS_PER_VISIT {
            return Err(refused(format!(
                "the visitor's galaxy has yet to answer {MAX_CALLS_PER_VISIT} calls"
            )));
        }
        let call_id = next_call_id();
        self.gameplay.calls.insert(call_id, visit_id);
        let delivery = Delivery::new(&origin, visit_id, frame(call_id));
        Ok((call_id, vec![delivery]))
    }

    /// Nobody waits for the answer any more. If it still comes, it is dropped.
    pub fn forget_call(&mut self, call_id: u64) {
        self.gameplay.calls.remove(&call_id);
    }

    /// Whether somebody still waits for the answer to a call.
    pub fn awaits_call(&self, call_id: u64) -> bool {
        self.gameplay.calls.contains_key(&call_id)
    }

    /// What galaxies answered since the last time.
    pub fn take_answers(&mut self) -> Vec<OriginAnswer> {
        std::mem::take(&mut self.gameplay.answers)
    }

    /// The question that a visitor's galaxy asks with a frame. `None` if it asks none, or one that the
    /// space settles by itself, or if the visit is not this galaxy's.
    pub fn hook_question(
        &self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Option<SpaceEvent> {
        self.visit_from(origin_galaxy_id, visit_id)?;
        if let Some(frame) = FlightFrame::decode(frame) {
            return self.flight_question(visit_id, frame.ok()?);
        }
        let frame = HookFrame::decode(frame)?.ok()?;
        let asked = self.asked(visit_id, &frame).ok()??;
        (asked.hook_id != 0 && !asked.is_blocked).then_some(asked.event)
    }

    /// Answers a question that scripts said no to, if a visit of this galaxy asked it.
    pub fn refuse_hook(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Vec<Delivery> {
        if let Some(Ok(frame)) = FlightFrame::decode(frame) {
            return match self.visit_from(origin_galaxy_id, visit_id) {
                Some(_) => self.refuse_flight(visit_id, frame),
                None => Vec::new(),
            };
        }
        let hook_id = match HookFrame::decode(frame) {
            Some(Ok(HookFrame::CommandIntent(intent))) => intent.hook_id,
            Some(Ok(HookFrame::OriginTrigger(trigger))) => trigger.hook_id,
            _ => 0,
        };
        let visit = self.visit_from(origin_galaxy_id, visit_id);
        let visit = visit.filter(|_| hook_id != 0);
        let verdict = HookFrame::HookVerdict(refusal(hook_id));
        let delivery = visit.map(|visit| Delivery::new(&visit.origin_galaxy_id, visit_id, verdict));
        delivery.into_iter().collect()
    }

    fn visit_from(&self, origin_galaxy_id: &str, visit_id: u64) -> Option<&Visit> {
        let visit = self.visits.get(&visit_id);
        visit.filter(|visit| visit.origin_galaxy_id == origin_galaxy_id)
    }

    /// Reads what a galaxy asks about. `None` for a frame that asks nothing. A spectator may ask, so
    /// that its galaxy hears a no.
    fn asked(&self, visit_id: u64, frame: &HookFrame) -> Result<Option<Asked>, ErrorResponse> {
        let visit = self.visits.get(&visit_id);
        let visit = visit.ok_or_else(|| unknown_visit(visit_id))?;
        let watches = visit.role == Role::Spectator;
        if !watches && !visit.takes_commands() {
            return Err(self.not_supported(visit_id, SYS_DOUBLE_HOOKS_V1));
        }
        Ok(match frame {
            HookFrame::CommandIntent(intent) => {
                let rules = self.gameplay.rules_for(visit_id, visit);
                let blocks = |rule: &OriginRule| {
                    rule.block && rule.covers(&intent.command, &intent.command_tags)
                };
                Some(Asked {
                    hook_id: intent.hook_id,
                    event: self.command_event(visit_id, intent)?,
                    is_blocked: watches || rules.iter().any(blocks),
                })
            }
            HookFrame::OriginTrigger(OriginTrigger {
                hook_id,
                name,
                data_json,
            }) => {
                let name = check_galaxy_name(name)?;
                let data = json_object("the data of a trigger", data_json)?;
                Some(Asked {
                    hook_id: *hook_id,
                    event: SpaceEvent::of_visitor(name, visit_id, Value::Object(data)),
                    is_blocked: watches,
                })
            }
            _ => None,
        })
    }

    fn command_event(
        &self,
        visit_id: u64,
        intent: &CommandIntent,
    ) -> Result<SpaceEvent, ErrorResponse> {
        if intent.hook_id == 0 {
            return Err(refused("a CommandIntent needs a `hook_id`"));
        }
        check_id("the command", &intent.command)?;
        if intent.command_tags.len() > MAX_TAGS {
            return Err(refused(format!("a command has up to {MAX_TAGS} kinds")));
        }
        for tag in &intent.command_tags {
            check_id("the kind of command", tag)?;
        }
        let args = json_object("the arguments of a command", &intent.args_json)?;
        let mut data = Map::new();
        data.insert("command".into(), intent.command.clone().into());
        data.insert("tags".into(), intent.command_tags.clone().into());
        data.insert("args".into(), Value::Object(args));
        // A target that is not here is none.
        if self.presence(intent.target_visit_id).is_some() {
            data.insert("target".into(), intent.target_visit_id.to_string().into());
        }
        let entity = Some(intent.target_entity_id);
        let entity_id = entity.filter(|id| self.entities.contains_key(id));
        Ok(SpaceEvent {
            entity_id,
            ..SpaceEvent::of_visitor(SpaceEvent::VISITOR_COMMAND, visit_id, Value::Object(data))
        })
    }

    pub(super) fn hook_frame(
        &mut self,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let frame = match HookFrame::decode(frame) {
            Some(Ok(frame)) => frame,
            _ => return Err(refused("the message of the double is malformed")),
        };
        if let HookFrame::OriginReply(reply) = frame {
            self.origin_reply(visit_id, reply);
            return Ok(Vec::new());
        }
        let Some(asked) = self.asked(visit_id, &frame)? else {
            return Err(refused("an Origin Adapter may not send this hook message"));
        };
        let verdict = if asked.is_blocked {
            refusal(asked.hook_id)
        } else {
            let verdict = asked.verdict();
            self.record(|| asked.event);
            verdict
        };
        if verdict.hook_id == 0 {
            return Ok(Vec::new());
        }
        let origin = &self.visits[&visit_id].origin_galaxy_id;
        let verdict = HookFrame::HookVerdict(verdict);
        Ok(vec![Delivery::new(origin, visit_id, verdict)])
    }

    /// Takes in an answer. One that nobody waits for is dropped, as is one from another visit.
    fn origin_reply(&mut self, visit_id: u64, reply: OriginReply) {
        let OriginReply {
            call_id,
            ok,
            error,
            data_json,
        } = reply;
        if self.gameplay.calls.get(&call_id) != Some(&visit_id) {
            tracing::debug!(visit_id, call_id, "dropped an answer nobody waits for");
            return;
        }
        self.gameplay.calls.remove(&call_id);
        let result = if !ok {
            Err(match error.as_str() {
                "" => "the galaxy did not do it".to_owned(),
                error => error.chars().take(MAX_ERROR_CHARS).collect(),
            })
        } else if data_json.len() > MAX_JSON_BYTES {
            Err(format!(
                "the galaxy answered with more than {MAX_JSON_BYTES} bytes"
            ))
        } else if data_json.is_empty() {
            Ok(Value::Null)
        } else {
            let data = serde_json::from_str(&data_json);
            data.map_err(|_| "the galaxy answered with something that is not JSON".to_owned())
        };
        self.gameplay.answers.push(OriginAnswer {
            visit_id,
            call_id,
            result,
        });
    }

    /// Where someone is. An [`ErrorCode::UnknownVisit`] if it is a visitor who is gone, and any
    /// other error for an entity.
    pub(super) fn place_of(&self, subject: Subject) -> Result<Transform, ErrorResponse> {
        match subject {
            Subject::Visit(id) => {
                let presence = self.presence(id);
                presence.map(|(place, _)| place).ok_or_else(visitor_gone)
            }
            Subject::Entity(id) => {
                let entity = self.entities.get(&id);
                let place = entity.map(|entity| entity.transform.unwrap_or_default());
                place.ok_or_else(|| refused("the entity is gone"))
            }
        }
    }

    /// Those who see what a game shows of `subject`: `audience`, or everyone within range of
    /// `place`, or everyone. None of them is without the objects of the scene if it is one.
    pub(super) fn onlookers(
        &self,
        subject: Subject,
        audience: Option<&[u64]>,
        place: Option<Transform>,
    ) -> BTreeMap<&str, Vec<u64>> {
        let range = self.sight();
        self.present(audience, |visit| {
            let near = |place: Transform| self.distance(&place, visit) <= range;
            visit.supports(SYS_GAMEPLAY_DISPLAY_V1)
                && self.shows_to(subject, visit)
                && (audience.is_some() || place.is_none_or(near))
        })
    }

    /// Shows attributes of a visitor or entity to everyone, now and whenever someone enters, for as
    /// long as it is there.
    pub fn show_attributes(
        &mut self,
        subject: Subject,
        changes: Vec<AttributeChange>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_used(SYS_GAMEPLAY_DISPLAY_V1)?;
        let known = self.gameplay.shown.get(&subject);
        let mut attributes = known.map_or_else(BTreeMap::new, |shown| shown.attributes.clone());
        let mut messages = Vec::new();
        for AttributeChange { name, shown, label } in changes {
            check_id("the attribute", &name)?;
            let before = attributes.get(&name);
            let Some((current, maximum)) = shown else {
                attributes.remove(&name);
                messages.push(DisplayAttribute {
                    name,
                    removed: true,
                    ..Default::default()
                });
                continue;
            };
            let maximum = maximum.or(before.map(|before| before.maximum));
            let maximum = maximum.unwrap_or(current);
            let label = label.or(before.map(|before| before.label.clone()));
            let label = label.unwrap_or_default();
            check_number("an attribute", current)?;
            check_number("an attribute", maximum)?;
            check_text("the label", &label, MAX_LABEL_CHARS)?;
            if label.contains(char::is_control) {
                return Err(refused("the label has characters that nobody can read"));
            }
            let attribute = DisplayAttribute {
                name,
                current,
                maximum,
                label,
                removed: false,
            };
            attributes.insert(attribute.name.clone(), attribute.clone());
            messages.push(attribute);
        }
        self.place_of(subject)?;
        if attributes.len() > MAX_SHOWN {
            return Err(refused(format!("more than {MAX_SHOWN} attributes of one")));
        }
        self.gameplay.shown.entry(subject).or_default().attributes = attributes;
        Ok(
            self.deliver(self.onlookers(subject, None, None), |recipients| {
                attributes_shown(recipients, subject, messages.clone())
            }),
        )
    }

    /// Shows a state of a visitor or entity to everyone, or ends it. It stays as attributes do, but for
    /// no longer than its `seconds`. Whom it is about comes from `subject`.
    pub fn show_state(
        &mut self,
        subject: Subject,
        state: StateShown,
        now: Instant,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.show_looks(subject, state, None, None, now)
    }

    /// Shows a state as [`Self::show_state`] does, which is a buff that clients know by `looks`. One
    /// that ends does so as it was shown, and so it does for those who are not to see it any more.
    pub(super) fn show_looks(
        &mut self,
        subject: Subject,
        state: StateShown,
        buff: Option<(String, Effect)>,
        looks: BuffLooks,
        now: Instant,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_used(SYS_GAMEPLAY_DISPLAY_V1)?;
        check_id("the state", &state.name)?;
        check_text("the label", &state.label, MAX_LABEL_CHARS)?;
        check_path("the effect", &state.effect)?;
        if !(0.0..=MAX_STATE_SECONDS).contains(&state.seconds) {
            return Err(refused(format!(
                "a state lasts between 0 and {MAX_STATE_SECONDS} seconds"
            )));
        }
        self.place_of(subject)?;
        let (visit_id, entity_id) = Subject::ids(Some(subject));
        let mut state = StateShown {
            recipient_visit_ids: Vec::new(),
            visit_id,
            entity_id,
            ..state
        };
        let shown = self.gameplay.shown.entry(subject).or_default();
        shown
            .states
            .retain(|_, state| state.until.is_none_or(|until| until > now));
        let mut looks = looks;
        let mut replaced = None;
        if state.active {
            if !shown.states.contains_key(&state.name) && shown.states.len() >= MAX_SHOWN {
                return Err(refused(format!("more than {MAX_SHOWN} states of one")));
            }
            let lasts = Duration::from_secs_f32(state.seconds);
            let kept = State {
                shown: state.clone(),
                buff,
                looks: looks.clone(),
                until: (!lasts.is_zero()).then(|| now + lasts),
            };
            replaced = shown.states.insert(state.name.clone(), kept);
        } else if let Some(ended) = shown.states.remove(&state.name) {
            if ended.buff.is_some() {
                state.buff_crc = ended.shown.buff_crc;
            }
            looks = ended.looks;
        }
        let onlookers = self.onlookers(subject, None, None);
        let ended = replaced.map(|before| self.hide_state(onlookers.clone(), &before, &looks));
        let mut deliveries = ended.unwrap_or_default();
        deliveries.extend(self.deliver_state(onlookers, &state, &looks));
        Ok(deliveries)
    }

    /// Ends a state for those of `recipients` who saw it `before`, and with the new `looks` do not.
    fn hide_state(
        &self,
        mut recipients: BTreeMap<&str, Vec<u64>>,
        before: &State,
        looks: &BuffLooks,
    ) -> Vec<Delivery> {
        let sees = |looks: &BuffLooks, id: &u64| {
            let looks = looks.as_ref();
            looks.is_none_or(|looks| looks.get(id).is_some_and(Option::is_some))
        };
        for visits in recipients.values_mut() {
            visits.retain(|id| sees(&before.looks, id) && !sees(looks, id));
        }
        let ended = StateShown {
            name: before.shown.name.clone(),
            visit_id: before.shown.visit_id,
            entity_id: before.shown.entity_id,
            buff_crc: before.shown.buff_crc,
            ..Default::default()
        };
        recipients.retain(|_, visits| !visits.is_empty());
        self.deliver_state(recipients, &ended, &before.looks)
    }

    /// Sends each of `recipients` a state as its client is to know it.
    fn deliver_state(
        &self,
        recipients: BTreeMap<&str, Vec<u64>>,
        state: &StateShown,
        looks: &BuffLooks,
    ) -> Vec<Delivery> {
        let mut deliveries = Vec::new();
        for (galaxy, visits) in recipients {
            let mut by_crc: BTreeMap<u32, Vec<u64>> = BTreeMap::new();
            for id in visits {
                let crc = match looks {
                    None => Some(state.buff_crc),
                    Some(looks) => looks.get(&id).and_then(|look| Some(look.as_ref()?.crc)),
                };
                if let Some(crc) = crc {
                    by_crc.entry(crc).or_default().push(id);
                }
            }
            for (buff_crc, visits) in by_crc {
                deliveries.extend(self.deliver([(galaxy, visits)].into(), |ids| {
                    DisplayFrame::StateShown(StateShown {
                        recipient_visit_ids: ids,
                        buff_crc,
                        ..state.clone()
                    })
                }));
            }
        }
        deliveries
    }

    /// The buffs of Runners that still last, each with the Origin Galaxy of its Runner.
    pub fn lasting(&self, now: Instant) -> Vec<(String, Effect)> {
        self.buffs(now, |_, _| true)
    }

    /// The buffs that nobody has decided on for this visitor, whether it is to see them and as what.
    pub fn unpresented(&self, visit_id: u64, now: Instant) -> Vec<(String, Effect)> {
        let Some(visit) = self.visits.get(&visit_id) else {
            return Vec::new();
        };
        self.buffs(now, |subject, looks| {
            let is_open = looks
                .as_ref()
                .is_some_and(|looks| !looks.contains_key(&visit_id));
            is_open && visit.supports(SYS_GAMEPLAY_DISPLAY_V1) && self.shows_to(subject, visit)
        })
    }

    fn buffs(
        &self,
        now: Instant,
        wanted: impl Fn(Subject, &BuffLooks) -> bool,
    ) -> Vec<(String, Effect)> {
        let mut buffs = Vec::new();
        for (&subject, shown) in &self.gameplay.shown {
            for state in shown.states.values().filter(|s| wanted(subject, &s.looks)) {
                let (Some((origin, buff)), Some(left)) = (&state.buff, state.seconds_left(now))
                else {
                    continue;
                };
                let mut buff = buff.clone();
                if let Effect::BuffApplied { seconds, .. } = &mut buff {
                    *seconds = left;
                }
                buffs.push((origin.clone(), buff));
            }
        }
        buffs
    }

    /// Decides as what a visitor who came later sees a buff, and shows it.
    pub fn present_buff(
        &mut self,
        visit_id: u64,
        effect: &Effect,
        view: Option<&Effect>,
        now: Instant,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let look = view.and_then(Effect::symbol).cloned();
        let over = || refused("the buff is over");
        let buff = effect.symbol().ok_or_else(|| refused("only buffs last"))?;
        let subject = subject_of(effect.target());
        let shown = self.gameplay.shown.get_mut(&subject).ok_or_else(over)?;
        let state = shown.states.get_mut(&state_name(buff)).ok_or_else(over)?;
        let seconds = state.seconds_left(now).ok_or_else(over)?;
        let before = state.clone();
        let shown = StateShown {
            seconds,
            ..state.shown.clone()
        };
        if let Some(looks) = &mut state.looks {
            looks.insert(visit_id, look);
        }
        let looks = state.looks.clone();
        let onlookers = self.onlookers(subject, Some(&[visit_id]), None);
        let mut deliveries = self.hide_state(onlookers.clone(), &before, &looks);
        deliveries.extend(self.deliver_state(onlookers, &shown, &looks));
        Ok(deliveries)
    }

    /// What is known of a visitor's character.
    pub fn snapshot(&self, visit_id: u64) -> Option<Snapshot> {
        let visit = self.visits.get(&visit_id)?;
        let shown = self.gameplay.shown.get(&Subject::Visit(visit_id));
        let attributes = shown.into_iter().flat_map(|shown| &shown.attributes);
        let attributes = attributes.map(|(name, attribute)| {
            let (current, maximum) = (attribute.current, attribute.maximum);
            (name.clone(), Gauge { current, maximum })
        });
        let equipment = visit.shell.wearables.iter().map(|worn| {
            let mut native = BTreeMap::from([(
                "asset_pack_id".to_owned(),
                Value::from(worn.asset_pack_id.clone()),
            )]);
            if !worn.customization_vars.is_empty() {
                let vars = worn.customization_vars.iter();
                let vars = vars.map(|(name, value)| (name.clone(), Value::from(*value)));
                native.insert(
                    "customization_vars".to_owned(),
                    Value::Object(vars.collect()),
                );
            }
            Equipment {
                template: worn.template_path.clone(),
                native,
                ..Equipment::default()
            }
        });
        let template = &visit.shell.species_template;
        Some(Snapshot {
            template: (!template.is_empty()).then(|| template.clone()),
            attributes: attributes.collect(),
            posture: Some(engine_posture_name(visit.posture).to_owned()),
            equipment: equipment.collect(),
            ..Snapshot::default()
        })
    }

    /// The Origin Galaxy and the client of a visitor.
    pub fn kit(&self, visit_id: u64) -> Option<(&str, &ClientKit)> {
        let visit = self.visits.get(&visit_id)?;
        Some((&visit.origin_galaxy_id, &visit.kit))
    }

    /// Lets text float up from a visitor or entity.
    pub fn show_fly_text(
        &self,
        subject: Subject,
        text: &str,
        color: u32,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_used(SYS_GAMEPLAY_DISPLAY_V1)?;
        check_text("the text", text, MAX_FLY_TEXT_CHARS)?;
        if color > 0xFF_FFFF {
            return Err(refused("a color is between 0 and 0xFFFFFF"));
        }
        let place = self.place_of(subject)?;
        let (visit_id, entity_id) = Subject::ids(Some(subject));
        let onlookers = self.onlookers(subject, audience, Some(place));
        Ok(self.deliver(onlookers, |recipient_visit_ids| {
            DisplayFrame::FlyText(FlyText {
                recipient_visit_ids,
                visit_id,
                entity_id,
                text: text.to_owned(),
                color,
            })
        }))
    }

    /// Shows something that one does, perhaps to another. Who is in it comes from `actor` and
    /// `target`.
    pub fn show_action(
        &self,
        actor: Subject,
        target: Option<Subject>,
        action: ActionShown,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_used(SYS_GAMEPLAY_DISPLAY_V1)?;
        for (what, path) in [
            ("the animation", &action.animation),
            ("the reaction", &action.reaction),
            ("the travelling effect", &action.travel_effect),
            ("the effect", &action.effect),
        ] {
            check_path(what, path)?;
        }
        if target.is_none() && !(action.reaction.is_empty() && action.travel_effect.is_empty()) {
            return Err(refused("a reaction or a travelling effect needs a target"));
        }
        let place = self.place_of(actor)?;
        target.map_or(Ok(()), |target| self.place_of(target).map(drop))?;
        let (actor_visit_id, actor_entity_id) = Subject::ids(Some(actor));
        let (target_visit_id, target_entity_id) = Subject::ids(target);
        let action = ActionShown {
            recipient_visit_ids: Vec::new(),
            actor_visit_id,
            actor_entity_id,
            target_visit_id,
            target_entity_id,
            ..action
        };
        // Whoever does not have the target sees only what the actor does.
        let of_actor = ActionShown {
            target_entity_id: 0,
            reaction: String::new(),
            travel_effect: String::new(),
            effect: String::new(),
            ..action.clone()
        };
        let mut onlookers = self.onlookers(actor, audience, Some(place));
        let mut others = onlookers.clone();
        let has_target =
            |id: &u64| target.is_none_or(|target| self.shows_to(target, &self.visits[id]));
        onlookers
            .values_mut()
            .for_each(|ids| ids.retain(has_target));
        others
            .values_mut()
            .for_each(|ids| ids.retain(|id| !has_target(id)));
        let show = |mut onlookers: BTreeMap<&str, Vec<u64>>, action: ActionShown| {
            onlookers.retain(|_, ids| !ids.is_empty());
            self.deliver(onlookers, |recipient_visit_ids| {
                DisplayFrame::ActionShown(ActionShown {
                    recipient_visit_ids,
                    ..action.clone()
                })
            })
        };
        let mut deliveries = show(onlookers, action);
        deliveries.extend(show(others, of_actor));
        Ok(deliveries)
    }

    /// Shows a visitor who has just loaded what everyone else already sees.
    pub(super) fn catch_up_on_gameplay(&self, visit_id: u64, now: Instant) -> Vec<Delivery> {
        let visit = &self.visits[&visit_id];
        if !visit.supports(SYS_GAMEPLAY_DISPLAY_V1) {
            return Vec::new();
        }
        let galaxy = visit.origin_galaxy_id.as_str();
        let only = || BTreeMap::from([(galaxy, vec![visit_id])]);
        let mut deliveries = Vec::new();
        let shown = self.gameplay.shown.iter();
        for (&subject, shown) in shown.filter(|(subject, _)| self.shows_to(**subject, visit)) {
            if !shown.attributes.is_empty() {
                let attributes: Vec<_> = shown.attributes.values().cloned().collect();
                deliveries.extend(self.deliver(only(), |ids| {
                    attributes_shown(ids, subject, attributes.clone())
                }));
            }
            for state in shown.states.values() {
                let Some(seconds) = state.seconds_left(now) else {
                    continue;
                };
                let shown = StateShown {
                    seconds,
                    ..state.shown.clone()
                };
                deliveries.extend(self.deliver_state(only(), &shown, &state.looks));
            }
        }
        deliveries
    }
}

fn attributes_shown(
    recipient_visit_ids: Vec<u64>,
    subject: Subject,
    attributes: Vec<DisplayAttribute>,
) -> DisplayFrame {
    let (visit_id, entity_id) = Subject::ids(Some(subject));
    DisplayFrame::AttributesShown(AttributesShown {
        recipient_visit_ids,
        visit_id,
        entity_id,
        attributes,
    })
}
