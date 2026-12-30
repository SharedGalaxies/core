//! What scripts arrange with the doubles of visitors and what they show of a game, for game clients.
//!
//! Clients get only messages whose layout is known. So a shield, for which they have no bar, is told
//! as a system message, text that floats up is a speech bubble, and an effect that travels is one
//! at the actor.

use sg_proto::{
    ActionShown, AttributesShown, CommandIntent, DisplayAttribute, DisplayFrame, FlyText,
    HookFrame, HookVerdict, OriginRules, OriginTrigger, StateShown,
};

use super::*;
use crate::dialect::FULL_ATTRIBUTE;
use crate::edge::{AllowedCommand, EdgeCommand};
use crate::hooks::{self, Answer, JsonObject, Verdict, MAX_WAITING};
use crate::wire::{Creo6, DeltasMessage, PlayClientEffectObjectMessage};

/// The attributes that clients have a bar for, with their number among those of a creature.
const BARS: [(&str, u16); 3] = [("health", 0), ("action", 2), ("mind", 4)];

/// What a client's bars of a creature show, by the number of the attribute: the current number and
/// the maximum.
pub(super) type Bars = BTreeMap<u16, (i32, i32)>;

/// A command that is held back until the Shared Core has decided about it.
pub(super) struct Waiting {
    command: AllowedCommand,
    tags: Vec<String>,
    /// The number of the frame that asks about it.
    frame: u64,
    until: Instant,
}

/// An attribute that clients have no bar for, in words: "Catch: 3.4/500".
fn told(attribute: &DisplayAttribute) -> String {
    let what = match attribute.label.as_str() {
        "" => &attribute.name,
        label => label,
    };
    let (current, maximum) = (number(attribute.current), number(attribute.maximum));
    format!("{what}: {current}/{maximum}")
}

/// A number as players read it, with two decimals at most.
fn number(number: f32) -> String {
    let text = format!("{number:.2}");
    match text.trim_end_matches('0').trim_end_matches('.') {
        "-0" => "0".into(),
        text => text.into(),
    }
}

impl<D: ClientDialect> Server<D> {
    // The double

    /// Holds a command of the galaxy back until the Shared Core has decided about it, or refuses it if
    /// no script ever will.
    pub(super) async fn intercept(
        &mut self,
        from: SocketAddr,
        known: EdgeCommand,
        queued: &CommandQueueEnqueue,
    ) {
        let target_visit = self.oids.visit_of(queued.target);
        let Some(Client {
            stage: Stage::Visiting(visit),
            session,
            ..
        }) = self.clients.get_mut(&from)
        else {
            return;
        };
        if !visit.takes_commands {
            self.refused_actions += 1;
            return;
        }
        let blocked = hooks::blocking(&visit.rules, &known.name, &known.tags);
        if blocked.is_some() || visit.waiting.len() >= MAX_WAITING {
            self.refused_actions += 1;
            let notice = blocked.map(|rule| &rule.notice);
            if let Some(notice) = notice.filter(|notice| !notice.is_empty()) {
                session.send(&system_message(notice));
            }
            return;
        }
        let mut args = JsonObject::new();
        if !queued.params.0.is_empty() {
            args.insert("params".into(), queued.params.0.clone().into());
        }
        let Some(args_json) = hooks::json(args.clone()) else {
            self.refused_actions += 1;
            return;
        };
        let (visit_id, space_id) = (visit.visit_id, visit.space_id.as_str());
        let target = self.objects.at(visit_id, space_id, queued.target);
        let target_entity_id = target.map_or(0, |object| object.entity.entity_id);
        // Nobody can aim at someone in another Shared Space.
        let target_visit = target_visit.filter(|id| is_in(&self.visitors, space_id, *id));
        let target_visit_id = target_visit.unwrap_or_default();
        self.last_hook += 1;
        let command = AllowedCommand {
            canonical_character_id: visit.canonical_character_id.clone(),
            visit_id: visit.visit_id,
            command: known.name.clone(),
            args,
            target_visit_id,
            target_entity_id,
        };
        let tags = known.tags.clone();
        let intent = HookFrame::CommandIntent(CommandIntent {
            hook_id: self.last_hook,
            command: known.name,
            command_tags: known.tags,
            target_visit_id,
            target_entity_id,
            args_json,
        });
        let Some(frame) = self.link.send(visit.visit_id, intent).await else {
            self.refused_actions += 1;
            return;
        };
        let waiting = Waiting {
            command,
            tags,
            frame,
            until: Instant::now() + self.config.hook_timeout,
        };
        visit.waiting.insert(self.last_hook, waiting);
    }

