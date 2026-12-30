//! What a [`SpaceNotification`] may say (ADR-0009).
//!
//! A notification states that something happened. Its module declares every [`EventKind`] it sends,
//! down to the facts that come with it, and an Origin Galaxy lists the ones it has reviewed. Both
//! keep them in [`EventKinds`]: the Shared Core checks a notification against the module's before it
//! sends one, and an Origin Adapter against its galaxy's before anyone at home sees it. What is not
//! declared does not pass.
//!
//! A fact is a number or one of a few declared words. There is no kind for free text, so a
//! notification has no room for an instruction. Names that ask for something or speak of value
//! cannot be declared at all, and [`SpaceNotification::check`] refuses them without a declaration.
//! The same words are kept out of the names of events, the names of facts and the words of facts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::SpaceNotification;

/// Longest name of an event, longest name of a fact, and longest text of one, in bytes.
pub const MAX_NOTIFICATION_NAME_BYTES: usize = 64;
pub const MAX_NOTIFICATION_FACTS: usize = 16;
/// Longest id of a space, character or module, in bytes.
pub const MAX_NOTIFICATION_ID_BYTES: usize = 256;

/// Items, credits, progress and the ways to move or save them, wherever they occur in a word.
const VALUE: [&str; 38] = [
    "amount",
    "auction",
    "award",
    "balance",
    "bonus",
    "bounty",
    "cash",
    "coin",
    "credit",
    "currency",
    "debit",
    "deduct",
    "deposit",
    "donat",
    "exchang",
    "experience",
    "gift",
    "grant",
    "inventory",
    "item",
    "loot",
    "money",
    "mutat",
    "objvar",
    "payment",
    "payout",
    "persist",
    "price",
    "prize",
    "purchase",
    "redeem",
    "refund",
    "reward",
    "salary",
    "transfer",
    "wager",
    "wallet",
    "withdraw",
];

/// The same for what is too short to look for in the middle of a word.
const VALUE_PREFIXES: [&str; 20] = [
    "bank", "bought", "buy", "earn", "fund", "gave", "give", "paid", "pay", "sale", "sell", "sold",
    "spend", "spent", "stole", "tip", "trade", "trading", "writ", "xp",
];

/// Commands, and the names of value that other words begin with, as whole words and also with an "s"
/// at the end. That something was done can be said: `killed` is a fact and `kill` is not.
const COMMANDS: [&str; 73] = [
    "action",
    "add",
    "adjust",
    "alter",
    "apply",
    "assign",
    "attack",
    "ban",
    "buff",
    "change",
    "claim",
    "clear",
    "clone",
    "collect",
    "consume",
    "cost",
    "craft",
    "create",
    "damage",
    "debuff",
    "delete",
    "despawn",
    "destroy",
    "disable",
    "drop",
    "edit",
    "enable",
    "equip",
    "exec",
    "execute",
    "fee",
    "heal",
    "incapacitate",
    "insert",
    "instruct",
    "instruction",
    "invoke",
    "kick",
    "kill",
    "kneel",
    "learn",
    "modify",
    "prone",
    "remove",
    "repair",
    "replace",
    "request",
    "reset",
    "respawn",
    "restore",
    "resurrect",
    "revive",
    "save",
    "send",
    "set",
    "slay",
    "spawn",
    "stand",
    "steal",
    "store",
    "summon",
    "swap",
    "take",
    "teach",
    "teleport",
    "unequip",
    "unlock",
    "update",
    "upgrade",
    "use",
    "warp",
    "wear",
    "wipe",
];

/// Commands of the game client whose names are several words run together, and the word `command`,
/// wherever they occur in a word. They are the same with something between their words, as in
/// `surrender_skill`. Those that contain one of [`VALUE`] or begin with one of [`VALUE_PREFIXES`],
/// such as `transferitemmisc`, need no entry.
const COMMAND_NAMES: [&str; 19] = [
    "addfriend",
    "citywarp",
    "closecontainer",
    "command",
    "createvendor",
    "deathblow",
    "groupinvite",
    "makecraftedprototype",
    "opencontainer",
    "permissionlistmodify",
    "putinbank",
    "requestcraftingsession",
    "requestwaypointatposition",
    "revivemember",
    "sitserver",
    "socialinternal",
    "spatialchatinternal",
    "surrenderskill",
    "useobject",
];

