//! `sg.server.capability.double_hooks.v1` and `sg.shared.capability.gameplay_display.v1` of a
//! Shared Space, and the roles of its visitors.

use std::time::{Duration, Instant};

use serde_json::json;
use sg_collision::classic_cantina_collision;
use sg_modules::{
    resolve, GalaxySupport, ModuleLibrary, Needs, SpaceDefinition, SpaceRequirements,
    SYS_DOUBLE_HOOKS_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SPATIAL_V1,
};
use sg_proto::{
    ActionShown, CharacterShell, ClientSupport, CommandIntent, DisplayFrame, EnterSpaceRequest,
    EnterSpaceResponse, ErrorCode, ErrorResponse, HookFrame, ModuleFrame, OriginCall, OriginReply,
    OriginRule, OriginTrigger, Payload, RuleNumber, StateShown, TableLookup, VisitRole,
};
use sg_space::{
    AttributeChange, Delivery, Now, OriginAnswer, RuleSet, SpaceConfig, SpaceEvent, SpaceManager,
    StubTokenIssuer, Subject, SuiPrompt, VisitTokenClaims, VisitTokenVerifier,
    DEFAULT_SPATIAL_CHAT_RANGE,
};

const ARENA: &str = "arena";
const MECHANICS: &str = "alpha.server.script.mechanics.v1";
const GENERAL: [&str; 3] = [SYS_SPATIAL_V1, SYS_DOUBLE_HOOKS_V1, SYS_GAMEPLAY_DISPLAY_V1];

struct Core {
    manager: SpaceManager,
    now: Now,
}

impl Core {
    /// An arena that uses the mechanics of galaxy `alpha` where it can. Whoever cannot be controlled
    /// watches.
    fn new() -> Self {
        let mut requirements = SpaceRequirements::new(GENERAL, []);
        let takes = [MECHANICS.into(), SYS_DOUBLE_HOOKS_V1.into()];
        requirements.optional = [(MECHANICS.into(), takes.into())].into();
        requirements.spectators = Some([SYS_GAMEPLAY_DISPLAY_V1.into()].into());
        Self::hosting(requirements)
    }

    /// An arena where only the visitors of galaxy `alpha` take part.
    fn of_alpha() -> Self {
        let mut requirements = SpaceRequirements::new(GENERAL, []);
        requirements.requires.insert(MECHANICS.into());
        requirements.spectators = Some([SYS_GAMEPLAY_DISPLAY_V1.into()].into());
        Self::hosting(requirements)
    }

    fn hosting(requirements: SpaceRequirements) -> Self {
        let issuer = StubTokenIssuer::from_seed([7; 32]);
        let verifier = VisitTokenVerifier::new([issuer.verifying_key()]);
        let mut manager = SpaceManager::new(verifier);
        let arena = SpaceConfig {
            space_id: ARENA.into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            scene: classic_cantina_collision().into(),
            max_visitors: 10,
            spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
            requirements,
            moderators: Default::default(),
        };
        manager.host(arena).unwrap();
        let now = Now {
            instant: Instant::now(),
            unix: 1_800_000_000,
        };
        Self { manager, now }
    }