    /// Lets nothing come of a command or trigger if the frame that asked about it was refused.
    pub(super) fn question_refused(&mut self, visit_id: u64, frame: u64) {
        let addr = self.client_of(visit_id);
        if let Some((visit, _)) = addr.and_then(|addr| self.visiting(addr)) {
            let waiting = visit.waiting.len();
            visit.waiting.retain(|_, waiting| waiting.frame != frame);
            let refused = waiting - visit.waiting.len();
            self.refused_actions += refused as u64;
        }
        if let Some(hook_id) = self.triggers.refused(visit_id, frame) {
            self.refuse_trigger(visit_id, hook_id);
        }
    }

    fn refuse_trigger(&self, visit_id: u64, hook_id: u64) {
        if let Some(character) = self.link.character_of(visit_id) {
            let _ = self.events.send(EdgeEvent::TriggerDecided {
                canonical_character_id: character.to_owned(),
                verdict: Verdict::refusal(hook_id),
            });
        }
    }

    /// Lets commands go ahead that nobody decided about in time, unless a rule blocks them by now.
    pub(super) fn release_commands(&mut self, now: Instant) {
        for client in self.clients.values_mut() {
            let Stage::Visiting(visit) = &mut client.stage else {
                continue;
            };
            let rules = &visit.rules;
            visit.waiting.retain(|_, waiting| {
                if waiting.until > now {
                    return true;
                }
                let command = &waiting.command;
                if hooks::blocking(rules, &command.command, &waiting.tags).is_none() {
                    let mut command = command.clone();
                    let (visitors, objects) = (&self.visitors, &self.objects);
                    drop_lost_target(visitors, objects, &visit.space_id, &mut command);
                    let _ = self.events.send(EdgeEvent::CommandAllowed(command));
                }
                false
            });
        }
    }

    pub(super) async fn trigger(
        &mut self,
        character: String,
        name: String,
        data: JsonObject,
        waits: bool,
    ) -> Result<u64, EdgeError> {
        let Some(visit_id) = self.link.visit_of(&character) else {
            return Err(EdgeError::NotVisiting(character));
        };
        let data_json = hooks::json(data).ok_or(EdgeError::TooLong)?;
        let mut hook_id = 0;
        if waits {
            self.last_hook += 1;
            hook_id = self.last_hook;
        }
        let addr = self.client_of(visit_id);
        let visit = addr.and_then(|addr| self.visiting(addr));
        if !visit.is_some_and(|(visit, _)| visit.takes_commands) {
            if waits {
                self.refuse_trigger(visit_id, hook_id);
            }
            return Ok(hook_id);
        }
        let trigger = OriginTrigger {
            hook_id,
            name,
            data_json,
        };
        let trigger = HookFrame::OriginTrigger(trigger);
        let sent = self.link.send(visit_id, trigger).await;
        match sent.filter(|_| waits) {
            Some(frame) => self.triggers.ask(frame, visit_id, hook_id, Instant::now()),
            None if waits => self.refuse_trigger(visit_id, hook_id),
            None => {}
        }
        Ok(hook_id)
    }

    /// Passes on what came of a call. Returns whether somebody waits for it.
    pub(super) async fn answer(&mut self, call_id: u64, answer: Answer) -> bool {
        let Some((visit_id, call_id)) = self.calls.close(call_id) else {
            return false;
        };
        self.link
            .send(visit_id, hooks::reply(call_id, answer))
            .await;
        true
    }

