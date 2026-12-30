//! How scripts and Origin Runners work together: pinned Catalogs, transforms and transactions.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use sg_runner::{
    AgreedEffect, CatalogSnapshot, Effect, Entry, ProposedEffects, ShadowPatch, Snapshot, Subject,
    SymbolRef, MAX_MESSAGE_BYTES,
};

use super::registry::Direction;
use super::{api, Action, Event, Inner, Pending, Replay, StartError, SPACE};
use crate::host::{Host, VisitorInfo};
use crate::program::Program;

/// What a visitor does that goes through the transforms of inputs.
const INPUTS: [&str; 3] = ["visitor.command", "object.used", "visitor.sui_reply"];
/// Most effects of one transaction, and most that one effect can become.
pub(super) const MAX_EFFECTS: usize = 256;
/// Most effects that one transaction can come to in all: those of the proposal, those that apply, what
/// clients see of them and what each Runner is told.
const MAX_OUTPUTS: usize = 2048;
/// Most bytes that all of these take up. So whatever a Runner is told of them fits into one message.
const MAX_OUTPUT_BYTES: usize = MAX_MESSAGE_BYTES - 64 * 1024;
/// Most characters of a label that players read.
const MAX_LABEL_CHARS: usize = 127;
/// What a script hears of a Runner that took too long.
pub(super) const LATE: &str = "the Runner did not answer in time";

fn failed(message: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(message)
}

/// What is left for everything that comes of one transaction. Whatever a script or a Runner hands over is
/// charged as it is read, and stays so: that a transform replaces it gives nothing back.
#[derive(Clone, Copy, Debug)]
pub(super) struct Budget {
    outputs: usize,
    bytes: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            outputs: MAX_OUTPUTS,
            bytes: MAX_OUTPUT_BYTES,
        }
    }
}

impl Budget {
    pub fn charge(&mut self, bytes: usize) -> mlua::Result<()> {
        let left = self
            .outputs
            .checked_sub(1)
            .zip(self.bytes.checked_sub(bytes));
        let Some((outputs, bytes)) = left else {
            return Err(failed(format!(
                "a transaction comes to no more than {MAX_OUTPUTS} effects and {MAX_OUTPUT_BYTES} \
                 bytes, with all that is shown and told of it"
            )));
        };
        *self = Self { outputs, bytes };
        Ok(())
    }

    fn charge_all<'a>(
        &mut self,
        effects: impl IntoIterator<Item = &'a Effect>,
    ) -> mlua::Result<()> {
        let mut effects = effects.into_iter();
        effects.try_for_each(|effect| self.charge(effect.wire_bytes()))
    }
}

/// Something on its way through transforms.
pub(super) enum Item {
    Effect(Effect),
    Intent(Event),
}

impl Item {
    fn effect(self) -> Option<Effect> {
        match self {
            Self::Effect(effect) => Some(effect),
            Self::Intent(_) => None,
        }
    }

    /// What it takes up of a [`Budget`]. What a visitor does never leaves the space.
    pub fn wire_bytes(&self) -> usize {
        match self {
            Self::Effect(effect) => effect.wire_bytes(),
            Self::Intent(_) => 0,
        }
    }
}

/// Whom something passes from and to.
#[derive(Clone, Copy)]
pub(super) struct Way<'a> {
    pub from: &'a str,
    pub to: Option<&'a str>,
    /// The visitor that it has to do with. Only transforms of packages that they bring apply.
    pub about: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Open,
    Committed,
    Aborted,
}

/// A proposal that a script decides about. It exists only until the script returns.
pub(super) struct Transaction {
    pub origin: String,
    pub tx_id: u64,
    pub status: Cell<Status>,
    /// The symbols that the script finds in the proposal, which it can use without having declared them.
    pub handed: Vec<SymbolRef>,
    /// What the proposal has left for all that is still to come of it.
    pub budget: Budget,
}