    fn enter(&mut self, galaxy: &str, supports: &[&str]) -> (EnterSpaceResponse, Vec<Delivery>) {
        let character = format!("{galaxy} {:?}", self.manager.occupancy());
        let token = StubTokenIssuer::from_seed([7; 32]).issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.into(),
            canonical_character_id: character.clone(),
            space_id: ARENA.into(),
            issued_at_unix: self.now.unix,
            expires_at_unix: self.now.unix + 60,
            ..Default::default()
        });
        let capabilities = supports.iter().filter(|id| id.contains(".capability."));
        let request = EnterSpaceRequest {
            space_id: ARENA.into(),
            visit_token: token,
            character_shell: Some(CharacterShell {
                canonical_character_id: character,
                origin_galaxy_id: galaxy.into(),
                display_name: galaxy.into(),
                scale: 1.0,
                ..Default::default()
            }),
            client_support: Some(ClientSupport {
                capabilities: capabilities.map(|id| (*id).into()).collect(),
                asset_packs: Vec::new(),
            }),
            ..Default::default()
        };
        let support = GalaxySupport::new(supports.iter().copied(), [""; 0]);
        let now = self.now;
        let mut sent = self.manager.enter_space(galaxy, &support, 1, request, now);
        let Payload::EnterSpaceResp(answer) = sent.remove(0).payload else {
            panic!("the requester is answered first");
        };
        assert_eq!(answer.rejection, None);
        (answer, sent)
    }

    fn visit(&mut self, galaxy: &str, supports: &[&str]) -> u64 {
        self.enter(galaxy, supports).0.visit_id
    }

    fn rules(&mut self, package: &str, rules: Vec<OriginRule>) -> Result<u64, ErrorResponse> {
        let set = RuleSet {
            package: package.into(),
            rules,
            ..Default::default()
        };
        self.manager.add_rules(ARENA, set).map(|(id, _)| id)
    }

    fn hook(
        &mut self,
        galaxy: &str,
        visit_id: u64,
        frame: impl Into<HookFrame>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let frame = ModuleFrame::from(frame.into());
        let manager = &mut self.manager;
        manager.module_frame(galaxy, visit_id, frame)
    }

    fn call(&mut self, visit_id: u64) -> Result<u64, ErrorResponse> {
        let call = OriginCall {
            module_id: "house".into(),
            operation: "attribute.read".into(),
            args_json: "{}".into(),
            ..Default::default()
        };
        let asked = self.manager.call_origin(ARENA, visit_id, call, None);
        asked.map(|(id, _)| id)
    }

    fn health(&mut self, visit_id: u64, current: f32) -> Vec<Delivery> {
        let change = AttributeChange {
            name: "health".into(),
            shown: Some((current, None)),
            label: None,
        };
        let subject = Subject::Visit(visit_id);
        let shown = self.manager.show_attributes(ARENA, subject, vec![change]);
        shown.unwrap()
    }
}

fn hook_frames(deliveries: &[Delivery]) -> Vec<HookFrame> {
    let frames = deliveries
        .iter()
        .filter_map(|delivery| match &delivery.payload {
            Payload::ModuleFrame(frame) => HookFrame::decode(frame),
            _ => None,
        });
    frames.map(Result::unwrap).collect()
}

fn display_frames(deliveries: &[Delivery]) -> Vec<DisplayFrame> {
    let frames = deliveries
        .iter()
        .filter_map(|delivery| match &delivery.payload {
            Payload::ModuleFrame(frame) => DisplayFrame::decode(frame),
            _ => None,
        });
    frames.map(Result::unwrap).collect()
}

fn blocks(command: &str) -> OriginRule {
    OriginRule {
        commands: vec![command.into()],
        block: true,
        ..Default::default()
    }
}

fn command(hook_id: u64, command: &str) -> HookFrame {
    HookFrame::CommandIntent(CommandIntent {
        hook_id,
        command: command.into(),
        args_json: "{}".into(),
        ..Default::default()
    })
}

fn reply(call_id: u64, data_json: &str) -> HookFrame {
    HookFrame::OriginReply(OriginReply {
        call_id,
        ok: true,
        data_json: data_json.into(),
        ..Default::default()
    })
}

/// The id of the only verdict among what was sent, and whether it is a yes.
fn verdict(sent: &[Delivery]) -> (u64, bool) {
    match &hook_frames(sent)[..] {
        [HookFrame::HookVerdict(verdict)] => (verdict.hook_id, verdict.allowed),
        other => panic!("expected a verdict, got {other:?}"),
    }
}

fn trigger(hook_id: u64, name: &str) -> HookFrame {
    HookFrame::OriginTrigger(OriginTrigger {
        hook_id,
        name: name.into(),
        data_json: "{}".into(),
    })
}

