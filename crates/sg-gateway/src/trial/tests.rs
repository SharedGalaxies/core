//! Scripts in a trial of a village, which act on a real space through the host that a gateway has too.

use sg_modules::{resolve, GalaxySupport, ModuleLibrary, ASSETS_CLASSIC_BASE_V1, SYS_SCENE_V1};
use sg_modules::{SYS_SPATIAL_V1, SYS_WORLD_V1};
use sg_proto::{
    AssetPackClaim, MoveIntent, SceneEntityUsed, SceneFrame, SpatialChat, SuiButton, SuiResponse,
};
use sg_script::Package;
use sg_space::scene::fixture::{village, village_files, HALL, HUT, PACK, SPEEDER, STALL};
use sg_space::scene::{build, SceneDescription};
use sg_space::DEFAULT_SPATIAL_CHAT_RANGE;

use super::*;

const GALAXY: &str = "coronet";
const CHECKED: &str = "sha256:checked";
const SCENE: &str = "local scene = require('sg.shared.capability.scene.v1')";

fn trial_of(description: &SceneDescription, script: &str) -> Result<Trial, HostingError> {
    let built = build(description, &village_files()).unwrap();
    let files = [
        (
            "module.toml",
            "id = 'test'\nattach = [{ script = 'main.luau', to = 'space' }]\n\
             decides = ['visitor.say']",
        ),
        ("main.luau", script),
    ];
    let files = files.map(|(path, text)| (path.to_owned(), text.to_owned()));
    let package = Arc::new(Package::from_files(files.into()).unwrap());
    let mut library = ModuleLibrary::default();
    let mut definition = sg_modules::SpaceDefinition::default();
    for pack in built.asset_packs {
        definition.scene.asset_packs.insert(pack.id.clone());
        library.add_asset_pack(pack).unwrap();
    }
    definition.scene.requires = built.requires;
    definition.scene.requires.insert(SYS_SCENE_V1.into());
    let config = SpaceConfig {
        space_id: "village".into(),
        scene_id: built.scene_id,
        scene: built.scene,
        max_visitors: 8,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: resolve(&definition, &library).unwrap().requirements,
        moderators: Default::default(),
    };
    let program = Program::new(vec![package], &Default::default()).unwrap();
    // Somebody has seen the templates of the village in this version of its pack.
    let contents = PackContents {
        hashes: [CHECKED.into()].into(),
        files: [HUT, HALL, STALL, SPEEDER].map(Into::into).into(),
        ..PackContents::default()
    };
    Trial::begin(
        config,
        [(PACK.into(), contents)].into(),
        SpacePolicy::default(),
        program,
        Limits::default(),
        1,
    )
}

fn enter(trial: &mut Trial, name: &str) -> u64 {
    let ids = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_WORLD_V1];
    let world = trial.scene(|scene| scene.world.clone());
    let world = world.map(|world| world.asset_pack_id);
    let packs = world.into_iter().chain([ASSETS_CLASSIC_BASE_V1.into()]);
    let packs: Vec<String> = packs.collect();
    trial.connect(GALAXY, GalaxySupport::new(ids, packs.iter().cloned()));
    let shell = CharacterShell {
        canonical_character_id: name.into(),
        origin_galaxy_id: GALAXY.into(),
        display_name: name.into(),
        species_template: "object/creature/player/shared_human_male.iff".into(),
        scale: 1.0,
        ..Default::default()
    };
    let claims = packs.into_iter().map(|pack_id| AssetPackClaim {
        pack_id,
        catalog_hash: CHECKED.into(),
    });
    let client = ClientSupport {
        capabilities: ids.map(str::to_owned).into(),
        asset_packs: claims.collect(),
    };
    let entered = trial.enter(shell, client).unwrap();
    assert_eq!(entered.rejection, None);
    entered.visit_id
}

fn logged(trial: &mut Trial) -> Vec<String> {
    let seen = trial.take().into_iter();
    seen.filter_map(|seen| match seen {
        Seen::Logged { message, .. } => Some(message),
        Seen::Sent { .. } => None,
    })
    .collect()
}