/// The Catalogs that the space pins. All symbols that the packages say they use have to be there.
pub(super) fn pinned_catalogs(
    program: &Program,
    host: &dyn Host,
) -> Result<BTreeMap<String, Arc<CatalogSnapshot>>, StartError> {
    let unfit = |package: &str, message: String| StartError::Catalog {
        package: package.to_owned(),
        message,
    };
    let catalogs = host.catalogs().map_err(|message| unfit(SPACE, message))?;
    let catalogs = catalogs.into_iter();
    let catalogs: BTreeMap<_, _> = catalogs
        .map(|catalog| (catalog.origin_id.clone(), catalog))
        .collect();
    for package in &program.packages {
        for (origin, symbols) in &package.catalog {
            let Some(catalog) = catalogs.get(origin) else {
                let message = format!("the space pins no Catalog of `{origin}`");
                return Err(unfit(&package.id, message));
            };
            for (kind, name) in symbols {
                let known = catalog.symbol(*kind, name);
                known.map_err(|error| unfit(&package.id, error.to_string()))?;
            }
        }
    }
    Ok(catalogs)
}

pub(super) fn enter(visitor: &VisitorInfo, snapshot: Option<Snapshot>) -> ShadowPatch {
    ShadowPatch::Enter {
        subject: Subject::Visitor(visitor.visit_id),
        name: visitor.name.clone(),
        home: visitor.galaxy.clone(),
        snapshot,
    }
}

pub(super) fn leave(visit_id: u64) -> ShadowPatch {
    ShadowPatch::Leave {
        subject: Subject::Visitor(visit_id),
    }
}

fn visitor_of(effect: &Effect) -> Option<u64> {
    match effect.target() {
        Subject::Visitor(id) => Some(id),
        Subject::Object(_) => None,
    }
}

/// The galaxy that an effect is from: that of its symbol, or else that of the Runner that proposed it.
fn source_of<'a>(effect: &'a Effect, runner: &'a str) -> &'a str {
    effect.symbol().map_or(runner, |symbol| &symbol.origin)
}

/// Whether what a presentation shows is still the same thing, other than how it looks.
fn is_view_of(view: &Effect, effect: &Effect) -> bool {
    let ends = |effect: &Effect| match effect {
        Effect::BuffApplied { seconds, .. } => Some(*seconds),
        _ => None,
    };
    std::mem::discriminant(view) == std::mem::discriminant(effect)
        && view.target() == effect.target()
        && ends(view) == ends(effect)
}