/// It is there for everyone, and not a module that this visitor brings.
#[test]
fn a_portable_module_that_the_scene_requires_is_nobodys_optional_one() {
    const KIT: &str = "sg.server.script.kit.v1";
    let mut library = ModuleLibrary::default();
    let kit = Needs::new([SYS_GAMEPLAY_DISPLAY_V1], [""; 0]);
    library.add_portable_module(KIT.into(), kit).unwrap();
    let mut space = SpaceDefinition {
        uses: [KIT.into()].into(),
        uses_optional: [KIT.into()].into(),
        ..Default::default()
    };
    let active = |space: &SpaceDefinition| {
        let requirements = resolve(space, &library).unwrap().requirements;
        let (answer, _) = Core::hosting(requirements).enter("alpha", &GENERAL);
        answer.active_modules
    };
    assert_eq!(active(&space), [""; 0]);
    space.uses.clear();
    assert_eq!(active(&space), [KIT]);
}

#[test]
fn an_answer_to_an_entry_says_what_the_visitor_is_and_has() {
    let mut core = Core::new();
    let (alpha, _) = core.enter("alpha", &[&GENERAL[..], &[MECHANICS]].concat());
    assert_eq!(alpha.role(), VisitRole::Participant);
    assert_eq!(alpha.active_modules, [MECHANICS]);
    assert_eq!(alpha.missing_from_galaxy, None);
    assert!(alpha.takes_commands);

    let (beta, _) = core.enter("beta", &GENERAL);
    assert_eq!(beta.role(), VisitRole::Participant);
    assert_eq!(beta.active_modules, [""; 0]);

    let (gamma, sent) = core.enter("gamma", &[SYS_SPATIAL_V1, SYS_GAMEPLAY_DISPLAY_V1]);
    assert_eq!(gamma.role(), VisitRole::Spectator);
    assert_eq!(gamma.active_modules, [""; 0]);
    assert!(!gamma.takes_commands);
    let missing = gamma.missing_from_galaxy.unwrap().requirements;
    assert_eq!(missing, [SYS_DOUBLE_HOOKS_V1]);
    // Only its servers would need them.
    assert_eq!(gamma.missing_from_client, None);
    // It has no doubles that could be told what not to do.
    assert_eq!(hook_frames(&sent), []);
}

#[test]
fn rules_reach_whom_they_are_for_and_only_when_they_change() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &[&GENERAL[..], &[MECHANICS]].concat());
    let beta = core.visit("beta", &GENERAL);
    let told = |deliveries: &[Delivery]| -> Vec<(Vec<u64>, Vec<String>)> {
        let frames = hook_frames(deliveries).into_iter();
        let rules = frames.map(|frame| match frame {
            HookFrame::OriginRules(told) => {
                let commands = told.rules.into_iter().flat_map(|rule| rule.commands);
                (told.recipient_visit_ids, commands.collect())
            }
            other => panic!("expected rules, got {other:?}"),
        });
        rules.collect()
    };
    let set = |package: &str, command: &str| RuleSet {
        package: package.into(),
        rules: vec![blocks(command)],
        ..Default::default()
    };
    let words = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();

    let (_, sent) = core.manager.add_rules(ARENA, set("house", "fly")).unwrap();
    let everyone = [
        (vec![alpha], words(&["fly"])),
        (vec![beta], words(&["fly"])),
    ];
    assert_eq!(told(&sent), everyone);
    // Those of a module that is bound to a galaxy are for its visitors.
    let bound = RuleSet {
        modules: Some([MECHANICS.into()].into()),
        ..set(MECHANICS, "aim*")
    };
    let (bound, sent) = core.manager.add_rules(ARENA, bound).unwrap();
    assert_eq!(told(&sent), [(vec![alpha], words(&["fly", "aim*"]))]);
    let own = RuleSet {
        visit_id: Some(beta),
        ..set("house", "jump")
    };
    let (_, sent) = core.manager.add_rules(ARENA, own).unwrap();
    assert_eq!(told(&sent), [(vec![beta], words(&["fly", "jump"]))]);
    let sent = core.manager.remove_rules(ARENA, bound).unwrap();
    assert_eq!(told(&sent), [(vec![alpha], words(&["fly"]))]);
    assert_eq!(core.manager.remove_rules(ARENA, bound).unwrap(), []);

    // Whoever enters later has them before anything else happens.
    let (second, sent) = core.enter("beta", &GENERAL);
    assert_eq!(told(&sent), [(vec![second.visit_id], words(&["fly"]))]);
    let watches = [
        SYS_SPATIAL_V1,
        SYS_GAMEPLAY_DISPLAY_V1,
        "sg.shared.capability.unknown.v1",
    ];
    assert_eq!(told(&core.enter("gamma", &watches).1), []);
}

