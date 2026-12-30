//! Unit tests for events, `sg.shared.capability.scene.v1` and `sg.server.capability.events.v1`.

use std::collections::BTreeSet;
use std::time::Instant;

use serde_json::json;
use sg_collision::classic_cantina_collision;
use sg_modules::{
    AssetPackRequirement, GalaxySupport, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_EVENTS_V1,
    SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1, SYS_SPATIAL_V1,
};
use sg_proto::{
    ActionShown, CharacterShell, ClientSupport, DisplayFrame, EnterSpaceRequest,
    EnterSpaceResponse, ErrorCode, GalaxyEvent, ModuleFrame, Payload, SceneEntity, SceneEntityUsed,
    SceneFrame, ScenePerformance, SpatialChat, StateShown, Transform, VisitRole,
};
use sg_space::{
    Delivery, EntityChange, Now, PackContents, SpaceConfig, SpaceEvent, SpaceManager,
    StubTokenIssuer, Subject, VisitTokenClaims, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
};

const UNIX_NOW: u64 = 1_800_000_000;
const CANTINA: &str = "cantina";
const TEMPLATE: &str = "object/tangible/furniture/shared_lamp.iff";

struct Core {
    manager: SpaceManager,
    now: Now,
}

fn requirements(capabilities: &[&str]) -> SpaceRequirements {
    let capabilities = [SYS_SPATIAL_V1].iter().chain(capabilities).copied();
    let classic = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
    SpaceRequirements::new(capabilities, [classic])
}

impl Core {
    fn with(capabilities: &[&str]) -> Self {
        Self::hosting(requirements(capabilities))
    }

    fn hosting(requirements: SpaceRequirements) -> Self {
        let issuer = StubTokenIssuer::from_seed([9; 32]);
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
        let config = SpaceConfig {
            space_id: CANTINA.into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            scene: classic_cantina_collision().into(),
            max_visitors: 16,
            spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
            requirements,
            moderators: BTreeSet::new(),
        };
        manager.host(config).unwrap();
        manager.observe(CANTINA).unwrap();
        let contents = PackContents {
            files: ["clienteffect/spark.cef", "sound/hum.snd"]
                .map(Into::into)
                .into(),
            ..PackContents::default()
        };
        manager.register_pack(ASSETS_CLASSIC_BASE_V1, contents);
        let now = Now {
            instant: Instant::now(),
            unix: UNIX_NOW,
        };
        Self { manager, now }
    }

    fn enter(&mut self, galaxy: &str, character: &str) -> EnterSpaceResponse {
        self.enter_with(galaxy, character, &[SYS_EVENTS_V1, SYS_SCENE_V1])
    }

    fn enter_with(
        &mut self,
        galaxy: &str,
        character: &str,
        capabilities: &[&str],
    ) -> EnterSpaceResponse {
        self.arrive(galaxy, character, capabilities).0
    }

    /// Enters, and returns what else that brings about.
    fn arrive(
        &mut self,
        galaxy: &str,
        character: &str,
        capabilities: &[&str],
    ) -> (EnterSpaceResponse, Vec<Delivery>) {
        let capabilities = [&[SYS_SPATIAL_V1], capabilities].concat();
        let support = GalaxySupport::new(capabilities.iter().copied(), [ASSETS_CLASSIC_BASE_V1]);
        let token = StubTokenIssuer::from_seed([9; 32]).issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.into(),
            canonical_character_id: character.into(),
            space_id: CANTINA.into(),
            issued_at_unix: UNIX_NOW,
            expires_at_unix: UNIX_NOW + 300,
            ..Default::default()
        });
        let request = EnterSpaceRequest {
            space_id: CANTINA.into(),
            visit_token: token,
            character_shell: Some(CharacterShell {
                canonical_character_id: character.into(),
                origin_galaxy_id: galaxy.into(),
                display_name: character.to_uppercase(),
                scale: 1.0,
                ..Default::default()
            }),
            client_support: Some(ClientSupport {
                capabilities: capabilities.into_iter().map(String::from).collect(),
                asset_packs: vec![sg_proto::AssetPackClaim {
                    pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                    catalog_hash: String::new(),
                }],
            }),
            ..Default::default()
        };
        let mut deliveries = self
            .manager
            .enter_space(galaxy, &support, 10, request, self.now);
        match deliveries.remove(0).payload {
            Payload::EnterSpaceResp(answer) if answer.rejection.is_none() => (answer, deliveries),
            other => panic!("expected an entry, got {other:?}"),
        }
    }

    fn events(&mut self) -> Vec<SpaceEvent> {
        let events = self.manager.take_events().into_iter();
        events
            .map(|(space_id, event)| {
                assert_eq!(space_id, CANTINA);
                event
            })
            .collect()
    }

    fn frame(
        &mut self,
        galaxy: &str,
        visit_id: u64,
        payload: impl Into<Payload>,
    ) -> Result<Vec<Delivery>, ErrorCode> {
        let Payload::ModuleFrame(frame) = payload.into() else {
            panic!("expected a ModuleFrame");
        };
        let sent: Result<_, _> = self.manager.module_frame(galaxy, visit_id, frame);
        sent.map_err(|error| error.code())
    }
}