impl Inner {
    pub(super) fn entry(&self, symbol: &SymbolRef) -> mlua::Result<Entry<'_>> {
        let catalog = self.catalogs.get(&symbol.origin);
        let entry = catalog.and_then(|catalog| catalog.get(symbol.kind, &symbol.name));
        entry.ok_or_else(|| mlua::Error::runtime(format!("`{symbol}` is in no pinned Catalog")))
    }

    fn galaxy_of(&self, visit_id: u64) -> Option<String> {
        let state = self.state.borrow();
        let visitor = state.visitors.get(&visit_id);
        visitor.map(|visitor| visitor.galaxy.clone())
    }

    /// Takes something through every transform from one galaxy to another, in order, also if they are the
    /// same. Nothing comes back if transforms drop it on purpose. An error is something else: it leaves
    /// nothing of it, and has been logged for the package that failed.
    ///
    /// The `item` has been charged to `budget`, and so is whatever a transform makes of it.
    ///
    /// A transform can direct an effect at someone else. Which of the later ones apply to it goes by whom it
    /// is about by then, and by the galaxy of that one if effects of a proposal go there.
    fn transform(
        self: &Rc<Self>,
        direction: Direction,
        way: Way<'_>,
        item: Item,
        budget: &mut Budget,
    ) -> mlua::Result<Vec<Item>> {
        let is_of_space = |vm: usize| self.program.packages[vm].is_of_space();
        let ids = {
            let state = self.state.borrow();
            let registry = &state.registry;
            registry.transforms(direction, way.from, is_of_space)
        };
        let mut items = vec![item];
        for (id, only_to) in ids {
            let Some((vm, instance, function)) = self.state.borrow().registry.function(id) else {
                continue;
            };
            let mut changed = Vec::new();
            for item in items {
                let (about, home) = match (direction, &item) {
                    (Direction::Effects, Item::Effect(effect)) => {
                        let about = visitor_of(effect);
                        (about, about.and_then(|visitor| self.galaxy_of(visitor)))
                    }
                    (Direction::Projection, Item::Effect(effect)) => (visitor_of(effect), None),
                    _ => (way.about, None),
                };
                let to = match direction {
                    Direction::Effects => home.as_deref(),
                    _ => way.to,
                };
                let way = Way { about, to, ..way };
                let is_for_it = only_to.is_none() || only_to.as_deref() == to;
                if !is_for_it || !self.reaches(vm, about) {
                    append(&mut changed, vec![item])?;
                    continue;
                }
                if !self.take_step(vm) {
                    let message = "scripts bring about too much at once to transform it";
                    return Err(failed(message));
                }
                let result = self.call(vm, instance, |lua| {
                    api::origin::transform(self, lua, &function, direction, &item, way, budget)
                });
                let result = result.and_then(|result| append(&mut changed, result));
                if let Err(error) = result {
                    self.script_failed(vm, instance, &error);
                    return Err(error);
                }
            }
            items = changed;
        }
        Ok(items)
    }

    fn transform_effect(
        self: &Rc<Self>,
        direction: Direction,
        way: Way<'_>,
        effect: &Effect,
        budget: &mut Budget,
    ) -> mlua::Result<Vec<Effect>> {
        let items = self.transform(direction, way, Item::Effect(effect.clone()), budget)?;
        Ok(items.into_iter().filter_map(Item::effect).collect())
    }

    /// What a visitor does, as scripts are to hear of it. Nothing comes of it if a transform fails.
    pub(super) fn transform_input(self: &Rc<Self>, event: Event) -> Vec<Event> {
        let is_input = INPUTS.contains(&event.name.as_str());
        let Some(visitor) = event.visitor.filter(|_| is_input) else {
            return vec![event];
        };
        let Some(galaxy) = self.galaxy_of(visitor) else {
            return vec![event];
        };
        let way = Way {
            from: &galaxy,
            to: None,
            about: Some(visitor),
        };
        let budget = &mut Budget::default();
        let items = self.transform(Direction::Input, way, Item::Intent(event), budget);
        let items = items.unwrap_or_default().into_iter();
        items
            .filter_map(|item| match item {
                Item::Intent(event) => Some(event),
                Item::Effect(_) => None,
            })
            .collect()
    }

    pub(super) fn proposed(self: &Rc<Self>, origin: &str, proposed: ProposedEffects) {
        let ProposedEffects {
            tx_id,
            effects,
            error,
            next_timer_ms,
            ..
        } = proposed;
        let now = self.host.now();
        let mut state = self.state.borrow_mut();
        let taken = state.registry.take_invocation(origin, tx_id, now);
        drop(state);
        let Some((vm, instance, Some(function), is_late)) = taken else {
            self.host.abort(origin, tx_id, "nobody waits for it");
            return;
        };
        let raw_effects = effects.clone();
        let mut budget = Budget::default();
        let effects = match error {
            _ if is_late => Err(LATE.to_owned()),
            Some(error) => Err(error),
            None => {
                let edited = self.transform_proposal(origin, &effects, &mut budget);
                edited.map_err(|error| error.to_string())
            }
        };
        let effects = match effects {
            Ok(effects) => effects,
            Err(error) => {
                self.host.abort(origin, tx_id, &error);
                let args = (mlua::Value::Nil, error);
                self.call_handler(vm, instance, &function, |_| Ok(args));
                return;
            }
        };
        let transaction = Rc::new(Transaction {
            origin: origin.to_owned(),
            tx_id,
            status: Cell::new(Status::Open),
            handed: effects.iter().filter_map(Effect::symbol).cloned().collect(),
            budget,
        });
        self.call_handler(vm, instance, &function, |lua| {
            api::origin::transaction_table(
                self,
                lua,
                &transaction,
                &raw_effects,
                &effects,
                next_timer_ms,
            )
        });
        if transaction.status.replace(Status::Aborted) == Status::Open {
            self.host
                .abort(origin, tx_id, "the script did not commit it");
        }
    }

    fn transform_proposal(
        self: &Rc<Self>,
        origin: &str,
        effects: &[Effect],
        budget: &mut Budget,
    ) -> mlua::Result<Vec<Effect>> {
        check_count(effects)?;
        budget.charge_all(effects)?;
        let mut edited = Vec::new();
        for effect in effects {
            let about = visitor_of(effect);
            let home = about.and_then(|visitor| self.galaxy_of(visitor));
            let way = Way {
                from: source_of(effect, origin),
                to: home.as_deref(),
                about,
            };
            edited.extend(self.transform_effect(Direction::Effects, way, effect, budget)?);
            check_count(&edited)?;
        }
        Ok(edited)
    }

    /// Applies what a script made of a proposal to the space, and then tells every Runner of it. The
    /// `effects` have been charged to `budget`.
    ///
    /// Everything that can go wrong is tried first: what clients see, whether the space takes it, and
    /// what each Runner is told. The space then applies exactly that or nothing. If any of it fails, nothing
    /// has happened and the transaction is still open. A Runner that misses what has been applied is
    /// [reconciled](Self::reconcile) before it runs anything else.
    pub(super) fn commit(
        self: &Rc<Self>,
        transaction: &Transaction,
        effects: &[Effect],
        budget: &mut Budget,
    ) -> mlua::Result<Vec<Effect>> {
        check_count(effects)?;
        let Transaction { origin, tx_id, .. } = transaction;
        let mut viewers = BTreeMap::new();
        let agreed = effects.iter();
        let agreed = agreed.map(|effect| self.agree(effect, origin, &mut viewers, budget));
        let agreed = agreed.collect::<mlua::Result<Vec<AgreedEffect>>>()?;
        let prepared = self.host.prepare(origin, *tx_id, &agreed);
        let prepared = prepared.map_err(failed)?;
        let runners = self.host.runners();
        let told = self.project_all(&prepared, origin, &runners, budget)?;
        // A transform is a script as well, and could have cancelled it.
        if transaction.status.get() != Status::Open {
            return Err(failed("the transaction is over"));
        }

        let committed = self.host.commit(origin, *tx_id, agreed, &prepared);
        committed.map_err(failed)?;
        transaction.status.set(Status::Committed);
        let mut origin_applied = Vec::new();
        for (runner, effects) in told {
            if runner == *origin {
                origin_applied = effects.clone();
                if let Err(error) = self.host.commit_delta(origin, *tx_id, effects) {
                    // To end the transaction must not let anything that waits run on these shadows.
                    self.lose(origin, &error);
                    self.host.abort(origin, *tx_id, "it missed the commit");
                }
            } else if !effects.is_empty() {
                let patches = effects.into_iter();
                let patches = patches.map(|effect| ShadowPatch::Apply { effect });
                self.sync_runner(&runner, patches.collect());
            }
        }
        Ok(origin_applied)
    }

    /// What each Runner is told of the effects of a transaction. That of `origin` hears of all of them,
    /// and the others only of what lasts.
    fn project_all(
        self: &Rc<Self>,
        effects: &[Effect],
        origin: &str,
        runners: &[String],
        budget: &mut Budget,
    ) -> mlua::Result<Vec<(String, Vec<Effect>)>> {
        let others = runners.iter().map(String::as_str);
        let others = others.filter(|runner| *runner != origin);
        let mut told = Vec::new();
        for runner in [origin].into_iter().chain(others) {
            let mut projected = Vec::new();
            for effect in effects.iter().filter(|e| runner == origin || lasts(e)) {
                let source = source_of(effect, origin);
                projected.extend(self.project(effect, source, runner, budget)?);
                check_count(&projected)?;
            }
            told.push((runner.to_owned(), projected));
        }
        Ok(told)
    }

    /// An effect with what each visitor's client sees of it.
    fn agree(
        self: &Rc<Self>,
        effect: &Effect,
        runner: &str,
        viewers: &mut BTreeMap<u64, Viewer>,
        budget: &mut Budget,
    ) -> mlua::Result<AgreedEffect> {
        let mut agreed = AgreedEffect::from(effect.clone());
        if let Some(Ok(Entry::Buff(buff))) = effect.symbol().map(|symbol| self.entry(symbol)) {
            let label = buff.display_name.as_deref().unwrap_or_default().chars();
            let label = label.filter(|char| !char.is_control());
            agreed.label = label.take(MAX_LABEL_CHARS).collect();
        }
        let is_seen = matches!(
            effect,
            Effect::BuffApplied { .. } | Effect::EffectPlayed { .. } | Effect::FlyText { .. }
        );
        if !is_seen {
            return Ok(agreed);
        }
        if viewers.is_empty() {
            *viewers = self.viewers();
        }
        let source = source_of(effect, runner);
        // Visitors who bring the same see the same.
        let mut known: BTreeMap<&Viewer, Option<Arc<Effect>>> = BTreeMap::new();
        let mut views = BTreeMap::new();
        for (visit_id, viewer) in &*viewers {
            let view = match known.get(viewer) {
                Some(view) => view.clone(),
                None => {
                    let view = self.view(effect, source, *visit_id, &viewer.galaxy, budget)?;
                    let view = view.map(Arc::new);
                    known.insert(viewer, view.clone());
                    view
                }
            };
            views.insert(*visit_id, view);
        }
        agreed.views = Some(views);
        Ok(agreed)
    }

    fn viewers(&self) -> BTreeMap<u64, Viewer> {
        let state = self.state.borrow();
        let visitors = state.visitors.iter();
        let viewers = visitors.map(|(visit_id, visitor)| {
            let viewer = Viewer {
                galaxy: visitor.galaxy.clone(),
                supports: visitor.supports.clone(),
                client: self.host.client_class(*visit_id),
            };
            (*visit_id, viewer)
        });
        viewers.collect()
    }

    /// What the client of a visitor of `galaxy` sees of an effect, if anything. The space still withholds
    /// what the client is not known to have.
    fn view(
        self: &Rc<Self>,
        effect: &Effect,
        source: &str,
        visit_id: u64,
        galaxy: &str,
        budget: &mut Budget,
    ) -> mlua::Result<Option<Effect>> {
        let way = Way {
            from: source,
            to: Some(galaxy),
            about: Some(visit_id),
        };
        budget.charge(effect.wire_bytes())?;
        let views = self.transform_effect(Direction::Presentation, way, effect, budget)?;
        let view = views.into_iter().next();
        if view.as_ref().is_some_and(|view| !is_view_of(view, effect)) {
            return Err(failed(format!(
                "a presentation for `{galaxy}` changes more than how an effect looks"
            )));
        }
        Ok(view)
    }

    /// Shows a visitor who has just come the buffs that others were shown before. One whose presentation
    /// fails stays hidden.
    pub(super) fn present_to(self: &Rc<Self>, visit_id: u64) {
        let Some(galaxy) = self.galaxy_of(visit_id) else {
            return;
        };
        for (runner, effect) in self.host.unpresented(visit_id) {
            let source = source_of(&effect, &runner);
            let budget = &mut Budget::default();
            let view = self.view(&effect, source, visit_id, &galaxy, budget);
            let view = view.map_err(|error| error.to_string());
            let shown = view.and_then(|view| {
                let shown = self.host.present(visit_id, &effect, view.as_ref());
                shown.map_err(|error| error.to_string())
            });
            if let Err(error) = shown {
                let message = format!("a visitor who came later is not shown a buff: {error}");
                self.host.report(SPACE, &message);
            }
        }
    }

    /// An effect as the Runner of `runner` can take it. What it has no counterpart for is left out, which
    /// is reported unless a transform did so. An error means that nobody knows what to tell it.
    fn project(
        self: &Rc<Self>,
        effect: &Effect,
        source: &str,
        runner: &str,
        budget: &mut Budget,
    ) -> mlua::Result<Vec<Effect>> {
        let way = Way {
            from: source,
            to: Some(runner),
            about: visitor_of(effect),
        };
        budget.charge(effect.wire_bytes())?;
        let projected = self.transform_effect(Direction::Projection, way, effect, budget);
        let mut projected = projected?;
        projected.retain(|effect| {
            let foreign = effect.symbol().filter(|symbol| symbol.origin != runner);
            if let Some(symbol) = foreign {
                let message = format!("the Runner of `{runner}` has no counterpart of `{symbol}`");
                self.host.report(SPACE, &message);
            }
            foreign.is_none()
        });
        Ok(projected)
    }

    /// Shows a Runner something on its shadows that nothing it ran has brought about. It is from the
    /// galaxy `from`, or else that of its symbol, or else that of the Runner.
    pub(super) fn project_onto(
        self: &Rc<Self>,
        runner: &str,
        effect: &Effect,
        from: Option<&str>,
    ) -> mlua::Result<bool> {
        self.check_current(runner)?;
        let source = from.unwrap_or_else(|| source_of(effect, runner));
        let projected = self.project(effect, source, runner, &mut Budget::default())?;
        check_count(&projected)?;
        if projected.is_empty() {
            return Ok(false);
        }
        let patches = projected.into_iter();
        let patches = patches
            .map(|effect| ShadowPatch::Apply { effect })
            .collect();
        let synced = self.host.sync_shadow(runner, patches);
        synced.map(|()| true).map_err(|error| {
            self.lose(runner, &error);
            failed(error)
        })
    }

    pub(super) fn sync_runners(&self, patch: &ShadowPatch) {
        for runner in self.host.runners() {
            self.sync_runner(&runner, vec![patch.clone()]);
        }
    }

    /// Changes the shadows of a Runner, unless they are to be told anew anyway.
    fn sync_runner(&self, runner: &str, patches: Vec<ShadowPatch>) {
        if self.state.borrow().stale_runners.contains(runner) {
            return;
        }
        if let Err(error) = self.host.sync_shadow(runner, patches) {
            self.lose(runner, &error);
        }
    }

    /// The shadows of a Runner are not what the space has any more. Nothing that waits runs on them.
    fn lose(&self, runner: &str, why: &dyn std::fmt::Display) {
        self.freeze(runner);
        let mut state = self.state.borrow_mut();
        if state.registry.awaits(runner) {
            // Nobody else may ask for it before what waits has been given up on.
            state.reconcile_when_idle.insert(runner.to_owned());
        }
        drop(state);
        let message = format!(
            "the shadows of the Runner of `{runner}` are behind, and nothing runs there until they are \
             reconciled: {why}"
        );
        self.host.report(SPACE, &message);
    }

    fn freeze(&self, runner: &str) {
        let mut state = self.state.borrow_mut();
        state.stale_runners.insert(runner.to_owned());
        drop(state);
        self.host.freeze_shadow(runner);
    }

    /// Makes sure that the shadows of a Runner are what the space has, before anything uses them.
    pub(super) fn check_current(self: &Rc<Self>, runner: &str) -> mlua::Result<()> {
        if !self.state.borrow().stale_runners.contains(runner) {
            return Ok(());
        }
        let unfit = |why: &dyn std::fmt::Display| {
            failed(format!(
                "the shadows of the Runner of `{runner}` are behind, and cannot be reconciled: {why}"
            ))
        };
        match self.reconcile(runner) {
            Ok(true) => Ok(()),
            Ok(false) => Err(unfit(&"one of its transactions is still open")),
            Err(error) => Err(unfit(&error)),
        }
    }

    /// Reconciles the Runners that have waited for a transaction to end. Returns whether there were any.
    pub(super) fn reconcile_idle(self: &Rc<Self>) -> bool {
        let waiting = self.state.borrow().reconcile_when_idle.clone();
        let idle = waiting.into_iter();
        let idle: Vec<_> = idle.filter(|runner| !self.host.is_busy(runner)).collect();
        for runner in &idle {
            self.state.borrow_mut().reconcile_when_idle.remove(runner);
            if let Err(error) = self.check_current(runner) {
                self.host.report(SPACE, &error.to_string());
            }
        }
        !idle.is_empty()
    }

    /// Lets the Runners go on that have been told anew, as scripts have dealt with `runner.reconciled` and
    /// with all that came of it. If some of that was cut short, scripts may not have put back everything,
    /// so that nothing runs there until they have had [another turn](Self::resume_interrupted). Returns
    /// whether there were any.
    pub(super) fn release_held(&self) -> bool {
        let held = std::mem::take(&mut self.state.borrow_mut().held_runners);
        for (runner, replay) in &held {
            if !replay.is_cut_short.get() {
                self.host.release_shadow(runner);
                continue;
            }
            self.freeze(runner);
            let mut state = self.state.borrow_mut();
            state.interrupted_runners.insert(runner.clone());
            drop(state);
            let message = format!(
                "scripts did not get through with `runner.reconciled` for the Runner of `{runner}`, and \
                 nothing runs there until they do"
            );
            self.host.report(SPACE, &message);
        }
        !held.is_empty()
    }

    /// Has the Runners told anew once more for which scripts did not get through with it the last time. This
    /// comes after what has happened since.
    pub(super) fn resume_interrupted(&self) {
        let mut state = self.state.borrow_mut();
        let interrupted = std::mem::take(&mut state.interrupted_runners);
        state.reconcile_when_idle.extend(interrupted);
    }

    /// Tells a Runner anew what all its shadows are: every visitor as the space has them, with the buffs
    /// that last. Returns whether that is done. As long as a transaction is open there, it is not: what the
    /// space has then would undo what the transaction comes to. So it is looked at once that is over.
    ///
    /// The space does not know what scripts have put there with `space.project`. They repeat it on
    /// `runner.reconciled`, and nothing that waits runs [before](Self::release_held).
    pub(super) fn reconcile(self: &Rc<Self>, runner: &str) -> mlua::Result<bool> {
        // It is behind until this is through, also if it was not before.
        self.freeze(runner);
        let is_busy = self.host.is_busy(runner);
        let mut state = self.state.borrow_mut();
        if is_busy {
            state.reconcile_when_idle.insert(runner.to_owned());
            return Ok(false);
        }
        state.reconcile_when_idle.remove(runner);
        state.interrupted_runners.remove(runner);
        let visitors: Vec<_> = state.visitors.values().cloned().collect();
        drop(state);
        let visitors = visitors.iter();
        let visitors = visitors.map(|visitor| enter(visitor, self.host.snapshot(visitor.visit_id)));
        let mut patches: Vec<ShadowPatch> = visitors.collect();
        for (origin, effect) in self.host.lasting() {
            let source = source_of(&effect, &origin);
            // Each came of a transaction of its own.
            let budget = &mut Budget::default();
            let projected = self.project(&effect, source, runner, budget)?;
            patches.extend(
                projected
                    .into_iter()
                    .map(|effect| ShadowPatch::Apply { effect }),
            );
        }
        self.host.reset_shadow(runner, patches).map_err(failed)?;
        // Whatever was cut short before this has nothing to do with it.
        let replay = Rc::new(Replay {
            parent: self.replay.borrow().clone(),
            ..Replay::default()
        });
        let event = self.pending(Action::Event(Event {
            name: "runner.reconciled".into(),
            visitor: None,
            object: None,
            data: serde_json::json!({ "origin": runner }).into(),
        }));
        let mut state = self.state.borrow_mut();
        state.stale_runners.remove(runner);
        state.held_runners.insert(runner.to_owned(), replay.clone());
        state.pending.push_back(Pending {
            replay: Some(replay),
            ..event
        });
        Ok(true)
    }
}

/// What decides how a visitor sees things.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Viewer {
    galaxy: String,
    supports: BTreeSet<String>,
    client: Vec<String>,
}

/// Adds to what one thing has become, also what a transform left as it was.
fn append(items: &mut Vec<Item>, more: Vec<Item>) -> mlua::Result<()> {
    if items.len() + more.len() > MAX_EFFECTS {
        let message = format!("one thing became more than {MAX_EFFECTS} effects");
        return Err(failed(message));
    }
    items.extend(more);
    Ok(())
}

fn check_count(effects: &[Effect]) -> mlua::Result<()> {
    if effects.len() > MAX_EFFECTS {
        let message = format!("a transaction has up to {MAX_EFFECTS} effects");
        return Err(failed(message));
    }
    Ok(())
}

/// Whether an effect changes someone for longer than a moment.
fn lasts(effect: &Effect) -> bool {
    matches!(
        effect,
        Effect::BuffApplied { .. } | Effect::BuffRemoved { .. } | Effect::AttributeChanged { .. }
    )
}