#[test]
fn rules_are_checked_and_limited_for_each_package() {
    let mut core = Core::new();
    let number = |number: f32| OriginRule {
        numbers: vec![RuleNumber {
            name: "speed".into(),
            number,
            replaces: false,
        }],
        ..Default::default()
    };
    let suppresses = |tags: &[&str]| OriginRule {
        suppress: tags.iter().map(|tag| (*tag).into()).collect(),
        ..Default::default()
    };
    for wrong in [
        blocks(""),
        blocks("Head Shot"),
        blocks("a*b"),
        blocks(&"x".repeat(65)),
        number(f32::NAN),
        number(f32::INFINITY),
        suppresses(&[""]),
        suppresses(&["Damage"]),
        suppresses(&["damage", "all damage"]),
        suppresses(&["damage"; 17]),
    ] {
        assert!(
            core.rules("house", vec![wrong.clone()]).is_err(),
            "{wrong:?}"
        );
    }
    core.rules("lenient", vec![suppresses(&["damage", "crowd_control"])])
        .unwrap();
    let many = |count| vec![blocks("fly"); count];
    let id = core.rules("house", many(200)).unwrap();
    assert!(core.rules("house", many(57)).is_err());
    core.rules("house", many(56)).unwrap();
    core.rules("other", many(1)).unwrap();
    core.manager.remove_rules(ARENA, id).unwrap();
    core.rules("house", many(200)).unwrap();
    // Few rules can be long as well.
    let long = |_| blocks(&"x".repeat(64));
    assert!(core.rules("wordy", (0..250).map(long).collect()).is_err());
}

#[test]
fn a_blocked_command_and_one_of_a_spectator_never_get_to_scripts() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &GENERAL);
    core.rules("house", vec![blocks("aim*")]).unwrap();
    core.manager.observe(ARENA).unwrap();
    let asks = |core: &Core, galaxy, visit, frame: HookFrame| {
        let frame = ModuleFrame::from(frame);
        core.manager.hook_question(galaxy, visit, &frame)
    };
    let question = asks(&core, "alpha", alpha, command(1, "slash")).unwrap();
    assert_eq!(question.name, SpaceEvent::VISITOR_COMMAND);
    assert_eq!(question.data["command"], json!("slash"));
    assert_eq!(asks(&core, "alpha", alpha, command(1, "aimedshot")), None);
    // A galaxy that asks all the same gets a no.
    let sent = core.hook("alpha", alpha, command(1, "aimedshot")).unwrap();
    assert_eq!(verdict(&sent), (1, false));
    let sent = core.hook("alpha", alpha, command(2, "slash")).unwrap();
    assert_eq!(verdict(&sent), (2, true));

    // What has already happened is nobody's to decide.
    assert_eq!(asks(&core, "alpha", alpha, trigger(0, "fell")), None);
    assert_eq!(core.hook("alpha", alpha, trigger(0, "fell")).unwrap(), []);
    assert!(core.hook("alpha", alpha, trigger(0, "Not A Name")).is_err());
    assert!(core.hook("alpha", alpha, command(0, "slash")).is_err());

    // One who watches because its galaxy runs nothing for the space.
    let mut core = Core::new();
    let gamma = core.enter("gamma", &[SYS_SPATIAL_V1, SYS_GAMEPLAY_DISPLAY_V1]);
    let gamma = gamma.0.visit_id;
    core.manager.observe(ARENA).unwrap();
    assert_eq!(asks(&core, "gamma", gamma, command(1, "slash")), None);
    let sent = core.hook("gamma", gamma, command(1, "slash")).unwrap();
    assert_eq!(verdict(&sent), (1, false));
    assert!(core.call(gamma).is_err());
    assert_eq!(core.manager.take_events(), []);
}

