//! What running scripts have set up: handlers, timers and windows.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::Function;

use super::Event;
use crate::host::Host;
use crate::value::Handle;

/// What a registered function is for.
#[derive(Clone, Debug)]
pub(super) enum Kind {
    /// Events by name, in which a `*` stands for what [`is_like`] says.
    Event {
        name: String,
        about: Option<Handle>,
    },
    Decider {
        question: String,
        about: Option<Handle>,
    },
    /// Answers a question if no decider does.
    Definition {
        question: String,
    },
    Timer {
        due: Instant,
        every: Option<Duration>,
    },
    Window {
        visitor: u64,
        window: u32,
        items: Rc<[String]>,
    },
    /// Rules that galaxies apply for as long as this is there.
    Rules {
        id: u64,
        visitor: Option<u64>,
    },
    /// Waits for a visitor's galaxy to answer.
    Request {
        visitor: u64,
        id: u64,
        due: Instant,
    },
    /// Changes what passes between the galaxy `from` and the galaxy `to`, or any if there is none.
    Transform {
        direction: Direction,
        from: Option<String>,
        to: Option<String>,
    },
    /// Waits for what a Runner proposes in a transaction.
    Invocation {
        origin: String,
        tx_id: u64,
        actor: Handle,
        due: Instant,
    },
    Stop,
}

/// What a transform changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Direction {
    /// What a visitor does, before scripts hear of it.
    Input,
    /// What a Runner learns of the space.
    Projection,
    /// What a Runner proposes, before it is applied.
    Effects,
    /// What the clients of a galaxy see.
    Presentation,
}

/// What ran out of time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Due {
    Timer,
    /// A request that nobody has answered.
    Request(u64),
    /// A transaction for which the Runner has proposed nothing.
    Invocation(String, u64),
}

impl Kind {
    /// Tells the space that something it keeps for a script is not needed any more.
    pub fn undo(&self, host: &dyn Host) {
        match self {
            Self::Window {
                visitor, window, ..
            } => host.close_window(*visitor, *window),
            Self::Rules { id, .. } => host.remove_rules(*id),
            Self::Request { id, .. } => host.forget_request(*id),
            Self::Invocation { origin, tx_id, .. } => {
                host.abort(origin, *tx_id, "nobody waits for it any more");
            }
            _ => {}
        }
    }

    fn due(&self) -> Option<Instant> {
        match self {
            Self::Timer { due, .. } | Self::Request { due, .. } | Self::Invocation { due, .. } => {
                Some(*due)
            }
            _ => None,
        }
    }

    pub fn window(&self) -> Option<(u64, u32)> {
        match self {
            Self::Window {
                visitor, window, ..
            } => Some((*visitor, *window)),
            _ => None,
        }
    }

    fn topic(&self) -> Option<Topic> {
        match self {
            Self::Event { name, .. } => Some(Topic::of_events(name)),
            Self::Decider { question, .. } => Some(Topic::Decider(question.clone())),
            Self::Definition { question } => Some(Topic::Definition(question.clone())),
            Self::Transform { direction, .. } => Some(Topic::Transform(*direction)),
            _ => None,
        }
    }