    pub(super) fn hook_frame(&mut self, visit_id: u64, frame: HookFrame) {
        let character = self.link.character_of(visit_id).map(str::to_owned);
        let event = match (frame, character) {
            (HookFrame::OriginRules(rules), _) => return self.take_rules(&rules),
            (_, None) => return,
            (HookFrame::HookVerdict(verdict), Some(character)) => {
                self.decided(visit_id, character, &verdict)
            }
            (HookFrame::OriginCall(mut call), Some(canonical_character_id)) => {
                call.call_id = self.calls.open(visit_id, call.call_id);
                Some(EdgeEvent::OriginCall {
                    canonical_character_id,
                    call,
                })
            }
            (HookFrame::TableLookup(mut lookup), Some(canonical_character_id)) => {
                lookup.call_id = self.calls.open(visit_id, lookup.call_id);
                Some(EdgeEvent::TableLookup {
                    canonical_character_id,
                    lookup,
                })
            }
            // Only an Origin Adapter says these.
            (
                HookFrame::CommandIntent(_)
                | HookFrame::OriginTrigger(_)
                | HookFrame::OriginReply(_),
                _,
            ) => None,
        };
        if let Some(event) = event {
            let _ = self.events.send(event);
        }
    }

    fn take_rules(&mut self, told: &OriginRules) {
        for &recipient in &told.recipient_visit_ids {
            let Some(character) = self.link.character_of(recipient).map(str::to_owned) else {
                continue;
            };
            let addr = self.client_of(recipient);
            if let Some((visit, _)) = addr.and_then(|addr| self.visiting(addr)) {
                visit.rules.clone_from(&told.rules);
            }
            let _ = self.events.send(EdgeEvent::RulesChanged {
                canonical_character_id: character,
                rules: told.rules.clone(),
            });
        }
    }

    fn decided(
        &mut self,
        visit_id: u64,
        canonical_character_id: String,
        verdict: &HookVerdict,
    ) -> Option<EdgeEvent> {
        let addr = self.client_of(visit_id)?;
        let mut verdict = Verdict::from(verdict);
        let (visit, _) = self.visiting(addr)?;
        let Some(waiting) = visit.waiting.remove(&verdict.hook_id) else {
            // A command that went ahead by itself is no trigger, nor is a trigger of another visit.
            let is_trigger = self.triggers.answered(visit_id, verdict.hook_id);
            return is_trigger.then_some(EdgeEvent::TriggerDecided {
                canonical_character_id,
                verdict,
            });
        };
        if !verdict.allowed {
            self.refused_actions += 1;
            return None;
        }
        let mut command = waiting.command;
        if let Some(Value::String(name)) = verdict.data.remove("command") {
            command.command = name;
        }
        if let Some(Value::Object(args)) = verdict.data.remove("args") {
            command.args = args;
        }
        let space_id = self.visitors.get(&visit_id)?.space_id.as_str();
        drop_lost_target(&self.visitors, &self.objects, space_id, &mut command);
        Some(EdgeEvent::CommandAllowed(command))
    }

    // What is shown

    pub(super) fn display_frame(&mut self, frame: &DisplayFrame) {
        let mut known = frame.recipients().iter();
        let space_id = known.find_map(|id| Some(self.visitors.get(id)?.space_id.clone()));
        let Some(space_id) = space_id else {
            return;
        };
        match frame {
            DisplayFrame::AttributesShown(shown) => self.show_attributes(&space_id, shown),
            DisplayFrame::StateShown(shown) => self.show_state(&space_id, shown),
            DisplayFrame::FlyText(text) => self.show_fly_text(&space_id, text),
            DisplayFrame::ActionShown(shown) => self.show_action(&space_id, shown),
        }
    }