#[test]
fn a_spectator_whose_galaxy_has_doubles_is_told_to_block_everything() {
    let mut core = Core::of_alpha();
    core.rules("house", vec![blocks("fly")]).unwrap();
    // What spectators of the space need says nothing of doubles.
    let (beta, sent) = core.enter("beta", &GENERAL);
    assert_eq!(beta.role(), VisitRole::Spectator);
    assert!(!beta.takes_commands);
    let everything = OriginRule {
        block: true,
        ..Default::default()
    };
    match &hook_frames(&sent)[..] {
        [HookFrame::OriginRules(told)] => {
            assert_eq!(told.recipient_visit_ids, [beta.visit_id]);
            assert_eq!(told.rules, [everything]);
        }
        other => panic!("expected one rule, got {other:?}"),
    }

    core.manager.observe(ARENA).unwrap();
    for asked in [command(1, "slash"), trigger(1, "fell")] {
        let frame = ModuleFrame::from(asked.clone());
        let question = core.manager.hook_question("beta", beta.visit_id, &frame);
        assert_eq!(question, None);
        let sent = core.hook("beta", beta.visit_id, asked).unwrap();
        assert_eq!(verdict(&sent), (1, false));
    }
    assert_eq!(
        core.hook("beta", beta.visit_id, trigger(0, "fell"))
            .unwrap(),
        []
    );
    assert_eq!(core.manager.take_events(), []);
}

#[test]
fn only_the_galaxy_of_a_visitor_asks_about_its_double() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &GENERAL);
    core.visit("beta", &GENERAL);
    let frame = ModuleFrame::from(command(1, "slash"));
    assert_eq!(core.manager.hook_question("beta", alpha, &frame), None);
    let refused = core.manager.refuse_hook("beta", alpha, &frame).unwrap();
    assert_eq!(refused, []);

    let question = core.manager.hook_question("alpha", alpha, &frame);
    assert_eq!(question.unwrap().name, SpaceEvent::VISITOR_COMMAND);
    let refused = core.manager.refuse_hook("alpha", alpha, &frame).unwrap();
    assert_eq!(refused[0].origin_galaxy_id, "alpha");
    assert_eq!(verdict(&refused), (1, false));
}

#[test]
fn no_galaxy_has_the_first_party_module_of_another() {
    let claims = [&GENERAL[..], &[MECHANICS]].concat();
    let (beta, _) = Core::new().enter("beta", &claims);
    assert_eq!(beta.role(), VisitRole::Participant);
    assert_eq!(beta.active_modules, [""; 0]);

    let mut core = Core::of_alpha();
    assert_eq!(
        core.enter("alpha", &claims).0.role(),
        VisitRole::Participant
    );
    let (beta, _) = core.enter("beta", &claims);
    assert_eq!(beta.role(), VisitRole::Spectator);
    let missing = beta.missing_from_galaxy.unwrap().requirements;
    assert_eq!(missing, [MECHANICS]);
}

#[test]
fn a_visitor_supports_the_portable_module_that_is_there_for_it() {
    const BRIDGE: &str = "community.smith.server.script.bridge.v1";
    let mut requirements = SpaceRequirements::new([SYS_SPATIAL_V1], []);
    requirements.optional = [(BRIDGE.into(), [SYS_DOUBLE_HOOKS_V1.into()].into())].into();
    let mut core = Core::hosting(requirements);
    core.manager.observe(ARENA).unwrap();
    core.visit("alpha", &GENERAL);
    core.visit("gamma", &[SYS_SPATIAL_V1]);
    let events = core.manager.take_events().into_iter();
    let supports: Vec<_> = events
        .map(|(_, event)| event.data["supports"].clone())
        .collect();
    let all = json!([BRIDGE, SYS_DOUBLE_HOOKS_V1, SYS_SPATIAL_V1]);
    assert_eq!(supports, [all, json!([SYS_SPATIAL_V1])]);
}