/// Past participles that do not end in "ed".
const HAPPENED: [&str; 26] = [
    "beaten", "begun", "broken", "caught", "done", "drawn", "driven", "fallen", "flown", "found",
    "gone", "held", "left", "lost", "made", "met", "ridden", "risen", "seen", "shot", "struck",
    "sung", "sunk", "taken", "thrown", "won",
];

/// Why a [`SpaceNotification`] is not passed on, or an [`EventKind`] cannot be declared.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidNotification {
    #[error("`{0}` has to be 1 to {MAX_NOTIFICATION_ID_BYTES} bytes without control characters")]
    Id(&'static str),
    #[error(
        "names and words have to be 1 to {MAX_NOTIFICATION_NAME_BYTES} bytes of a-z, 0-9, `_` and `-`, in parts separated by dots"
    )]
    Name,
    #[error("`{0}` has to end with what happened, as in `round.finished`")]
    NotAnEvent(String),
    #[error(
        "`{0}` names a command, something of value or a change at home, which no notification carries"
    )]
    Prohibited(String),
    #[error("there can be at most {MAX_NOTIFICATION_FACTS} facts")]
    TooManyFacts,
    #[error("the module declares no event `{0}`")]
    UnknownEvent(String),
    #[error("the event is declared twice: `{0}`")]
    DuplicateEvent(String),
    #[error("the fact `{0}` is not as it was declared")]
    Fact(String),
    #[error("the fact `{0}` is missing")]
    MissingFact(String),
}

/// What a fact can be. On the wire it is text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    /// A whole number from 0 up to and including this one, in plain decimal digits.
    Number(u64),
    /// One of these words.
    OneOf(BTreeSet<String>),
}

impl FactKind {
    fn allows(&self, text: &str) -> bool {
        match self {
            Self::Number(largest) => {
                is_number(text) && text.parse().is_ok_and(|number: u64| number <= *largest)
            }
            Self::OneOf(words) => words.contains(text),
        }
    }
}

/// Something that can happen to a visitor, and the facts that a notification of it has. All of them
/// are always there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventKind {
    name: String,
    facts: BTreeMap<String, FactKind>,
}

impl EventKind {
    /// An event such as `round.finished`, without facts so far.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            facts: BTreeMap::new(),
        }
    }

    /// Adds a fact that is a number of at most `largest`.
    pub fn number(mut self, fact: impl Into<String>, largest: u64) -> Self {
        self.facts.insert(fact.into(), FactKind::Number(largest));
        self
    }

    /// Adds a fact that is one of `words`.
    pub fn one_of<W: Into<String>>(
        mut self,
        fact: impl Into<String>,
        words: impl IntoIterator<Item = W>,
    ) -> Self {
        let words = words.into_iter().map(Into::into).collect();
        self.facts.insert(fact.into(), FactKind::OneOf(words));
        self
    }

    /// Whether this can be declared.
    fn check(&self) -> Result<(), InvalidNotification> {
        check_event_name(&self.name)?;
        if self.facts.len() > MAX_NOTIFICATION_FACTS {
            return Err(InvalidNotification::TooManyFacts);
        }
        for (fact, kind) in &self.facts {
            check_word(fact)?;
            if let FactKind::OneOf(words) = kind {
                words.iter().try_for_each(|word| check_word(word))?;
            }
        }
        Ok(())
    }

    /// Checks one fact of a notification of this kind.
    pub fn check_fact(&self, fact: &str, text: &str) -> Result<(), InvalidNotification> {
        if !is_name(fact) {
            return Err(InvalidNotification::Name);
        }
        match self.facts.get(fact) {
            Some(kind) if kind.allows(text) => Ok(()),
            _ => Err(InvalidNotification::Fact(fact.to_owned())),
        }
    }

    /// Checks that no fact is missing.
    pub fn check_complete(
        &self,
        facts: &BTreeMap<String, String>,
    ) -> Result<(), InvalidNotification> {
        match self.facts.keys().find(|fact| !facts.contains_key(*fact)) {
            Some(missing) => Err(InvalidNotification::MissingFact(missing.clone())),
            None => Ok(()),
        }
    }
}