    fn show_attributes(&mut self, space_id: &str, shown: &AttributesShown) {
        // An object is kept for everyone, also if some clients are not shown it.
        let recipients = shown.recipient_visit_ids.iter().copied();
        let recipients: Vec<u64> = recipients
            .filter(|visit_id| shown.entity_id == 0 || self.can_see(*visit_id, shown.entity_id))
            .collect();
        let ship = match shown.entity_id {
            // Clients may have yet to be told of the ship, which then comes with its gauges.
            0 => {
                let oids = self.oids.get(shown.visit_id);
                let oids = oids.filter(|_| self.may_fly(space_id, shown.visit_id));
                oids.map(|oids| oids.ship())
            }
            id => {
                let object = self.objects.get(space_id, id).map(|object| object.oid);
                object.filter(|oid| self.ship_ids.get(*oid).is_some())
            }
        };
        let gauges = ship.map_or(Vec::new(), |ship| {
            self.show_gauges(ship, shown, &recipients)
        });
        let bar_of = |attribute: &DisplayAttribute| {
            let mut bars = BARS.iter().filter(|_| shown.visit_id != 0);
            bars.find(|(name, _)| *name == attribute.name)
                .map(|(_, number)| *number)
        };
        let mut changed = Bars::new();
        for attribute in &shown.attributes {
            let Some(number) = bar_of(attribute) else {
                continue;
            };
            // Rounded up, so that who still has some does not seem to have none.
            let whole = |number: f32| number.max(0.0).ceil() as i32;
            let numbers = match attribute.removed {
                true => (FULL_ATTRIBUTE, FULL_ATTRIBUTE),
                false => (whole(attribute.current), whole(attribute.maximum)),
            };
            changed.insert(number, numbers);
        }
        if !changed.is_empty() && self.visitors.contains_key(&shown.visit_id) {
            let bars = self.bars.entry(shown.visit_id).or_default();
            bars.extend(changed.iter().map(|(number, numbers)| (*number, *numbers)));
            // Clients that do not have the creature yet get its bars along with it.
            for &recipient in &recipients {
                if let Some(addr) = self.client_of(recipient) {
                    self.send_bars(addr, shown.visit_id, &changed);
                }
            }
        }

        let others = shown.attributes.iter();
        let others = others.filter(|attribute| {
            !attribute.removed && bar_of(attribute).is_none() && !gauges.contains(&attribute.name)
        });
        let others: Vec<String> = others.map(told).collect();
        if others.is_empty() {
            return;
        }
        let others = others.join(", ");
        if shown.entity_id == 0 {
            if recipients.contains(&shown.visit_id) {
                self.tell_client(shown.visit_id, &[system_message(&others)]);
            }
        } else if let Some(object) = self.objects.get(space_id, shown.entity_id) {
            let text = format!("{} {others}", plain_name(&object.entity.name));
            self.tell_clients(&recipients, &[system_message(text.trim())]);
        }
    }

    /// Sets the bars that a client shows of a visitor, if the visitor exists there.
    pub(super) fn send_bars(&mut self, addr: SocketAddr, subject: u64, bars: &Bars) {
        let (Some((current, maximum)), Some(oids)) =
            (D::attribute_fields(), self.oids.get(subject))
        else {
            return;
        };
        let creature = oids.creature();
        let Some((visit, session)) = self.visiting(addr) else {
            return;
        };
        if visit.visit_id != subject && !visit.shown.contains(&subject) {
            return;
        }
        let changes = visit.bar_changes.entry(subject).or_default();
        for (&number, &(now, most)) in bars {
            // The same number of changes for both fields.
            *changes += 1;
            for (field, value) in [(maximum, most), (current, now)] {
                let delta =
                    DeltasMessage::set_item::<Creo6>(creature, field, *changes, number, &value);
                session.send(&delta.to_message());
            }
        }
    }

    fn show_state(&mut self, space_id: &str, shown: &StateShown) {
        if !shown.active {
            return;
        }
        for &recipient in &shown.recipient_visit_ids {
            let subject = self.seen_by(recipient, space_id, shown.visit_id, shown.entity_id);
            if let Some(oid) = subject {
                self.tell_client(recipient, &effect(&shown.effect, oid));
            }
            if recipient == shown.visit_id && !shown.label.is_empty() {
                self.tell_client(recipient, &[system_message(&shown.label)]);
            }
        }
    }

    fn show_fly_text(&mut self, space_id: &str, text: &FlyText) {
        let name = match text.entity_id {
            0 => {
                let visitor = self.visitors.get(&text.visit_id);
                visitor.map(|visitor| plain_name(&visitor.shell.display_name))
            }
            id => {
                let object = self.objects.get(space_id, id);
                object.map(|object| plain_name(&object.entity.name))
            }
        };
        let name = name.unwrap_or_default();
        for &recipient in &text.recipient_visit_ids {
            let Some(source) = self.seen_by(recipient, space_id, text.visit_id, text.entity_id)
            else {
                continue;
            };
            let bubble = SpatialChatMessage {
                source,
                text: text.text.as_str().into(),
                volume: CHAT_VOLUME,
                source_name: name.as_str().into(),
                ..Default::default()
            };
            let addr = self.client_of(recipient);
            if let Some((visit, session)) = addr.and_then(|addr| self.visiting(addr)) {
                let bubble = ControllerData::SpatialChatReceive(bubble);
                session.send(&controller(visit.creature, bubble));
            }
        }
    }