#[test]
fn only_the_galaxy_that_was_asked_answers_and_only_once() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &GENERAL);
    let beta = core.visit("beta", &GENERAL);
    let id = core.call(alpha).unwrap();
    core.hook("beta", beta, reply(id, "\"forged\"")).unwrap();
    core.hook("alpha", alpha, reply(id + 100, "1")).unwrap();
    assert_eq!(core.manager.take_answers(), []);
    core.hook("alpha", alpha, reply(id, "[1]")).unwrap();
    core.hook("alpha", alpha, reply(id, "[2]")).unwrap();
    let answer = OriginAnswer {
        visit_id: alpha,
        call_id: id,
        result: Ok(json!([1])),
    };
    let expected = [(ARENA.to_owned(), answer)];
    assert_eq!(core.manager.take_answers(), expected);

    // What cannot be read is an error, and what nobody waits for is nothing.
    let mut result = |data: &str| {
        let id = core.call(alpha).unwrap();
        core.hook("alpha", alpha, reply(id, data)).unwrap();
        core.manager.take_answers().remove(0).1.result
    };
    assert!(result("{").is_err());
    assert!(result(&format!("\"{}\"", "x".repeat(17_000))).is_err());
    assert_eq!(result(""), Ok(json!(null)));
    let forgotten = core.call(alpha).unwrap();
    core.manager.forget_call(ARENA, forgotten).unwrap();
    core.hook("alpha", alpha, reply(forgotten, "1")).unwrap();
    assert_eq!(core.manager.take_answers(), []);

    // So is an answer from a visit that is over, for itself and for the next one.
    let last = core.call(alpha).unwrap();
    core.manager.leave_space("alpha", alpha).unwrap();
    let back = core.visit("alpha", &GENERAL);
    assert!(core.hook("alpha", alpha, reply(last, "1")).is_err());
    core.hook("alpha", back, reply(last, "1")).unwrap();
    assert_eq!(core.manager.take_answers(), []);
}

#[test]
fn calls_and_lookups_have_a_limit_and_a_form() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &GENERAL);
    let look_up = |core: &mut Core, table: &str, row: &str| {
        let lookup = TableLookup {
            table: table.into(),
            row: row.into(),
            ..Default::default()
        };
        core.manager.look_up(ARENA, alpha, lookup)
    };
    for (table, row) in [
        ("", "x"),
        ("../secrets.tab", "x"),
        ("a.tab", &"x".repeat(256)),
    ] {
        assert!(look_up(&mut core, table, row).is_err(), "{table} {row}");
    }
    for _ in 0..63 {
        core.call(alpha).unwrap();
    }
    let (id, _) = look_up(&mut core, "datatables/combat.iff", "e11").unwrap();
    assert!(core.call(alpha).is_err());
    core.hook("alpha", alpha, reply(id, "{}")).unwrap();
    core.call(alpha).unwrap();
}

#[test]
fn an_attribute_keeps_its_label_until_it_gets_another() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &GENERAL);
    let show = |core: &mut Core, current: f32, label: Option<&str>| {
        let change = AttributeChange {
            name: "catch_kg".into(),
            shown: Some((current, Some(500.0))),
            label: label.map(str::to_owned),
        };
        let subject = Subject::Visit(alpha);
        core.manager.show_attributes(ARENA, subject, vec![change])
    };
    let label = |sent: &[Delivery]| match &display_frames(sent)[..] {
        [DisplayFrame::AttributesShown(shown), ..] => shown.attributes[0].label.clone(),
        other => panic!("the attribute, not {other:?}"),
    };
    assert_eq!(label(&show(&mut core, 0.0, None).unwrap()), "");
    let sent = show(&mut core, 1.5, Some("Catch in kg")).unwrap();
    assert_eq!(label(&sent), "Catch in kg");
    assert_eq!(label(&show(&mut core, 2.5, None).unwrap()), "Catch in kg");
    assert_eq!(label(&core.enter("beta", &GENERAL).1), "Catch in kg");
    for wrong in ["two\nlines", "\u{7}", &"x".repeat(128)] {
        assert!(show(&mut core, 3.0, Some(wrong)).is_err(), "{wrong:?}");
    }
    let sent = show(&mut core, 3.0, Some(&"é".repeat(127))).unwrap();
    assert_eq!(label(&sent).chars().count(), 127);
    assert_eq!(label(&show(&mut core, 3.0, Some("")).unwrap()), "");
}