type Declarations = BTreeMap<String, BTreeMap<String, BTreeMap<String, FactKind>>>;

/// Every [`EventKind`] that can be told of, by module. Everything else is refused, so an empty one
/// lets nothing through.
///
/// It can be read from a file, as in this TOML. Whatever cannot be declared is an error there too.
///
/// ```toml
/// ["sg.server.script.duels.v1"."round.finished"]
/// place = { number = 8 }
/// ended_by = { one_of = ["knockout", "time"] }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Declarations")]
pub struct EventKinds {
    by_module: BTreeMap<String, BTreeMap<String, EventKind>>,
}

impl EventKinds {
    /// Sets the events of a module, in place of any it had. An error changes nothing.
    pub fn declare(
        &mut self,
        module_id: impl Into<String>,
        kinds: impl IntoIterator<Item = EventKind>,
    ) -> Result<(), InvalidNotification> {
        let module_id = module_id.into();
        check_notification_id("module_id", &module_id)?;
        let mut declared = BTreeMap::new();
        for kind in kinds {
            kind.check()?;
            if let Some(twice) = declared.insert(kind.name.clone(), kind) {
                return Err(InvalidNotification::DuplicateEvent(twice.name));
            }
        }
        self.by_module.insert(module_id, declared);
        Ok(())
    }

    pub fn find(&self, module_id: &str, name: &str) -> Result<&EventKind, InvalidNotification> {
        check_event_name(name)?;
        let declared = self.by_module.get(module_id);
        declared
            .and_then(|kinds| kinds.get(name))
            .ok_or_else(|| InvalidNotification::UnknownEvent(name.to_owned()))
    }

    /// Whether a notification is what its module declared.
    pub fn check(&self, notification: &SpaceNotification) -> Result<(), InvalidNotification> {
        notification.check()?;
        let kind = self.find(&notification.module_id, &notification.name)?;
        for (fact, text) in &notification.facts {
            kind.check_fact(fact, text)?;
        }
        kind.check_complete(&notification.facts)
    }
}

impl TryFrom<Declarations> for EventKinds {
    type Error = InvalidNotification;

    fn try_from(declarations: Declarations) -> Result<Self, Self::Error> {
        let mut kinds = Self::default();
        for (module_id, events) in declarations {
            let events = events.into_iter();
            kinds.declare(
                module_id,
                events.map(|(name, facts)| EventKind { name, facts }),
            )?;
        }
        Ok(kinds)
    }
}

impl SpaceNotification {
    /// What holds for every notification, whatever its module declares.
    pub fn check(&self) -> Result<(), InvalidNotification> {
        check_notification_id("space_id", &self.space_id)?;
        check_notification_id("canonical_character_id", &self.canonical_character_id)?;
        check_notification_id("module_id", &self.module_id)?;
        check_event_name(&self.name)?;
        if self.facts.len() > MAX_NOTIFICATION_FACTS {
            return Err(InvalidNotification::TooManyFacts);
        }
        for (fact, text) in &self.facts {
            check_word(fact)?;
            check_word(text)?;
        }
        Ok(())
    }
}

/// Checks the id of a space, character or module, which `field` names.
pub fn check_notification_id(field: &'static str, id: &str) -> Result<(), InvalidNotification> {
    let fits = (1..=MAX_NOTIFICATION_ID_BYTES).contains(&id.len());
    if fits && !id.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(InvalidNotification::Id(field))
    }
}