    fn show_action(&mut self, space_id: &str, shown: &ActionShown) {
        for &recipient in &shown.recipient_visit_ids {
            let (visit_id, entity_id) = (shown.actor_visit_id, shown.actor_entity_id);
            let actor = self.seen_by(recipient, space_id, visit_id, entity_id);
            let (visit_id, entity_id) = (shown.target_visit_id, shown.target_entity_id);
            let target = self.seen_by(recipient, space_id, visit_id, entity_id);
            let has_target = (visit_id, entity_id) != (0, 0);
            let mut messages = Vec::new();
            if let Some(oid) = actor {
                messages.extend(animation(&shown.animation, oid));
                messages.extend(effect(&shown.travel_effect, oid));
            }
            if let Some(oid) = target {
                messages.extend(animation(&shown.reaction, oid));
            }
            if let Some(oid) = if has_target { target } else { actor } {
                messages.extend(effect(&shown.effect, oid));
            }
            self.tell_client(recipient, &messages);
        }
    }

    /// The object id of a visitor or an entity, if the client of the visit `recipient` has it. A
    /// visitor that the client was yet to be told of is created there first. One who flies is the ship.
    fn seen_by(
        &mut self,
        recipient: u64,
        space_id: &str,
        visit_id: u64,
        entity_id: u64,
    ) -> Option<u64> {
        if entity_id != 0 {
            let object = self.objects.get(space_id, entity_id);
            let object = object.filter(|object| self.objects.sees(recipient, object))?;
            return object.looks.is_some().then_some(object.oid);
        }
        let addr = self.client_of(recipient)?;
        self.introduce(addr, visit_id);
        let (visit, _) = self.visiting(addr)?;
        let is_own = visit.visit_id == visit_id;
        let is_there = is_own || visit.shown.contains(&visit_id);
        let flies = is_own && visit.helm.is_some() || visit.ships.contains_key(&visit_id);
        let oids = self.oids.get(visit_id).filter(|_| is_there)?;
        Some(if flies { oids.ship() } else { oids.creature() })
    }
}

fn is_in(visitors: &BTreeMap<u64, KnownVisitor>, space_id: &str, visit_id: u64) -> bool {
    let visitor = visitors.get(&visit_id);
    visitor.is_some_and(|visitor| visitor.space_id == space_id)
}

/// Takes the target from a command that waited if it is no longer in the Shared Space of whoever
/// used the command.
fn drop_lost_target(
    visitors: &BTreeMap<u64, KnownVisitor>,
    objects: &SceneObjects,
    space_id: &str,
    command: &mut AllowedCommand,
) {
    if !is_in(visitors, space_id, command.target_visit_id) {
        command.target_visit_id = 0;
    }
    if objects.get(space_id, command.target_entity_id).is_none() {
        command.target_entity_id = 0;
    }
}

fn animation(action: &str, oid: u64) -> Option<GameMessage> {
    let animate = ControllerData::Animate(action.to_owned());
    // A ship has no limbs to move.
    let moves = !action.is_empty() && !oid::is_ship(oid);
    moves.then(|| controller(oid, animate))
}

/// The message for a client effect file at an object, or none without a file.
fn effect(effect: &str, oid: u64) -> Vec<GameMessage> {
    if effect.is_empty() {
        return Vec::new();
    }
    let effect = PlayClientEffectObjectMessage {
        effect: effect.to_owned(),
        oid,
        ..Default::default()
    };
    vec![effect.to_message()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attribute_without_a_bar_reads_like_a_sentence() {
        let told = |label: &str, current: f32, maximum: f32| {
            super::told(&DisplayAttribute {
                name: "catch_kg".into(),
                current,
                maximum,
                label: label.into(),
                removed: false,
            })
        };
        assert_eq!(told("", 3.0, 500.0), "catch_kg: 3/500");
        assert_eq!(told("Catch in kg", 3.4, 500.0), "Catch in kg: 3.4/500");
        // The sum of 0.1 and 0.2 is a little more than 0.3.
        assert_eq!(told("Heat", 0.1 + 0.2, 0.25), "Heat: 0.3/0.25");
        assert_eq!(told("Heat", -0.001, -1.5), "Heat: 0/-1.5");
        assert_eq!(told("Heat", 100.0, 1000.0), "Heat: 100/1000");
    }
}