fn lamp(use_label: &str, z: f32) -> SceneEntity {
    SceneEntity {
        module_id: "lamps".into(),
        template_path: TEMPLATE.into(),
        asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
        name: "a lamp".into(),
        use_label: use_label.into(),
        transform: Some(Transform {
            cell_id: 1,
            z,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Recipients of a scene message, by Origin Galaxy.
fn recipients(deliveries: &[Delivery]) -> Vec<(&str, Vec<u64>)> {
    let deliveries = deliveries.iter();
    deliveries
        .map(|delivery| {
            let Payload::ModuleFrame(frame) = &delivery.payload else {
                panic!("expected a ModuleFrame, got {delivery:?}");
            };
            let frame = SceneFrame::decode(frame).unwrap().unwrap();
            (&*delivery.origin_galaxy_id, frame.recipients().to_vec())
        })
        .collect()
}

#[test]
fn a_space_reports_what_happens_in_it_in_order() {
    let mut core = Core::with(&[SYS_EVENTS_V1]);
    let han = core.enter("resto", "han").visit_id;
    let chat = SpatialChat {
        text: "hello".into(),
        ..Default::default()
    };
    core.manager.spatial_chat("resto", han, chat).unwrap();
    let granted = GalaxyEvent {
        name: "badge.granted".into(),
        data_json: r#"{"badge":"pilot"}"#.into(),
    };
    core.frame("resto", han, granted).unwrap();
    core.manager.leave_space("resto", han).unwrap();
    let events = core.events();
    let seen: Vec<_> = events
        .iter()
        .map(|event| (&*event.name, event.visit_id, json!(event.data)))
        .collect();
    let entered = json!({
        "name": "HAN",
        "galaxy": "resto",
        "character": "han",
        "title": "",
        "role": "participant",
        "supports": [SYS_EVENTS_V1, SYS_SPATIAL_V1],
    });
    assert_eq!(
        seen,
        [
            ("visitor.entered", Some(han), entered),
            ("visitor.said", Some(han), json!({ "text": "hello" })),
            (
                "galaxy/badge.granted",
                Some(han),
                json!({ "badge": "pilot" })
            ),
            ("visitor.left", Some(han), json!({ "reason": "left" })),
        ]
    );
    assert!(core.events().is_empty());
}

#[test]
fn a_galaxy_passes_on_events_with_any_name_but_not_in_any_form() {
    let mut core = Core::with(&[SYS_EVENTS_V1]);
    let han = core.enter("resto", "han").visit_id;
    core.events();
    let long = format!(r#"{{"text":"{}"}}"#, "x".repeat(20_000));
    for (name, data) in [
        ("", "{}"),
        ("Badge", "{}"),
        ("a/b", "{}"),
        ("badge", "[1]"),
        ("badge", "{"),
        ("badge", &long),
    ] {
        let event = GalaxyEvent {
            name: name.into(),
            data_json: data.into(),
        };
        let refused = core.frame("resto", han, event).unwrap_err();
        assert_eq!(refused, ErrorCode::UnexpectedPayload, "{name} {data:.20}");
    }
    // Nor for visitors of others.
    let event = GalaxyEvent {
        name: "badge".into(),
        data_json: String::new(),
    };
    assert!(core.frame("source", han, event).is_err());
    assert!(core.events().is_empty());
}

#[test]
fn entities_are_shown_to_everyone_and_belong_to_who_put_them_there() {
    let mut core = Core::with(&[SYS_SCENE_V1]);
    let han = core.enter("resto", "han").visit_id;
    let greedo = core.enter("source", "greedo").visit_id;
    let (id, shown) = core.manager.show_entity(CANTINA, lamp("", 0.0)).unwrap();
    let everyone = [("resto", vec![han]), ("source", vec![greedo])];
    assert_eq!(recipients(&shown), everyone);

    let place = Transform {
        cell_id: 1,
        z: -2.0,
        ..Default::default()
    };
    let mut move_as = |owner| {
        core.manager
            .move_entity(CANTINA, owner, id, place, None, 1.0)
    };
    assert!(move_as("others").is_err());
    assert_eq!(recipients(&move_as("lamps").unwrap()), everyone);

    // Whoever comes later finds it where it is now.
    let answer = core.enter("source", "bossk");
    assert_eq!(answer.entities.len(), 1);
    assert_eq!(answer.entities[0].transform, Some(place));

    assert!(core.manager.hide_entity(CANTINA, "others", id).is_err());
    let hidden = core.manager.hide_entity(CANTINA, "lamps", id).unwrap();
    assert_eq!(
        recipients(&hidden)[1],
        ("source", vec![greedo, answer.visit_id])
    );
    // She is told that there are none, not just nothing about them.
    let leia = core.enter("resto", "leia");
    assert!(leia.entities.is_empty() && leia.shows_objects);
}

#[test]
fn what_no_client_could_show_is_refused() {
    let mut core = Core::with(&[SYS_SCENE_V1]);
    core.enter("resto", "han");
    let mut refused = |change: fn(&mut SceneEntity)| {
        let mut entity = lamp("", 0.0);
        change(&mut entity);
        core.manager.show_entity(CANTINA, entity).is_err()
    };
    assert!(refused(
        |lamp| lamp.template_path = "../../etc/passwd".into()
    ));
    assert!(refused(
        |lamp| lamp.asset_pack_id = "sg.shared.assets.other.v1".into()
    ));
    assert!(refused(|lamp| lamp.name = "x".repeat(128)));
    assert!(refused(|lamp| lamp.transform.as_mut().unwrap().cell_id = 99));
    assert!(refused(|lamp| lamp.transform.as_mut().unwrap().x = f32::NAN));
    assert!(!refused(|_| {}));

    let nobody = ScenePerformance {
        speech: "boo".into(),
        ..Default::default()
    };
    assert!(core.manager.perform(CANTINA, nobody, None).is_err());

    // A space that does not use `sg.shared.capability.scene.v1` shows nothing at all.
    let mut plain = Core::with(&[]);
    assert!(plain.manager.show_entity(CANTINA, lamp("", 0.0)).is_err());
    assert!(plain.manager.notice(CANTINA, "hello", None).is_err());
}

fn too_far(galaxy: &str, visit_id: u64) -> Delivery {
    Delivery {
        origin_galaxy_id: galaxy.into(),
        visit_id,
        payload: SceneFrame::Notice(sg_proto::SceneNotice {
            recipient_visit_ids: vec![visit_id],
            text: "You are too far away to use that.".into(),
        })
        .into(),
    }
}

#[test]
fn an_entity_can_have_a_range_of_its_own() {
    let mut core = Core::with(&[SYS_SCENE_V1]);
    // Visitors arrive at z = -3.
    let han = core.enter("resto", "han").visit_id;
    let within = |core: &mut Core, z, range| {
        let shown = core
            .manager
            .show_entity_within(CANTINA, lamp("Light", z), range);
        shown.map(|(id, _)| id).map_err(|error| error.message)
    };
    let close = within(&mut core, 0.0, Some(2.5)).unwrap();
    let wide = within(&mut core, 8.0, Some(12.0)).unwrap();
    core.events();
    let use_it = |core: &mut Core, entity_id| {
        let used = SceneFrame::Used(SceneEntityUsed { entity_id });
        let told = core.frame("resto", han, used).unwrap();
        (told, core.events().len())
    };
    assert_eq!(use_it(&mut core, close), (vec![too_far("resto", han)], 0));
    assert_eq!(use_it(&mut core, wide), (vec![], 1));

    let change = |core: &mut Core, id, range| {
        let change = EntityChange {
            use_range: Some(range),
            ..Default::default()
        };
        core.manager.change_entity(CANTINA, "lamps", id, change)
    };
    change(&mut core, close, 3.0).unwrap();
    change(&mut core, wide, 10.9).unwrap();
    core.events();
    assert_eq!(use_it(&mut core, close), (vec![], 1));
    assert_eq!(use_it(&mut core, wide), (vec![too_far("resto", han)], 0));

    for range in [0.0, -1.0, 64.5, f32::NAN, f32::INFINITY] {
        let refused = change(&mut core, close, range).unwrap_err().message;
        let expected = format!("`use_range` is above 0 and at most 64 metres, not {range}");
        assert_eq!(refused, expected);
        assert_eq!(within(&mut core, 0.0, Some(range)), Err(expected));
    }
    assert_eq!(use_it(&mut core, close), (vec![], 1));
}

#[test]
fn only_an_entity_that_is_near_and_has_a_use_can_be_used() {
    let mut core = Core::with(&[SYS_SCENE_V1]);
    // Visitors arrive at z = -3.
    let han = core.enter("resto", "han").visit_id;
    let mut show = |lamp| core.manager.show_entity(CANTINA, lamp).unwrap().0;
    let near = show(lamp("Light", 0.0));
    let far = show(lamp("Light", 8.0));
    let useless = show(lamp("", 0.0));
    core.events();
    for entity_id in [useless, 999, near] {
        let used = SceneFrame::Used(SceneEntityUsed { entity_id });
        assert_eq!(core.frame("resto", han, used), Ok(Vec::new()));
    }
    let used = SceneFrame::Used(SceneEntityUsed { entity_id: far });
    assert_eq!(
        core.frame("resto", han, used),
        Ok(vec![too_far("resto", han)])
    );
    let events = core.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].name, SpaceEvent::OBJECT_USED);
    assert_eq!(events[0].entity_id, Some(near));

    // An adapter cannot pretend that the space shows something.
    let shown = SceneFrame::Notice(sg_proto::SceneNotice {
        recipient_visit_ids: vec![han],
        text: "free drinks".into(),
    });
    assert_eq!(
        core.frame("resto", han, shown),
        Err(ErrorCode::UnexpectedPayload)
    );
    let unknown = ModuleFrame {
        module_id: SYS_SCENE_V1.into(),
        message_type: 99,
        ..Default::default()
    };
    assert!(core.frame("resto", han, unknown).is_err());
}

#[test]
fn scripts_hear_nothing_of_what_spectators_use_or_their_galaxies_pass_on() {
    let both = [SYS_EVENTS_V1, SYS_SCENE_V1];
    // Spectators may well need the same Capabilities, to see what goes on.
    let needed = [&both[..], &["sg.shared.capability.dance.v1"]].concat();
    let mut core = Core::hosting(SpaceRequirements {
        spectators: Some(both.map(Into::into).into()),
        ..requirements(&needed)
    });
    let han = core.enter_with("resto", "han", &needed).visit_id;
    let greedo = core.enter("source", "greedo");
    assert_eq!(greedo.role(), VisitRole::Spectator);
    let (entity_id, _) = core
        .manager
        .show_entity(CANTINA, lamp("Light", 0.0))
        .unwrap();
    core.events();
    let used = SceneFrame::Used(SceneEntityUsed { entity_id });
    let granted = GalaxyEvent {
        name: "badge.granted".into(),
        data_json: String::new(),
    };
    let greedo = greedo.visit_id;
    // Clients offer the use to everyone, so it is no mistake of the galaxy, and nothing comes of
    // it.
    assert_eq!(core.frame("source", greedo, used.clone()), Ok(Vec::new()));
    assert!(core.frame("source", greedo, granted.clone()).is_err());
    assert_eq!(core.events(), []);

    core.frame("resto", han, used).unwrap();
    core.frame("resto", han, granted).unwrap();
    assert_eq!(core.events().len(), 2);
}

#[test]
fn spectators_without_the_scene_are_shown_no_object_and_nothing_about_one() {
    let both = [SYS_SCENE_V1, SYS_GAMEPLAY_DISPLAY_V1];
    let mut core = Core::hosting(SpaceRequirements {
        spectators: Some([SYS_GAMEPLAY_DISPLAY_V1.into()].into()),
        ..requirements(&both)
    });
    let shown = core.manager.show_entity(CANTINA, lamp("Light", 0.0));
    let (entity_id, _) = shown.unwrap();
    let object = Subject::Entity(entity_id);
    let lit = StateShown {
        name: "lit".into(),
        active: true,
        ..Default::default()
    };
    let now = core.now;
    let state = core.manager.show_state(CANTINA, object, lit.clone(), now);
    state.unwrap();

    // The same galaxy has one of each.
    let (han, news) = core.arrive("resto", "han", &both);
    assert_eq!(han.role(), VisitRole::Participant);
    assert_eq!(han.entities.len(), 1);
    assert!(han.shows_objects);
    assert_eq!(shown_to(&news), [vec![han.visit_id]]);
    let (greedo, news) = core.arrive("resto", "greedo", &[SYS_GAMEPLAY_DISPLAY_V1]);
    assert_eq!(greedo.role(), VisitRole::Spectator);
    assert_eq!(greedo.entities, []);
    assert!(!greedo.shows_objects);
    assert_eq!(shown_to(&news), [vec![0; 0]; 0]);

    let (han, greedo) = (han.visit_id, greedo.visit_id);
    let manager = &mut core.manager;
    let there = lamp("", 1.0).transform.unwrap();
    let hit = ActionShown {
        animation: "swing".into(),
        reaction: "flicker".into(),
        effect: "clienteffect/spark.cef".into(),
        ..Default::default()
    };
    let by = |actor, target| (Subject::Visit(actor), Some(Subject::Visit(target)));
    let about_the_object = [
        manager.show_entity(CANTINA, lamp("Light", 1.0)).unwrap().1,
        manager
            .move_entity(CANTINA, "lamps", entity_id, there, None, 1.0)
            .unwrap(),
        manager.show_state(CANTINA, object, lit, now).unwrap(),
        (manager.show_fly_text(CANTINA, object, "bzzt", 0, None)).unwrap(),
        (manager.show_action(CANTINA, object, Some(object), hit.clone(), None)).unwrap(),
        manager.hide_entity(CANTINA, "lamps", entity_id).unwrap(),
    ];
    for deliveries in about_the_object {
        assert_eq!(shown_to(&deliveries), [vec![han]], "{deliveries:?}");
    }

    // What visitors do is for all, as far as each has whom it is done to.
    let (actor, target) = by(han, greedo);
    let shown = manager.show_action(CANTINA, actor, target, hit.clone(), None);
    assert_eq!(shown_to(&shown.unwrap()), [vec![han, greedo]]);
    let (entity_id, _) = manager.show_entity(CANTINA, lamp("", 0.0)).unwrap();
    let target = Some(Subject::Entity(entity_id));
    let shown = manager.show_action(CANTINA, actor, target, hit.clone(), None);
    let shown = shown.unwrap();
    assert_eq!(shown_to(&shown), [vec![han], vec![greedo]]);
    let actions = shown.into_iter().map(|delivery| match delivery.payload {
        Payload::ModuleFrame(frame) => match DisplayFrame::decode(&frame) {
            Some(Ok(DisplayFrame::ActionShown(action))) => action,
            other => panic!("expected an action, got {other:?}"),
        },
        other => panic!("expected an action, got {other:?}"),
    });
    let expected = ActionShown {
        recipient_visit_ids: vec![han],
        actor_visit_id: han,
        target_entity_id: entity_id,
        ..hit
    };
    let only_the_actor = ActionShown {
        recipient_visit_ids: vec![greedo],
        actor_visit_id: han,
        animation: "swing".into(),
        ..Default::default()
    };
    assert_eq!(actions.collect::<Vec<_>>(), [expected, only_the_actor]);
}

/// Whom each frame about the scene or a game is for.
fn shown_to(deliveries: &[Delivery]) -> Vec<Vec<u64>> {
    let frames = deliveries.iter().filter_map(|delivery| {
        let Payload::ModuleFrame(frame) = &delivery.payload else {
            return None;
        };
        let scene = SceneFrame::decode(frame).map(|frame| frame.unwrap().recipients().to_vec());
        scene.or_else(|| Some(DisplayFrame::decode(frame)?.unwrap().recipients().to_vec()))
    });
    frames.collect()
}

#[test]
fn a_galaxy_uses_only_what_the_space_and_its_visitor_have() {
    let granted = GalaxyEvent {
        name: "badge.granted".into(),
        data_json: String::new(),
    };
    let mut plain = Core::with(&[]);
    let han = plain.enter("resto", "han").visit_id;
    plain.events();
    let refused = plain.frame("resto", han, granted.clone());
    assert_eq!(refused, Err(ErrorCode::ModuleNotDeclared));
    assert_eq!(plain.events(), []);

    // Someone else in the space has them.
    let takes = [SYS_EVENTS_V1.into(), SYS_SCENE_V1.into()];
    let mut core = Core::hosting(SpaceRequirements {
        optional: [("sg.server.script.badges.v1".into(), takes.into())].into(),
        ..requirements(&[])
    });
    let han = core.enter("resto", "han").visit_id;
    let greedo = core.enter_with("source", "greedo", &[]).visit_id;
    let lamp = lamp("Light", 0.0);
    let (entity_id, _) = core.manager.show_entity(CANTINA, lamp).unwrap();
    core.events();
    let used = SceneFrame::Used(SceneEntityUsed { entity_id });
    assert!(core.frame("source", greedo, granted.clone()).is_err());
    assert!(core.frame("source", greedo, used).is_err());
    assert_eq!(core.events(), []);
    core.frame("resto", han, granted).unwrap();
    assert_eq!(core.events().len(), 1);
}

#[test]
fn a_performance_of_who_has_left_is_told_from_one_that_is_wrong() {
    let mut core = Core::with(&[SYS_SCENE_V1]);
    let han = core.enter("resto", "han").visit_id;
    core.enter("resto", "leia");
    let (gone, _) = core.manager.show_entity(CANTINA, lamp("", 0.0)).unwrap();
    core.manager.hide_entity(CANTINA, "lamps", gone).unwrap();
    core.manager.leave_space("resto", han).unwrap();
    let dance = |visit_id, entity_id, animation: &str| ScenePerformance {
        visit_id,
        entity_id,
        animation: animation.into(),
        ..Default::default()
    };
    let mut code = |performance| {
        let done = core.manager.perform(CANTINA, performance, None);
        done.unwrap_err().code()
    };
    assert_eq!(code(dance(han, 0, "dance")), ErrorCode::UnknownVisit);
    assert_eq!(code(dance(han, 0, "../x")), ErrorCode::UnexpectedPayload);
    assert_eq!(code(dance(0, gone, "dance")), ErrorCode::UnexpectedPayload);
    let speech = ScenePerformance {
        speech: "hello".into(),
        ..dance(han, 0, "")
    };
    assert_eq!(code(speech), ErrorCode::UnexpectedPayload);
}

#[test]
fn performances_reach_those_nearby_or_those_they_are_for() {
    let mut core = Core::with(&[SYS_SCENE_V1]);
    let han = core.enter("resto", "han").visit_id;
    let leia = core.enter("resto", "leia").visit_id;
    let (id, _) = core.manager.show_entity(CANTINA, lamp("", 0.0)).unwrap();
    let sound = |entity_id| ScenePerformance {
        entity_id,
        sound: "sound/hum.snd".into(),
        ..Default::default()
    };
    let mut play = |audience: Option<&[u64]>| {
        let played = core.manager.perform(CANTINA, sound(id), audience);
        played.unwrap()
    };
    assert_eq!(recipients(&play(None)), [("resto", vec![han, leia])]);
    assert_eq!(recipients(&play(Some(&[leia]))), [("resto", vec![leia])]);
    assert!(play(Some(&[999])).is_empty());
    assert!(core.manager.perform(CANTINA, sound(999), None).is_err());
}