    fn about(&self) -> Option<Handle> {
        match self {
            Self::Event { about, .. } | Self::Decider { about, .. } => *about,
            Self::Window { visitor, .. } | Self::Request { visitor, .. } => {
                Some(Handle::Visitor(*visitor))
            }
            Self::Rules { visitor, .. } => visitor.map(Handle::Visitor),
            Self::Invocation { actor, .. } => Some(*actor),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Topic {
    Event(String),
    /// Events with a name that begins so.
    Prefix(String),
    /// Events with a name that [`is_like`] this one.
    Pattern(String),
    Decider(String),
    Definition(String),
    Transform(Direction),
}

impl Topic {
    fn of_events(name: &str) -> Self {
        let start = name.strip_suffix('*');
        match start {
            _ if start.unwrap_or(name).contains('*') => Self::Pattern(name.to_owned()),
            Some(start) => Self::Prefix(start.to_owned()),
            None => Self::Event(name.to_owned()),
        }
    }
}

/// Whether a name fits a pattern. A `*` at the end of the pattern stands for whatever follows, or
/// for nothing. Any other stands for one or more characters without a `.` or `/`.
fn is_like(name: &str, pattern: &str) -> bool {
    let (pattern, is_open) = match pattern.strip_suffix('*') {
        Some(pattern) => (pattern, true),
        None => (pattern, false),
    };
    let is_within = |found: char| !matches!(found, '.' | '/');
    let (mut in_pattern, mut in_name) = (pattern.chars(), name.chars());
    // What follows the last `*` in the pattern, and what follows in the name if it takes no more.
    // An earlier one never has to take more: it ends at the next `.` or `/` at the latest, so that
    // whatever follows the last one could be found there as well.
    let mut last = None;
    loop {
        let (mut after, mut rest) = (in_pattern.clone(), in_name.clone());
        let (wanted, found) = (after.next(), rest.next());
        if wanted.is_none() && (is_open || found.is_none()) {
            return true;
        }
        if wanted == Some('*') && found.is_some_and(is_within) {
            last = Some((after.clone(), rest.clone()));
            (in_pattern, in_name) = (after, rest);
        } else if wanted.is_some_and(|wanted| wanted != '*') && wanted == found {
            (in_pattern, in_name) = (after, rest);
        } else {
            let Some((after, rest)) = &mut last else {
                return false;
            };
            if !rest.next().is_some_and(is_within) {
                return false;
            }
            (in_pattern, in_name) = (after.clone(), rest.clone());
        }
    }
}

struct Registration {
    vm: usize,
    instance: u64,
    kind: Kind,
    /// Missing for a window whose answer nobody waits for.
    function: Option<Function>,
}

/// Everything set up, in the order in which that happened.
#[derive(Default)]
pub(super) struct Registry {
    next_id: u64,
    all: BTreeMap<u64, Registration>,
    topics: HashMap<Topic, BTreeSet<u64>>,
    /// Those of `topics` that are a [`Topic::Pattern`].
    patterns: BTreeSet<String>,
    instances: HashMap<u64, BTreeSet<u64>>,
    subjects: HashMap<Handle, BTreeSet<u64>>,
    timers: BTreeSet<(Instant, u64)>,
    windows: HashMap<(u64, u32), u64>,
    requests: HashMap<u64, u64>,
    /// By the origin of the Runner and the id of the transaction.
    invocations: HashMap<(String, u64), u64>,
    counts: HashMap<usize, usize>,
}

fn unlink<K: std::hash::Hash + Eq>(index: &mut HashMap<K, BTreeSet<u64>>, key: &K, id: u64) {
    if let Some(ids) = index.get_mut(key) {
        ids.remove(&id);
        if ids.is_empty() {
            index.remove(key);
        }
    }
}

impl Registry {
    pub fn count(&self, vm: usize) -> usize {
        self.counts.get(&vm).copied().unwrap_or(0)
    }

    pub fn add(&mut self, vm: usize, instance: u64, kind: Kind, function: Option<Function>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(topic) = kind.topic() {
            if let Topic::Pattern(pattern) = &topic {
                self.patterns.insert(pattern.clone());
            }
            self.topics.entry(topic).or_default().insert(id);
        }
        if let Some(about) = kind.about() {
            self.subjects.entry(about).or_default().insert(id);
        }
        if let Some(due) = kind.due() {
            self.timers.insert((due, id));
        }
        if let Kind::Request { id: request, .. } = kind {
            self.requests.insert(request, id);
        }
        if let Kind::Invocation { origin, tx_id, .. } = &kind {
            self.invocations.insert((origin.clone(), *tx_id), id);
        }
        if let Some(window) = kind.window() {
            self.windows.insert(window, id);
        }
        self.instances.entry(instance).or_default().insert(id);
        *self.counts.entry(vm).or_default() += 1;
        let registration = Registration {
            vm,
            instance,
            kind,
            function,
        };
        self.all.insert(id, registration);
        id
    }

    pub fn remove(&mut self, id: u64) -> Option<Kind> {
        let registration = self.all.remove(&id)?;
        let kind = registration.kind;
        if let Some(topic) = kind.topic() {
            unlink(&mut self.topics, &topic, id);
            match &topic {
                Topic::Pattern(pattern) if !self.topics.contains_key(&topic) => {
                    self.patterns.remove(pattern);
                }
                _ => {}
            }
        }
        if let Some(about) = kind.about() {
            unlink(&mut self.subjects, &about, id);
        }
        if let Some(due) = kind.due() {
            self.timers.remove(&(due, id));
        }
        if let Kind::Request { id: request, .. } = kind {
            self.requests.remove(&request);
        }
        if let Kind::Invocation { origin, tx_id, .. } = &kind {
            self.invocations.remove(&(origin.clone(), *tx_id));
        }
        if let Some(window) = kind.window() {
            self.windows.remove(&window);
        }
        unlink(&mut self.instances, &registration.instance, id);
        if let Some(count) = self.counts.get_mut(&registration.vm) {
            *count -= 1;
        }
        Some(kind)
    }

    pub fn remove_instance(&mut self, instance: u64) -> Vec<Kind> {
        let ids = self.instances.get(&instance).cloned().unwrap_or_default();
        ids.into_iter().filter_map(|id| self.remove(id)).collect()
    }

    pub fn remove_subject(&mut self, subject: Handle) -> Vec<Kind> {
        let ids = self.subjects.get(&subject).cloned().unwrap_or_default();
        ids.into_iter().filter_map(|id| self.remove(id)).collect()
    }

    pub fn function(&self, id: u64) -> Option<(usize, u64, Function)> {
        let found = self.all.get(&id)?;
        Some((found.vm, found.instance, found.function.clone()?))
    }

    pub fn is_definition(&self, id: u64) -> bool {
        let found = self.all.get(&id);
        found.is_some_and(|found| matches!(found.kind, Kind::Definition { .. }))
    }

    pub fn is_defined(&self, question: &str) -> bool {
        let topic = Topic::Definition(question.to_owned());
        self.topics.contains_key(&topic)
    }

    fn matching(&self, topic: &Topic, event: &Event) -> impl Iterator<Item = u64> + '_ {
        let visitor = event.visitor.map(Handle::Visitor);
        let object = event.object.map(Handle::Object);
        let ids = self.topics.get(topic).into_iter().flatten().copied();
        ids.filter(move |id| {
            let about = self.all.get(id).and_then(|found| found.kind.about());
            about.is_none() || about == visitor || about == object
        })
    }

    /// The handlers of an event, in the order in which they were set up.
    pub fn event_handlers(&self, event: &Event) -> Vec<u64> {
        let name = &event.name;
        let mut ids: Vec<u64> = self.matching(&Topic::Event(name.clone()), event).collect();
        for end in (0..=name.len()).filter(|end| name.is_char_boundary(*end)) {
            ids.extend(self.matching(&Topic::Prefix(name[..end].to_owned()), event));
        }
        for pattern in self
            .patterns
            .iter()
            .filter(|pattern| is_like(name, pattern))
        {
            ids.extend(self.matching(&Topic::Pattern(pattern.clone()), event));
        }
        ids.sort_unstable();
        ids
    }

    /// Those who answer a question: the deciders, by package in the given order, and then whoever
    /// defines it.
    pub fn deciders(&self, question: &Event, packages: &[usize]) -> Vec<u64> {
        let deciders = Topic::Decider(question.name.clone());
        let deciders: Vec<u64> = self.matching(&deciders, question).collect();
        let of_package = |package: &usize| {
            let package = *package;
            let own = move |id: &&u64| self.all.get(id).is_some_and(|found| found.vm == package);
            deciders.iter().filter(own).copied().collect::<Vec<_>>()
        };
        let mut chain: Vec<u64> = packages.iter().flat_map(of_package).collect();
        let definition = Topic::Definition(question.name.clone());
        chain.extend(self.matching(&definition, question));
        chain
    }

    pub fn stop_handlers(&self, instance: u64) -> Vec<Function> {
        let ids = self.instances.get(&instance).into_iter().flatten();
        let found = ids.filter_map(|id| self.all.get(id));
        found
            .filter(|found| matches!(found.kind, Kind::Stop))
            .filter_map(|found| found.function.clone())
            .collect()
    }

    pub fn windows_of(&self, vm: usize, visitor: u64) -> usize {
        let ids = self.subjects.get(&Handle::Visitor(visitor));
        let found = ids.into_iter().flatten().filter_map(|id| self.all.get(id));
        found
            .filter(|found| found.vm == vm && found.kind.window().is_some())
            .count()
    }

    /// The requests of a package that a visitor's galaxy has yet to answer.
    pub fn requests_of(&self, vm: usize, visitor: u64) -> usize {
        let ids = self.subjects.get(&Handle::Visitor(visitor));
        let found = ids.into_iter().flatten().filter_map(|id| self.all.get(id));
        found
            .filter(|found| found.vm == vm && matches!(found.kind, Kind::Request { .. }))
            .count()
    }

    /// The transforms of what comes from a galaxy, each with the only galaxy that it is for, if there is
    /// one. Those of Script Modules come before those of the space's own packages, for which `is_of_space`,
    /// and otherwise by package and in the order in which they were set up.
    pub fn transforms(
        &self,
        wanted: Direction,
        origin: &str,
        is_of_space: impl Fn(usize) -> bool,
    ) -> Vec<(u64, Option<String>)> {
        let ids = self.topics.get(&Topic::Transform(wanted));
        let found = ids.into_iter().flatten().filter_map(|id| {
            let found = self.all.get(id)?;
            let Kind::Transform { from, to, .. } = &found.kind else {
                return None;
            };
            let fits = from.as_deref().is_none_or(|from| from == origin);
            fits.then(|| (is_of_space(found.vm), found.vm, *id, to.clone()))
        });
        let mut found: Vec<_> = found.collect();
        found.sort_unstable();
        let found = found.into_iter();
        found.map(|(_, _, id, to)| (id, to)).collect()
    }

    /// Whether anybody still waits for something to run on the Runner of `origin`.
    pub fn awaits(&self, origin: &str) -> bool {
        self.invocations.keys().any(|(waited, _)| waited == origin)
    }

    /// The transactions of a package about `actor` for which nothing is proposed yet.
    pub fn invocations_of(&self, vm: usize, actor: Handle) -> usize {
        let ids = self.subjects.get(&actor);
        let found = ids.into_iter().flatten().filter_map(|id| self.all.get(id));
        found
            .filter(|found| found.vm == vm && matches!(found.kind, Kind::Invocation { .. }))
            .count()
    }

    /// Ends the wait for a proposal, and returns who waits for it, and whether the proposal came too late.
    /// It did as soon as it was due, also if [`Self::take_due`] has yet to come across it.
    pub fn take_invocation(
        &mut self,
        origin: &str,
        tx_id: u64,
        now: Instant,
    ) -> Option<(usize, u64, Option<Function>, bool)> {
        let id = *self.invocations.get(&(origin.to_owned(), tx_id))?;
        let found = self.all.get(&id)?;
        let is_late = found.kind.due().is_some_and(|due| due <= now);
        let taken = (found.vm, found.instance, found.function.clone(), is_late);
        self.remove(id);
        Some(taken)
    }

    /// Ends a request about this visitor, and returns who waits for its answer.
    pub fn take_request(
        &mut self,
        visitor: u64,
        request: u64,
    ) -> Option<(usize, u64, Option<Function>)> {
        let id = *self.requests.get(&request)?;
        let found = self.all.get(&id)?;
        if found.kind.about() != Some(Handle::Visitor(visitor)) {
            return None;
        }
        let taken = (found.vm, found.instance, found.function.clone());
        self.remove(id);
        Some(taken)
    }

    /// Ends a window, and returns who waits for its answer and the rows that it showed.
    #[allow(clippy::type_complexity)]
    pub fn take_window(
        &mut self,
        window: (u64, u32),
    ) -> Option<(usize, u64, Option<Function>, Rc<[String]>)> {
        let id = *self.windows.get(&window)?;
        let found = self.all.get(&id)?;
        let Kind::Window { items, .. } = &found.kind else {
            return None;
        };
        let taken = (
            found.vm,
            found.instance,
            found.function.clone(),
            items.clone(),
        );
        self.remove(id);
        Some(taken)
    }

    pub fn next_timer(&self) -> Option<Instant> {
        self.timers.first().map(|(due, _)| *due)
    }

    /// The timer or request that is due first, if it is, and its function. Every request comes up, so
    /// that the space can forget it, even if its script does not wait for the answer. A timer that
    /// repeats is set again, to a time after `now`.
    pub fn take_due(&mut self, now: Instant) -> Option<(usize, u64, Option<Function>, Due)> {
        while let Some((time, id)) = self.timers.first().copied().filter(|(due, _)| *due <= now) {
            let found = self.all.get_mut(&id);
            let taken = found
                .as_ref()
                .map(|found| (found.vm, found.instance, found.function.clone()));
            let mut what = Due::Timer;
            match found.map(|found| &mut found.kind) {
                Some(Kind::Timer {
                    due,
                    every: Some(every),
                }) => {
                    let next = time + *every;
                    // Turns that were missed are not made up for.
                    *due = if next > now { next } else { now + *every };
                    self.timers.remove(&(time, id));
                    self.timers.insert((*due, id));
                }
                Some(Kind::Request { id: request, .. }) => {
                    what = Due::Request(*request);
                    self.remove(id);
                }
                Some(Kind::Invocation { origin, tx_id, .. }) => {
                    what = Due::Invocation(origin.clone(), *tx_id);
                    self.remove(id);
                }
                _ => {
                    self.remove(id);
                }
            }
            if let Some((vm, instance, function)) = taken {
                return Some((vm, instance, function, what));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::is_like;

    #[test]
    fn a_star_stays_within_its_part_of_a_name_unless_it_ends_the_pattern() {
        let catch = "restoration.server.script.angling.v1/catch";
        for (name, pattern, expected) in [
            (catch, "*.server.script.angling.*/catch", true),
            (catch, "*.server.script.angling.v*/catch", true),
            (catch, "restoration.*.*.angling.v1/*", true),
            (catch, "*.server.script.*", true),
            (catch, "*/catch", false),
            (catch, "*.angling.*/catch", false),
            (catch, "*.server.script.angling.*/cat", false),
            (catch, "*.server.script.angling.w*/catch", false),
            (catch, "*.server.script.angling.v1*/catch", false),
            // A galaxy's id has no `.` in it, and a community's name has.
            (
                "swg-source.server.script.angling.v12/catch",
                "*.server.script.angling.*/catch",
                true,
            ),
            (
                "community.ada.server.script.angling.v1/catch",
                "*.server.script.angling.*/catch",
                false,
            ),
            (
                "community.ada.server.script.angling.v1/catch",
                "*.*.server.script.angling.*/catch",
                true,
            ),
            // It takes as much as it has to, and never nothing.
            ("a/xbxbc", "a/*bc", true),
            ("a/xbxbcd", "a/*bc", false),
            ("a/bc", "a/*bc", false),
            ("a/xay.xbz", "a/*a*.*b*", true),
            ("a/xay.xb", "a/*a*.*b*", true),
            ("a/xa.xb", "a/*a*.*b*", false),
            ("a.b", "*.b*", true),
            ("a.", "*.*b", false),
            ("", "*a", false),
            // A letter is one character, however many bytes it takes.
            ("ä.b", "*.b", true),
            ("ä.b", "**.b", false),
            ("äö.b", "**.b", true),
            ("ä.b", "ä.*b", false),
            ("a/éxéy", "a/*éy", true),
            ("a/éé", "a/*è", false),
        ] {
            assert_eq!(is_like(name, pattern), expected, "{name} {pattern}");
        }
    }
}