/// An event is over when it is told of, so its name ends with a past participle. A name that ends
/// with anything else may be read as a request.
fn check_event_name(name: &str) -> Result<(), InvalidNotification> {
    check_word(name)?;
    let last = name.rsplit(['.', '_', '-']).next().unwrap_or_default();
    let regular = last.len() > 3 && last.ends_with("ed") && !last.ends_with("eed");
    if regular || HAPPENED.contains(&last) {
        Ok(())
    } else {
        Err(InvalidNotification::NotAnEvent(name.to_owned()))
    }
}

/// Checks the name of an event or a fact, or a word of a fact. None may ask for something or speak
/// of value or of saving something.
fn check_word(name: &str) -> Result<(), InvalidNotification> {
    if !is_name(name) {
        return Err(InvalidNotification::Name);
    }
    let of_value = |word: &str| {
        VALUE.iter().any(|value| word.contains(value))
            || VALUE_PREFIXES.iter().any(|value| word.starts_with(value))
            || word.ends_with("xp")
    };
    let of_command = |word: &str| {
        COMMANDS.contains(&word)
            || word
                .strip_suffix('s')
                .is_some_and(|w| COMMANDS.contains(&w))
    };
    let words: Vec<&str> = name.split(|c: char| !c.is_ascii_lowercase()).collect();
    let names_command = |at: usize| {
        let from_here = words[at..].concat();
        let mut names = COMMAND_NAMES.iter();
        names.any(|name| words[at].contains(name) || from_here.starts_with(name))
    };
    let of_any =
        |(at, word): (usize, &&str)| of_value(word) || of_command(word) || names_command(at);
    if words.iter().enumerate().any(of_any) {
        return Err(InvalidNotification::Prohibited(name.to_owned()));
    }
    Ok(())
}

fn is_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-');
    let is_part = |part: &str| !part.is_empty() && part.bytes().all(plain);
    name.len() <= MAX_NOTIFICATION_NAME_BYTES && name.split('.').all(is_part)
}