#[test]
fn what_is_shown_of_who_has_left_is_told_from_what_is_wrong() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &GENERAL);
    let beta = core.visit("beta", &GENERAL);
    core.manager.leave_space("alpha", alpha).unwrap();
    let (gone, here) = (Subject::Visit(alpha), Subject::Visit(beta));
    let now = core.now;
    let manager = &mut core.manager;
    let codes = |manager: &mut SpaceManager, name: &str, path: &str, color| {
        let attribute = AttributeChange {
            name: name.into(),
            shown: None,
            label: None,
        };
        let state = StateShown {
            name: name.into(),
            effect: path.into(),
            ..Default::default()
        };
        let act = ActionShown {
            effect: path.into(),
            ..Default::default()
        };
        let window = SuiPrompt::MessageBox {
            title: name.into(),
            prompt: String::new(),
            ok_label: "OK".into(),
            cancel_label: String::new(),
        };
        let done = [
            manager.show_attributes(ARENA, gone, vec![attribute]),
            manager.show_state(ARENA, gone, state, now),
            manager.show_fly_text(ARENA, gone, "-1", color, None),
            manager.show_action(ARENA, gone, None, act.clone(), None),
            manager.show_action(ARENA, here, Some(gone), act, None),
            manager
                .open_window(ARENA, alpha, window)
                .map(|(_, sent)| sent),
        ];
        done.map(|done| done.unwrap_err().code())
    };
    let right = codes(manager, "health", "clienteffect/a.cef", 0xFF_0000);
    assert_eq!(right, [ErrorCode::UnknownVisit; 6]);
    let wrong = codes(manager, &"No Name ".repeat(200), "../a.cef", 0x100_0000);
    assert_eq!(wrong, [ErrorCode::UnexpectedPayload; 6]);
    // A reaction of nobody is wrong, whoever is there.
    let reaction = ActionShown {
        reaction: "duck".into(),
        ..Default::default()
    };
    let refused = manager.show_action(ARENA, gone, None, reaction, None);
    assert_eq!(refused.unwrap_err().code(), ErrorCode::UnexpectedPayload);
}

#[test]
fn whoever_enters_later_sees_the_attributes_and_states_that_still_hold() {
    let mut core = Core::new();
    let alpha = core.visit("alpha", &GENERAL);
    core.health(alpha, 10.0);
    let sent = core.health(alpha, 4.0);
    let [DisplayFrame::AttributesShown(shown)] = &display_frames(&sent)[..] else {
        panic!("one frame, not {sent:?}");
    };
    let health = &shown.attributes[0];
    assert_eq!((health.current, health.maximum), (4.0, 10.0));
    let state = |core: &mut Core, name: &str, seconds: f32| {
        let state = StateShown {
            name: name.into(),
            active: true,
            seconds,
            ..Default::default()
        };
        let (subject, now) = (Subject::Visit(alpha), core.now);
        core.manager.show_state(ARENA, subject, state, now)
    };
    state(&mut core, "stunned", 5.0).unwrap();
    state(&mut core, "burning", 60.0).unwrap();
    state(&mut core, "marked", 0.0).unwrap();
    core.now.instant += Duration::from_secs(20);

    let (_, sent) = core.enter("beta", &GENERAL);
    let mut seen = Vec::new();
    for frame in display_frames(&sent) {
        match frame {
            DisplayFrame::AttributesShown(shown) => {
                let health = &shown.attributes[0];
                seen.push((health.name.clone(), health.current));
            }
            DisplayFrame::StateShown(shown) => seen.push((shown.name, shown.seconds)),
            other => panic!("unexpected {other:?}"),
        }
    }
    let expected = [("health", 4.0), ("burning", 40.0), ("marked", 0.0)];
    assert_eq!(
        seen,
        expected.map(|(name, number)| (name.to_owned(), number))
    );

    for number in 0..29 {
        state(&mut core, &format!("state{number}"), 0.0).unwrap();
    }
    state(&mut core, "state29", 0.0).unwrap();
    assert!(state(&mut core, "one.too.many", 0.0).is_err());
    assert!(state(&mut core, "burning", f32::NAN).is_err());
    assert!(state(&mut core, "burning", -1.0).is_err());

    // It is gone with the visitor.
    core.manager.leave_space("alpha", alpha).unwrap();
    assert_eq!(display_frames(&core.enter("beta", &GENERAL).1), []);
}