fn notices(trial: &mut Trial) -> Vec<String> {
    let seen = trial.take().into_iter();
    seen.filter_map(|seen| match seen {
        Seen::Sent {
            payload: Payload::ModuleFrame(frame),
            ..
        } => match SceneFrame::decode(&frame) {
            Some(Ok(SceneFrame::Notice(notice))) => Some(notice.text),
            _ => None,
        },
        _ => None,
    })
    .collect()
}

#[test]
fn scripts_learn_what_the_scene_is_and_what_is_in_it() {
    let mut description = village();
    description.objects[0].use_range = Some(4.0);
    description.ground.as_mut().unwrap().water = Some(6.0);
    let script = format!(
        "{SCENE}
         scene.spawn{{ template = 'object/tangible/a/shared_b.iff', name = 'mine', use_range = 2,
                       use_label = 'Use', position = {{ x = 1, y = 5, z = 1 }} }}
         for _, object in scene.objects() do
             local at = object:position()
             print(object.key, object.template, object.use_range, at.cell, at.x, at.z)
         end
         local info = scene.info()
         print(info.kind, info.spawn.x, info.spawn.y, info.min.x, info.max.z, info.min.y)
         print(scene.ground(3, 4), scene.water(3, 4), scene.ground(101, 0), scene.water(101, 0))
         print(pcall(scene.spawn, {{ template = 'object/tangible/a/shared_b.iff', use_range = 65,
                                     position = {{ x = 1, y = 5, z = 1 }} }}))
         print(#scene.objects())"
    );
    let mut trial = trial_of(&description, &script).unwrap();
    let mut log = logged(&mut trial);
    let refused = log.remove(5);
    assert!(
        refused.contains("`use_range` is above 0 and at most 64 metres"),
        "{refused}"
    );
    log[..3].sort_unstable();
    assert_eq!(
        log,
        [
            "nil object/tangible/a/shared_b.iff 2 0 1 1",
            "speeder object/static/test/shared_speeder.iff nil 4 2 9",
            "stall object/tangible/test/shared_stall.iff 4 0 12 -6",
            "outdoor 0 5 -100 100 nil",
            "5 6 nil nil",
            "3",
        ]
    );
}

#[test]
fn a_visitor_uses_an_object_within_its_own_range_and_is_told_when_too_far() {
    let mut description = village();
    // The stall is 13.4 m from where visitors arrive.
    description.objects[0].use_range = Some(13.0);
    let script = format!(
        "{SCENE}
         local stall = scene.find('stall')
         stall:on('object.used', function(event)
             scene.tell(event.visitor, 'You browse.')
             scene.change(stall, {{ use_range = 13 }})
         end)
         space.after(60, function() scene.change(stall, {{ use_range = 14 }}) end)"
    );
    let mut trial = trial_of(&description, &script).unwrap();
    let ana = enter(&mut trial, "Ana");
    let browse = |trial: &mut Trial| {
        let used = SceneFrame::Used(SceneEntityUsed { entity_id: 1 });
        trial.send(GALAXY, ana, used).unwrap();
        notices(trial)
    };
    let too_far = ["You are too far away to use that."];
    assert_eq!(browse(&mut trial), too_far);
    trial.wait(Duration::from_secs(59)).unwrap();
    assert_eq!(browse(&mut trial), too_far);
    trial.wait(Duration::from_secs(1)).unwrap();
    assert_eq!(browse(&mut trial), ["You browse."]);
    assert_eq!(browse(&mut trial), too_far);
}

#[test]
fn time_goes_on_only_when_told_and_every_trial_goes_the_same_way() {
    let script = "
        print(space.clock(), math.random(1000000))
        local begun = space.time()
        space.every(600, function() print('timer', math.round(space.time() - begun)) end)
        space.decide('visitor.say', function(event)
            if event.data.text == 'psst' then return false end
        end)
        space.on('visitor.said', function(event)
            event.visitor:open_window{ title = 'You said', prompt = event.data.text,
                                       on_answer = function() print('ok') end }
        end)";
    let run = || {
        let mut trial = trial_of(&village(), script).unwrap();
        let ana = enter(&mut trial, "Ana");
        let say = |trial: &mut Trial, text: &str| {
            let chat = SpatialChat {
                text: text.into(),
                ..Default::default()
            };
            trial.send(GALAXY, ana, chat).unwrap();
        };
        say(&mut trial, "psst");
        say(&mut trial, "hello");
        let seen = trial.take();
        let opened: Vec<_> = seen
            .iter()
            .filter_map(|seen| match seen {
                Seen::Sent {
                    payload: Payload::SuiOpen(window),
                    ..
                } => Some((window.sui_id, window.prompt.clone())),
                _ => None,
            })
            .collect();
        let [(sui_id, prompt)] = &opened[..] else {
            panic!("{opened:?}");
        };
        assert_eq!(prompt, "hello");
        let ok = SuiResponse {
            sui_id: *sui_id,
            button: SuiButton::Ok.into(),
            ..Default::default()
        };
        trial.send(GALAXY, ana, ok).unwrap();
        assert_eq!(trial.elapsed(), Duration::ZERO);
        trial.wait(Duration::from_secs(1300)).unwrap();
        assert_eq!(trial.elapsed(), Duration::from_secs(1300));
        let first = seen.iter().find_map(|seen| match seen {
            Seen::Logged { message, .. } => Some(message.clone()),
            Seen::Sent { .. } => None,
        });
        assert_eq!(logged(&mut trial), ["ok", "timer 600", "timer 1200"]);
        first.unwrap()
    };
    let first = run();
    assert!(first.starts_with("1767268800 "), "{first}");
    assert_eq!(first, run());
}

#[test]
fn a_visitor_takes_time_to_get_anywhere() {
    let mut trial = trial_of(&village(), "").unwrap();
    let ana = enter(&mut trial, "Ana");
    let go = |trial: &mut Trial, client_seq, x| {
        let target = Transform {
            y: 5.0,
            x,
            ..Default::default()
        };
        let intent = MoveIntent {
            client_seq,
            target: Some(target),
            speed: 5.0,
        };
        trial.send(GALAXY, ana, intent).unwrap();
        trial.place(ana).unwrap().x
    };
    assert_eq!(go(&mut trial, 1, -5.0), -5.0);
    assert_eq!(go(&mut trial, 2, -10.0), -5.0);
    trial.wait(Duration::from_secs(1)).unwrap();
    assert_eq!(go(&mut trial, 3, -10.0), -10.0);
}

#[test]
fn a_space_whose_scripts_fail_to_start_has_no_trial() {
    let failed = trial_of(&village(), "error('no water')").err().unwrap();
    assert!(failed.to_string().contains("no water"), "{failed}");
}

#[test]
fn nobody_waits_longer_than_a_timer_can() {
    let mut trial = trial_of(&village(), "").unwrap();
    for seconds in [1e15, 1e17, Trial::LONGEST_WAIT.as_secs_f64() + 1.0] {
        let refused = trial.wait(Duration::from_secs_f64(seconds)).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "nobody can wait longer than 30 days at a time"
        );
    }
    let refused = trial.wait(Duration::MAX);
    assert!(matches!(refused, Err(TrialError::TooLong)), "{refused:?}");
    assert_eq!(trial.elapsed(), Duration::ZERO);
    trial.wait(Trial::LONGEST_WAIT).unwrap();
    trial.wait(Trial::LONGEST_WAIT).unwrap();
    assert_eq!(trial.elapsed(), 2 * Trial::LONGEST_WAIT);
}

#[test]
fn a_wait_ends_even_if_timers_go_off_all_the_time() {
    let mut trial = trial_of(&village(), "space.every(1, function() end)").unwrap();
    trial.wait(Duration::from_secs(3600)).unwrap();
    let refused = trial.wait(Trial::LONGEST_WAIT);
    assert!(matches!(refused, Err(TrialError::Restless)), "{refused:?}");
}