/// Whether this is how a number is written, so that there is one way to write it.
fn is_number(text: &str) -> bool {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits && (text == "0" || !text.starts_with('0'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use InvalidNotification::*;

    const DUELS: &str = "sg.server.script.duels.v1";

    fn finished() -> SpaceNotification {
        SpaceNotification {
            space_id: "cantina".into(),
            canonical_character_id: "han".into(),
            module_id: DUELS.into(),
            name: "round.finished".into(),
            occurred_at_unix: 1_800_000_000,
            facts: [
                ("place".into(), "1".into()),
                ("ended_by".into(), "knockout".into()),
            ]
            .into(),
        }
    }

    fn duels() -> EventKinds {
        let finished = EventKind::new("round.finished")
            .number("place", 8)
            .one_of("ended_by", ["knockout", "time"]);
        let mut kinds = EventKinds::default();
        kinds
            .declare(DUELS, [finished, EventKind::new("round.left")])
            .unwrap();
        kinds
    }

    #[test]
    fn a_notification_is_short_and_plain() {
        assert_eq!(finished().check(), Ok(()));

        let refused = |change: fn(&mut SpaceNotification)| {
            let mut notification = finished();
            change(&mut notification);
            let error = notification.check().unwrap_err();
            assert_eq!(duels().check(&notification), Err(error.clone()));
            error
        };
        assert_eq!(refused(|n| n.space_id.clear()), Id("space_id"));
        assert_eq!(refused(|n| n.module_id.push('\n')), Id("module_id"));
        assert_eq!(
            refused(|n| n.canonical_character_id = "x".repeat(257)),
            Id("canonical_character_id")
        );
        assert_eq!(refused(|n| n.name.clear()), Name);
        assert_eq!(refused(|n| n.name = "Round Finished".into()), Name);
        assert_eq!(refused(|n| n.name = "round..finished".into()), Name);
        assert_eq!(refused(|n| n.name = "x".repeat(65)), Name);
        assert_eq!(
            refused(|n| {
                n.facts.insert("two words".into(), "1".into());
            }),
            Name
        );
        assert_eq!(
            refused(|n| n.facts = (0..17).map(|i| (format!("f{i}"), "1".into())).collect()),
            TooManyFacts
        );
        for text in ["", "\u{1b}", "two words", "{\"n\":1}"] {
            let mut notification = finished();
            notification.facts.insert("place".into(), text.into());
            assert_eq!(notification.check(), Err(Name), "{text:?}");
        }
    }

    #[test]
    fn only_what_a_module_declared_passes() {
        let kinds = duels();
        assert_eq!(kinds.check(&finished()), Ok(()));

        let refused = |change: fn(&mut SpaceNotification)| {
            let mut notification = finished();
            change(&mut notification);
            assert_eq!(notification.check(), Ok(()), "well-formed by itself");
            kinds.check(&notification).unwrap_err()
        };
        assert_eq!(
            refused(|n| n.name = "round.started".into()),
            UnknownEvent("round.started".into())
        );
        // An event belongs to the module that declared it.
        assert_eq!(
            refused(|n| n.module_id = "sg.server.script.other.v1".into()),
            UnknownEvent("round.finished".into())
        );
        assert_eq!(
            refused(|n| {
                n.facts.insert("rounds".into(), "3".into());
            }),
            Fact("rounds".into())
        );
        assert_eq!(
            refused(|n| {
                n.facts.remove("ended_by");
            }),
            MissingFact("ended_by".into())
        );
        for (fact, text) in [
            ("place", "9"),
            ("place", "01"),
            ("place", "first"),
            ("place", "99999999999999999999999"),
            ("ended_by", "magic"),
            ("ended_by", "1"),
        ] {
            let mut notification = finished();
            notification.facts.insert(fact.into(), text.into());
            assert_eq!(
                kinds.check(&notification),
                Err(Fact(fact.into())),
                "{fact} {text}"
            );
        }
        assert_eq!(
            EventKinds::default().check(&finished()),
            Err(UnknownEvent("round.finished".into()))
        );
    }

    #[test]
    fn neither_a_command_nor_anything_of_value_can_be_declared_or_passed() {
        let refused = |name: &str, facts: &[(&str, &str)]| {
            let mut kind = EventKind::new(name);
            for (fact, _) in facts {
                kind = kind.number(*fact, u64::MAX);
            }
            let mut kinds = duels();
            let undeclarable = kinds.declare(DUELS, [kind]).unwrap_err();
            assert_eq!(kinds, duels(), "an error changes nothing");
            let facts = facts
                .iter()
                .map(|(fact, text)| ((*fact).into(), (*text).into()));
            let notification = SpaceNotification {
                name: name.into(),
                facts: facts.collect(),
                ..finished()
            };
            assert_eq!(notification.check(), Err(undeclarable.clone()));
            undeclarable
        };

        assert_eq!(
            refused("grant.credits", &[("credits", "5000")]),
            Prohibited("grant.credits".into())
        );
        for name in [
            "credits.granted",
            "item.given",
            "stimpacks.given",
            "objvar.changed",
            "reward.unlocked",
            "home_xp.gained",
            "gainxp.finished",
            "character.written",
            "inventory2.opened",
            "creditsgranted",
            "house.sold",
            "bill.paid",
        ] {
            assert_eq!(refused(name, &[]), Prohibited(name.into()));
        }
        for name in [
            "player.kill",
            "character.teleport",
            "skill.learn",
            "command.executed",
            "kill.confirmed",
            "coin.found",
            "deathblow.landed",
            "death-blow.landed",
            "skill.surrender_skill",
            "add.friend.requested",
        ] {
            assert_eq!(refused(name, &[]), Prohibited(name.into()));
        }
        for name in ["round", "round.finished.now", "round.599", "horse.feed"] {
            assert_eq!(refused(name, &[]), NotAnEvent(name.into()));
        }
        for fact in [
            "credits",
            "xp",
            "item_id",
            "objvar",
            "write",
            "mutate",
            "reward",
            "give_to",
            "amount",
            "bonus-xp",
            "coin",
            "coins",
            "command",
            "commands",
            "action",
            "kill",
            "teleport_to",
            "set-level",
        ] {
            assert_eq!(
                refused("round.finished", &[(fact, "5000")]),
                Prohibited(fact.into())
            );
        }

        // The words of a fact are no way around it.
        for word in ["grant_credits", "player.kill", "kill", "command", "coin"] {
            let words = EventKind::new("round.finished").one_of("ended_by", ["time", word]);
            assert_eq!(
                duels().declare(DUELS, [words]),
                Err(Prohibited(word.into()))
            );
            let mut notification = finished();
            notification.facts.insert("ended_by".into(), word.into());
            assert_eq!(notification.check(), Err(Prohibited(word.into())));
        }
    }

    #[test]
    fn every_prohibited_word_is_so_in_events_facts_and_choices() {
        let words = VALUE.iter().chain(&VALUE_PREFIXES);
        for word in words.chain(&COMMANDS).chain(&COMMAND_NAMES) {
            let prohibited = |name: String, kind: EventKind, notification: SpaceNotification| {
                let expected = Err(Prohibited(name));
                assert_eq!(kind.check(), expected);
                assert_eq!(notification.check(), expected);
            };
            let event = format!("{word}.finished");
            let told = SpaceNotification {
                name: event.clone(),
                ..finished()
            };
            prohibited(event.clone(), EventKind::new(event), told);

            let round = || EventKind::new("round.finished");
            let mut told = finished();
            told.facts.insert((*word).into(), "1".into());
            prohibited((*word).into(), round().number(*word, 8), told);

            let mut told = finished();
            told.facts.insert("ended_by".into(), (*word).into());
            prohibited((*word).into(), round().one_of("ended_by", [*word]), told);
        }
    }

    #[test]
    fn ordinary_events_can_be_declared() {
        for name in [
            "round.finished",
            "race.lap_completed",
            "match.won",
            "visitor.left",
            "starship.destroyed",
            "timer.expired",
            "sector.explored",
            "song.requested",
            "table-3.seated",
            "visitor.killed",
            "skill_check.passed",
            "skill.surrendered",
            "house_object.found",
        ] {
            let kind = EventKind::new(name)
                .number("place", 8)
                .number("lap_ms", u64::MAX);
            assert_eq!(kind.check(), Ok(()), "{name}");
        }
        let twice = [EventKind::new("round.left"), EventKind::new("round.left")];
        assert_eq!(
            duels().declare(DUELS, twice),
            Err(DuplicateEvent("round.left".into()))
        );
    }

    #[test]
    fn declarations_can_be_read_and_are_checked() {
        let read = |json: &str| serde_json::from_str::<EventKinds>(json);
        let declared = read(
            r#"{"sg.server.script.duels.v1": {
                "round.finished": {
                    "place": {"number": 8}, "ended_by": {"one_of": ["knockout", "time"]}
                },
                "round.left": {}
            }}"#,
        );
        assert_eq!(declared.unwrap(), duels());
        for refused in [
            r#"{"sg.server.script.a.v1": {"grant.credits": {"credits": {"number": 5000}}}}"#,
            r#"{"sg.server.script.a.v1": {"round.finished": {"credits": {"number": 5000}}}}"#,
            r#"{"sg.server.script.a.v1": {"round.finished": {"coin": {"number": 5000}}}}"#,
            r#"{"sg.server.script.a.v1": {"round.finished": {"command": {"one_of": ["player.kill"]}}}}"#,
            r#"{"sg.server.script.a.v1": {"round.finished": {"then": {"one_of": ["player.kill"]}}}}"#,
            r#"{"sg.server.script.a.v1": {"round.finished": {"note": {"text": 80}}}}"#,
            r#"{"": {"round.finished": {}}}"#,
        ] {
            assert!(read(refused).is_err(), "{refused}");
        }
    }
}
