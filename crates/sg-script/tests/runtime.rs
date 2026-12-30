//! Scripts, from their files to what they do.

mod support;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::json;
use sg_script::*;
use support::*;

#[test]
fn scripts_run_for_as_long_as_what_they_are_attached_to() {
    let trace = "print('start', script.name, script.target and script.target.name)
                 script.on_stop(function() print('stop', script.name) end)";
    let main = format!(
        "{trace}
        local scene = require('sg.shared.capability.scene.v1')
        local lamp
        space.on('test/lamp', function(event)
            if event.data.on then
                lamp = scene.spawn{{ template = 'lamp.iff', name = 'a lamp', script = 'lamp',
                                     position = {{ x = 1, y = 2, z = 3 }} }}
            else
                scene.remove(lamp)
            end
        end)
        space.on('test/follow', function(event)
            space.attach('follower', event.visitor, {{ speed = 2 }})
        end)"
    );
    let follower = format!("{trace} print(script.args.speed)");
    let lamp = format!("{trace} print(script.target:position().z)");
    let (runtime, host) = start(vec![package(&[
        (
            "module.toml",
            "id = 'test'
             [[attach]]
             script = 'main.luau'
             to = 'space'
             [[attach]]
             script = 'greeter.luau'
             to = 'visitors'",
        ),
        ("main.luau", &main),
        ("greeter.luau", trace),
        ("follower.luau", &follower),
        ("lamp.luau", &lamp),
    ])]);
    assert_eq!(host.take_log(), ["test: start main.luau nil"]);

    enter(&runtime, 1, "Ana");
    enter(&runtime, 2, "Bo");
    runtime.event(event("test/follow", Some(1), json!({})));
    assert_eq!(
        host.take_log(),
        [
            "test: start greeter.luau Ana",
            "test: start greeter.luau Bo",
            "test: start follower.luau Ana",
            "test: 2",
        ]
    );
    runtime.event(event("test/lamp", None, json!({ "on": true })));
    assert_eq!(host.objects.borrow().len(), 1);
    assert_eq!(host.take_log(), ["test: start lamp.luau a lamp", "test: 3"]);
    runtime.event(event("test/lamp", None, json!({ "on": false })));
    assert_eq!(host.objects.borrow().len(), 0);
    assert_eq!(host.take_log(), ["test: stop lamp.luau"]);

    runtime.visitor_left(1, Value::Nil);
    assert_eq!(
        host.take_log(),
        ["test: stop greeter.luau", "test: stop follower.luau"]
    );
    runtime.event(event("test/lamp", None, json!({ "on": true })));
    host.take_log();
    runtime.stop();
    let mut stopped = host.take_log();
    stopped.sort();
    assert_eq!(
        stopped,
        [
            "test: stop greeter.luau",
            "test: stop lamp.luau",
            "test: stop main.luau"
        ]
    );
    assert!(host.objects.borrow().is_empty());
}

#[test]
fn what_a_script_set_up_ends_with_it() {
    let (runtime, host) = start(vec![package(&[
        (
            "module.toml",
            "id = 'test'\nattach = [{ script = 'per_visitor.luau', to = 'visitors' }]",
        ),
        (
            "per_visitor.luau",
            "local scene = require('sg.shared.capability.scene.v1')
             scene.spawn{ template = 'pet.iff', position = { x = 0, y = 0, z = 0 } }
             script.target:open_window{ title = 'Hello' }
             space.on('*', function(event) print(script.target.name, 'hears', event.name) end)
             space.every(1, function() print('tick') end)",
        ),
    ])]);
    enter(&runtime, 1, "Ana");
    enter(&runtime, 2, "Bo");
    assert_eq!(host.objects.borrow().len(), 2);
    runtime.visitor_left(1, Value::Nil);
    host.take_log();
    runtime.event(event("something", None, json!(null)));
    assert_eq!(host.take_log(), ["test: Bo hears something"]);
    assert_eq!(host.objects.borrow().len(), 1);
    runtime.visitor_left(2, Value::Nil);
    assert_eq!(runtime.next_timer(), None);
    assert!(host.objects.borrow().is_empty());
}

#[test]
fn a_package_holds_libraries_data_and_text_and_imports_others() {
    let prices = "item\tprice\ns\ti\nrobe\t100\nvest\t7\n";
    let shop = package(&[
        (
            "module.toml",
            "id = 'sg.server.script.shop.v1'\nattach = [{ script = 'main.luau', to = 'space' }]",
        ),
        (
            "main.luau",
            "local stock = require('./lib/stock')
             local dice = require('sg.server.script.dice.v1')
             print(stock.price('vest'), dice.roll(6), require('./texts/hello.txt'))
             print(require('./settings.json').open[2], require('./settings.json').title)
             print(pcall(function() require('./settings.json').title = 'mine' end))
             print(dice.count(), require('sg.server.script.dice.v1').count())",
        ),
        (
            "lib/stock.luau",
            "local prices = require('../data/prices.tab')
             return { price = function(item)
                 for _, row in prices do
                     if row.item == item then return row.price end
                 end
             end }",
        ),
        ("data/prices.tab", prices),
        ("texts/hello.txt", "Welcome!"),
        (
            "settings.json",
            r#"{ "open": [8, 20], "title": "The Shop" }"#,
        ),
    ]);
    let dice = package(&[
        (
            "module.toml",
            "id = 'sg.server.script.dice.v1'\nmain = 'init.luau'",
        ),
        (
            "init.luau",
            "local impl = require('./impl')
             local rolls = 0
             return {
                 roll = function(sides) rolls += 1 return impl.roll(sides) end,
                 count = function() return rolls end,
             }",
        ),
        (
            "impl.luau",
            "return { roll = function(sides) return sides end }",
        ),
    ]);
    let needs = shop.needs();
    assert_eq!(needs.requires, ["sg.server.script.dice.v1".into()].into());
    let (_runtime, host) = start(vec![shop, dice]);
    let log = host.take_log();
    assert_eq!(log[0], "sg.server.script.shop.v1: 7 6 Welcome!");
    assert_eq!(log[1], "sg.server.script.shop.v1: 20 The Shop");
    assert!(log[2].contains("readonly"), "{}", log[2]);
    // The library is loaded once for the whole package.
    assert_eq!(log[3], "sg.server.script.shop.v1: 1 1");
}

#[test]
fn a_package_with_a_mistake_does_not_load() {
    let load = |files: &[(&str, &str)]| {
        let files = files.iter().map(|(p, t)| (p.to_string(), t.to_string()));
        Package::from_files(files.collect())
            .unwrap_err()
            .to_string()
    };
    assert_eq!(load(&[]), "the package has no `module.toml`");
    for (manifest, script, message) in [
        ("id = 'visitor'", "", "`visitor` cannot be the id"),
        (
            "id = 'a'\nmain = 'b.luau'",
            "",
            "there is no script `b.luau`",
        ),
        ("id = 'a'\nrequires = ['x']", "", "`x` is not a requirement"),
        (
            "id = 'a'\nasset_packs = ['content.hats.v1']",
            "",
            "`content.hats.v1` is an old name: it is `sg.shared.assets.hats.v1` now",
        ),
        (
            "id = 'a'\nasset_packs = ['sg.server.assets.hats.v1']",
            "",
            "`sg.server.assets.hats.v1` is not an asset pack",
        ),
        ("id = 'a'\nport = 1", "", "unknown field `port`"),
        ("id = 'a'", "local = 1", "`a.luau`"),
        ("id = 'a'", "\nrequire('./b')", "there is no file `./b`"),
        ("id = 'a'", "require('../b')", "outside of the package"),
        ("id = 'a'", "require('./module.toml')", "there is no file"),
        ("id = 'a'", "\nrequire(x)", "line 2: `require` takes a name"),
        ("id = 'a'", "require('os')", "neither a path"),
        (
            "id = 'a'",
            "require('sg.shared.capability.spatial.v1')",
            "has no functions for scripts",
        ),
    ] {
        let error = load(&[("module.toml", manifest), ("a.luau", script)]);
        assert!(error.contains(message), "{error}");
    }
}

#[test]
fn every_event_goes_through_the_same_handlers() {
    let listener = "
        space.on('galaxy/guild_war.declared', function(event)
            print(event.name, event.data.against, event.data.stakes[2], event.visitor.name)
        end)
        space.on('galaxy/*', function(event) print('any', event.name) end)
        space.on('sg.server.script.clock.v1/noon', function(event) print('noon', event.data.day) end)";
    let clock = "
        space.on('visitor.said', function(event)
            space.emit('noon', { day = event.data.text, visitor = event.visitor })
        end)";
    let (runtime, host) = start(vec![
        single("listener", listener),
        single("sg.server.script.clock.v1", clock),
    ]);
    enter(&runtime, 1, "Ana");
    let data = json!({ "against": "Them", "stakes": [1, "a flag"] });
    runtime.event(event("galaxy/guild_war.declared", Some(1), data));
    runtime.event(event("galaxy/made.up", None, json!({})));
    runtime.event(event("visitor.said", Some(1), json!({ "text": "Tuesday" })));
    assert_eq!(
        host.take_log(),
        [
            "listener: galaxy/guild_war.declared Them a flag Ana",
            "listener: any galaxy/guild_war.declared",
            "listener: any galaxy/made.up",
            "listener: noon Tuesday",
        ]
    );
}

#[test]
fn a_star_stands_for_one_part_of_a_name_and_at_the_end_for_the_rest() {
    let derby = "
        local function hears(what, pattern)
            return space.on(pattern, function(event) print(what, event.name) end)
        end
        hears('any', '*.server.script.angling.*/catch')
        hears('third', '*.server.script.angling.v3*/catch')
        hears('ours', 'home.*.script.*')
        local once
        once = hears('once', '*.server.script.angling.v*/catch')
        space.on('visitor.said', function(event)
            once:cancel()
            event.visitor:on('*.server.script.*.v1/catch', function(event)
                print('hers', event.name)
            end)
        end)";
    let angling = "
        space.on('visitor.said', function(event)
            space.emit('catch', { visitor = event.visitor })
            space.emit('catch.lost', { visitor = event.visitor })
        end)
        space.on('visitor.emoted', function() space.emit('catch') end)";
    let (runtime, host) = start(vec![
        single("derby", derby),
        single("home.server.script.angling.v1", angling),
        single("swg-source.server.script.angling.v31", angling),
        single("community.ada.server.script.angling.v1", angling),
    ]);
    enter(&runtime, 1, "Ana");
    runtime.event(event("visitor.said", Some(1), json!({})));
    let (home, source) = (
        "home.server.script.angling.v1/catch",
        "swg-source.server.script.angling.v31/catch",
    );
    assert_eq!(
        host.take_log(),
        [
            format!("derby: any {home}"),
            format!("derby: ours {home}"),
            format!("derby: hers {home}"),
            format!("derby: ours {home}.lost"),
            format!("derby: any {source}"),
            format!("derby: third {source}"),
        ]
    );
    // About nobody, so Ana's own handler does not hear it.
    runtime.event(event("visitor.emoted", None, json!({})));
    assert_eq!(
        host.take_log(),
        [
            format!("derby: any {home}"),
            format!("derby: ours {home}"),
            format!("derby: any {source}"),
            format!("derby: third {source}"),
        ]
    );
}

#[test]
fn the_kit_counts_in_plain_english() {
    let kit = concat!(env!("CARGO_MANIFEST_DIR"), "/../../modules/kit");
    let kit = std::sync::Arc::new(Package::load(kit.as_ref()).unwrap());
    let counts = single(
        "counts",
        "local kit = require('sg.server.script.kit.v1')
         for _, thing in { 'chip', 'trench', 'glass', 'box', 'buzz', 'dish', 'body', 'day' } do
             print(kit.count(1, thing), kit.count(2, thing))
         end
         print(kit.count(0, 'chip'), kit.count(1, 'fish', 'fish'), kit.count(3, 'fish', 'fish'))",
    );
    let (_runtime, host) = start(vec![kit, counts]);
    assert_eq!(
        host.take_log(),
        [
            "counts: 1 chip 2 chips",
            "counts: 1 trench 2 trenches",
            "counts: 1 glass 2 glasses",
            "counts: 1 box 2 boxes",
            "counts: 1 buzz 2 buzzes",
            "counts: 1 dish 2 dishes",
            "counts: 1 body 2 bodies",
            "counts: 1 day 2 days",
            "counts: 0 chips 1 fish 3 fish",
        ]
    );
}

#[test]
fn each_package_gets_the_answers_to_its_own_windows() {
    let script = "
        space.on('visitor.entered', function(event)
            event.visitor:open_window{
                kind = 'list', title = script.package, items = { 'one', 'two' },
                on_answer = function(answer)
                    print(event.visitor.name, answer.confirmed, answer.index, answer.item)
                end,
            }
        end)";
    let (runtime, host) = start(vec![single("left", script), single("right", script)]);
    enter(&runtime, 1, "Ana");
    let answer = |package: &str, confirmed, row| {
        runtime.answer(WindowAnswer {
            visit_id: 1,
            window_id: host.window(1, package),
            confirmed,
            row,
            text: String::new(),
        });
    };
    answer("right", true, Some(1));
    // The window has been answered.
    answer("right", true, Some(0));
    // This row was never shown.
    answer("left", true, Some(2));
    assert_eq!(
        host.take_log(),
        ["right: Ana true 2 two", "left: Ana false nil nil"]
    );
}

fn claimant(id: &str, script: &str) -> std::sync::Arc<Package> {
    let manifest = format!(
        "id = '{id}'\ndecides = ['visitor.say']\nattach = [{{ script = 'a.luau', to = 'space' }}]"
    );
    package(&[("module.toml", &manifest), ("a.luau", script)])
}

fn order(packages: &[&str]) -> BTreeMap<String, Vec<String>> {
    let packages = packages.iter().map(|id| id.to_string()).collect();
    [("visitor.say".to_owned(), packages)].into()
}

fn say(runtime: &Runtime, text: &str) -> Verdict {
    runtime.decide(event("visitor.say", Some(1), json!({ "text": text })))
}

fn change(text: &str) -> Verdict {
    Verdict::Change([("text".to_owned(), Value::from(text))].into())
}

#[test]
fn a_conflict_is_settled_by_the_creator() {
    let quiet = claimant(
        "quiet",
        "space.decide('visitor.say', function(q)
            if q.data.text == 'shout' then return false end
         end)",
    );
    let echo = claimant(
        "echo",
        "space.decide('visitor.say', function(q) return { text = q.data.text .. '!' } end)",
    );
    let packages = || vec![quiet.clone(), echo.clone()];

    let conflict = Program::new(packages(), &BTreeMap::new()).unwrap_err();
    assert_eq!(
        conflict.to_string(),
        "`echo`, `quiet` all want to decide `visitor.say`. List them in the order in which they are \
         asked, as in `\"visitor.say\" = [\"echo\", \"quiet\"]`, and leave out those that have no say"
    );
    for (listed, message) in [
        (&["other"][..], "`other` is listed for `visitor.say`"),
        (&["quiet", "quiet"], "`quiet` is listed twice"),
    ] {
        let error = Program::new(packages(), &order(listed)).unwrap_err();
        assert!(error.to_string().starts_with(message), "{error}");
    }

    let run = |listed: &[&str]| {
        let program = Program::new(packages(), &order(listed)).unwrap();
        let (runtime, host) = start_with(program, Limits::default());
        enter(&runtime, 1, "Ana");
        let log = host.take_log();
        (say(&runtime, "shout"), say(&runtime, "hi"), log)
    };
    // The first one with an opinion decides.
    assert_eq!(
        run(&["quiet", "echo"]),
        (Verdict::Refuse, change("hi!"), vec![])
    );
    assert_eq!(
        run(&["echo", "quiet"]),
        (change("shout!"), change("hi!"), vec![])
    );
    let turned_down = "echo: has no say in `visitor.say`, as the space's `decisions` settle";
    assert_eq!(
        run(&["quiet"]),
        (Verdict::Refuse, Verdict::Proceed, vec![turned_down.into()])
    );
}

#[test]
fn a_decider_can_build_on_the_ones_after_it() {
    let outer = claimant(
        "outer",
        "space.decide('visitor.say', function(q, next)
            local answer = next{ text = q.data.text .. '?' }
            return { text = `<{answer.text}>` }
         end)",
    );
    let inner = claimant(
        "inner",
        "space.decide('visitor.say', function(q)
            if q.data.text == 'break?' then error('broken') end
            return { text = q.data.text:upper() }
         end)",
    );
    let program = Program::new([outer, inner], &order(&["outer", "inner"])).unwrap();
    let (runtime, host) = start_with(program, Limits::default());
    enter(&runtime, 1, "Ana");
    assert_eq!(say(&runtime, "hi"), change("<HI?>"));
    assert_eq!(host.take_log(), Vec::<String>::new());
    // A decider that fails has no opinion.
    assert_eq!(say(&runtime, "break"), Verdict::Proceed);
    let log = host.take_log();
    assert!(log[0].contains("broken"), "{log:?}");
}

#[test]
fn nobody_is_asked_again_after_failing_to_answer() {
    let bank = "
        local asked = 0
        space.define('balance', function() asked += 1 error('no money') end)
        space.on('report', function() print(asked) asked = 0 end)";
    for (decider, answers) in [
        // It fails with the ones after it.
        ("return next()", false),
        // It goes on, but has no opinion.
        ("pcall(next)", false),
        ("pcall(next) pcall(next)", false),
        // It has an answer of its own.
        ("return if pcall(next) then 1 else 2", true),
    ] {
        let manifest = "id = 'taxes'\ndecides = ['sg.server.script.bank.v1/balance']
                        attach = [{ script = 'main.luau', to = 'space' }]";
        let main = format!(
            "space.decide('sg.server.script.bank.v1/balance', function(_, next) {decider} end)
             space.on('go', function() print(pcall(space.ask, 'sg.server.script.bank.v1/balance')) end)"
        );
        let taxes = package(&[("module.toml", manifest), ("main.luau", &main)]);
        let (runtime, host) = start(vec![single("sg.server.script.bank.v1", bank), taxes]);
        runtime.event(event("go", None, json!({})));
        let log = host.take_log();
        let outcome = log.last().unwrap();
        if answers {
            assert_eq!(outcome, "taxes: true 2", "{decider}");
        } else {
            // Whoever asked knows that there is no answer.
            assert!(outcome.starts_with("taxes: false"), "{decider}: {log:?}");
            assert!(outcome.contains("no money"), "{decider}: {log:?}");
        }
        runtime.event(event("report", None, json!({})));
        assert_eq!(
            host.take_log(),
            ["sg.server.script.bank.v1: 1"],
            "{decider}"
        );
    }
}

#[test]
fn a_decider_that_fails_behind_another_runs_once() {
    let first = claimant(
        "first",
        "space.decide('visitor.say', function(_, next) next() end)",
    );
    let second = claimant(
        "second",
        "local asked = 0
         space.decide('visitor.say', function() asked += 1 error('broken') end)
         space.on('report', function() print(asked) end)",
    );
    let program = Program::new([first, second], &order(&["first", "second"])).unwrap();
    let (runtime, host) = start_with(program, Limits::default());
    assert_eq!(say(&runtime, "hi"), Verdict::Proceed);
    let log = host.take_log();
    assert!(log.len() == 1 && log[0].contains("broken"), "{log:?}");
    runtime.event(event("report", None, json!({})));
    assert_eq!(host.take_log(), ["second: 1"]);
}

#[test]
fn nobody_can_ask_the_ones_after_it_while_they_are_being_asked() {
    // Both deciders are of one package, so the second one can get at the `next` of the first.
    let script = "
        local first
        local asked = 0
        space.decide('visitor.say', function(_, next)
            first = next
            return next()
        end)
        space.decide('visitor.say', function()
            asked += 1
            print(asked, pcall(first))
            return false
        end)";
    let program = program(vec![claimant("both", script)]);
    let (runtime, host) = start_with(program, Limits::default());
    assert_eq!(say(&runtime, "hi"), Verdict::Refuse);
    let log = host.take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("both: 1 false"), "{log:?}");
}

#[test]
fn packages_ask_each_other() {
    let bank = "
        local money = { Ana = 5 }
        space.define('balance', function(q) return money[q.visitor.name] end)
        space.define('fail', function() error('no') end)";
    let shop = "
        space.on('visitor.said', function(event)
            local who = { visitor = event.visitor }
            print(space.ask('sg.server.script.bank.v1/balance', who, 0))
            print(space.ask('sg.server.script.bank.v1/unknown', who, 'default'))
            print(pcall(space.ask, 'sg.server.script.bank.v1/fail'))
            print(pcall(space.ask, 'visitor.say'))
        end)";
    let (runtime, host) = start(vec![
        single("sg.server.script.bank.v1", bank),
        single("sg.server.script.shop.v1", shop),
    ]);
    enter(&runtime, 1, "Ana");
    runtime.event(event("visitor.said", Some(1), json!({})));
    let log = host.take_log();
    assert_eq!(log[0], "sg.server.script.shop.v1: 5");
    assert_eq!(log[1], "sg.server.script.shop.v1: default");
    assert!(log[2].starts_with("sg.server.script.shop.v1: false") && log[2].contains("no"));
    assert!(log[3].contains("only packages"));
}

#[test]
fn visitors_keep_state_and_identity_for_one_visit() {
    let script = "
        local seen = {}
        space.on('count', function(event)
            local visitor = event.visitor
            seen[visitor] = (seen[visitor] or 0) + 1
            visitor.state.count = (visitor.state.count or 0) + 1
            print(visitor.name, visitor.galaxy, visitor.state.count, seen[visitor])
            print(visitor:posture(), visitor:position().x, visitor == space.visitors()[1])
            assert(space.visitor(visitor.id) == visitor and space.visitor('99') == nil)
        end)";
    let other = "space.on('count', function(event) print(event.visitor.state.count) end)";
    let (runtime, host) = start(vec![single("counter", script), single("other", other)]);
    enter(&runtime, 1, "Ana");
    runtime.event(event("count", Some(1), json!({})));
    host.take_log();
    runtime.event(event("count", Some(1), json!({})));
    let expected = [
        "counter: Ana home 2 2",
        "counter: standing 1 true",
        "other: nil",
    ];
    assert_eq!(host.take_log(), expected);
    runtime.visitor_left(1, Value::Nil);
    enter(&runtime, 2, "Ana");
    runtime.event(event("count", Some(2), json!({})));
    assert_eq!(host.take_log()[0], "counter: Ana home 1 1");
}

#[test]
fn timers_run_when_they_are_due() {
    let script = "
        local ticks = 0
        local timer
        timer = space.every(1, function()
            ticks += 1
            print('tick', ticks)
            if ticks == 2 then timer:cancel() end
        end)
        space.after(1.5, function() print('once') end)
        print(pcall(space.every, 0, print))";
    let (runtime, host) = start(vec![single("test", script)]);
    assert!(host.take_log()[0].contains("between 0.05"));
    let begun = Instant::now();
    let mut ran = Vec::new();
    for tenth in 0..50 {
        runtime.run_timers(begun + Duration::from_millis(tenth * 100));
        ran.extend(host.take_log());
    }
    assert_eq!(ran, ["test: tick 1", "test: once", "test: tick 2"]);
    assert_eq!(runtime.next_timer(), None);
}

#[test]
fn a_script_performs_in_the_scene() {
    let script = "
        local scene = require('sg.shared.capability.scene.v1')
        local band = scene.spawn{ template = 'band.iff', use_label = 'Request a song',
                                  position = { cell = 3, x = 1, y = 0, z = 1 } }
        band:on('object.used', function(event)
            scene.say(band, 'This one is for ' .. event.visitor.name)
            scene.animate(band, 'bow')
            scene.play_sound('song.snd', { from = band })
            scene.play_effect('lights.cef', { from = { x = 1, y = 2, z = 3 }, to = event.visitor })
            scene.move(band, { cell = 3, x = 4, y = 0, z = 1 }, 1.5)
            scene.tell({ event.visitor }, 'Your song is next.')
            print(space.distance(band, { cell = 3, x = 4, y = 4, z = 4 }))
        end)";
    let (runtime, host) = start(vec![single("band", script)]);
    enter(&runtime, 1, "Ana");
    let id = *host.objects.borrow().keys().next().unwrap();
    runtime.event(Event {
        name: "object.used".into(),
        visitor: Some(1),
        object: Some(id),
        data: Value::Nil,
    });
    assert_eq!(host.take_log(), ["band: 5"]);
    let band = Performer::Object(id);
    let performances = host.performances.take();
    assert_eq!(performances.len(), 4);
    assert_eq!(performances[0].speech, "This one is for Ana");
    assert_eq!(performances[1].animation, "bow");
    assert_eq!(performances[2].sound, "song.snd");
    assert!(performances[..3].iter().all(|p| p.performer == band));
    assert_eq!(performances[3].audience, Some(vec![1]));
    assert!(matches!(performances[3].performer, Performer::Place(_)));
    let told = (Some(vec![1]), "Your song is next.".to_owned());
    assert_eq!(host.told.take(), [told]);
}

#[test]
fn a_script_that_fails_at_the_start_is_reported() {
    let program = program(vec![single("test", "local x = nil\nprint(x.y)")]);
    let host = std::rc::Rc::new(Recorder::default());
    let error = Runtime::start(program, host, Limits::default(), "s").err();
    let message = error.unwrap().to_string();
    assert!(
        message.starts_with("`main.luau` of `test` does not start") && message.contains(":2:"),
        "{message}"
    );
}

#[test]
fn a_failed_start_leaves_nothing_behind() {
    let place = "position = { x = 0, y = 0, z = 0 }";
    let first = format!(
        "local scene = require('sg.shared.capability.scene.v1')
         scene.spawn{{ template = 'a.iff', {place} }}
         space.every(1, print)
         script.on_stop(function() print('stops') end)"
    );
    let second = format!(
        "local scene = require('sg.shared.capability.scene.v1')
         scene.spawn{{ template = 'b.iff', {place}, script = 'prop' }}
         error('no luck today')"
    );
    let manifest = "id = 'second'\nattach = [{ script = 'main.luau', to = 'space' }]";
    let second = package(&[
        ("module.toml", manifest),
        ("main.luau", &second),
        ("prop.luau", "print('starts')"),
    ]);
    let host = std::rc::Rc::new(Recorder::default());
    let program = program(vec![single("first", &first), second]);
    let failed = Runtime::start(program, host.clone(), Limits::default(), "s");
    let error = failed.err().unwrap().to_string();
    assert!(error.contains("no luck today"), "{error}");
    assert!(host.objects.borrow().is_empty());
    assert_eq!(host.take_log(), ["first: stops"]);
}

#[test]
fn a_script_that_was_about_to_stop_cleans_up_after_a_failed_start() {
    let first = "script.on_stop(function() print('stops') end) script.stop()";
    let host = std::rc::Rc::new(Recorder::default());
    let program = program(vec![
        single("first", first),
        single("second", "error('no')"),
    ]);
    assert!(Runtime::start(program, host.clone(), Limits::default(), "s").is_err());
    assert_eq!(host.take_log(), ["first: stops"]);
}

#[test]
fn what_scripts_bring_about_at_the_start_happens_in_order() {
    let with_child = |id: &str, main: &str, child: &str| {
        let manifest = format!("id = '{id}'\nattach = [{{ script = 'main.luau', to = 'space' }}]");
        package(&[
            ("module.toml", &manifest),
            ("main.luau", main),
            ("child.luau", child),
        ])
    };
    let first = with_child(
        "first",
        "space.attach('child')",
        "print('starts') space.emit('ready')",
    );
    let second = with_child(
        "second",
        "space.on('second/ready', function() print('hears its own child') end)
         space.attach('child')",
        "print('starts')
         space.on('first/ready', function() print('hears the other child') end)
         space.emit('ready')",
    );
    // Each of them needs this much for its child and the event of that.
    let limits = Limits {
        cycle_steps: 2,
        ..Limits::default()
    };
    let (_runtime, host) = start_with(program(vec![first, second]), limits);
    assert_eq!(
        host.take_log(),
        [
            "first: starts",
            "second: starts",
            "second: hears the other child",
            "second: hears its own child",
        ]
    );
}

#[test]
fn an_arrival_comes_with_everything_that_is_known_of_it() {
    let script = "
        space.on('visitor.entered', function(event)
            print(event.visitor.name, event.data.title, event.data.galaxy)
        end)";
    let (runtime, host) = start(vec![single("door", script)]);
    let data = json!({ "title": "Smuggler", "galaxy": "home" });
    runtime.visitor_entered(visitor(1, "Ana"), data.into());
    assert_eq!(host.take_log(), ["door: Ana Smuggler home"]);
}

#[test]
fn a_script_does_not_start_on_an_object_that_is_already_gone() {
    let manifest = "id = \"props\"\nattach = [{ script = \"main.luau\", to = \"space\" }]";
    let main = "
        local scene = require('sg.shared.capability.scene.v1')
        local place = { x = 0, y = 0, z = 0 }
        space.on('go', function()
            local gone = scene.spawn{ template = 'a.iff', position = place, script = 'prop', args = 'gone' }
            space.attach('prop', gone, 'gone too')
            scene.spawn{ template = 'a.iff', position = place, script = 'prop', args = 'stays' }
            scene.remove(gone)
        end)";
    let prop = "
        print('starts', script.args)
        script.on_stop(function() print('stops', script.args) end)";
    let props = package(&[
        ("module.toml", manifest),
        ("main.luau", main),
        ("prop.luau", prop),
    ]);
    let (runtime, host) = start(vec![props]);
    runtime.event(event("go", None, json!({})));
    assert_eq!(host.take_log(), ["props: starts stays"]);
    assert_eq!(host.objects.borrow().len(), 1);
}

#[test]
fn a_question_passes_any_number_of_deciders_without_an_opinion() {
    let shy = "
        for _ = 1, 8000 do space.decide('visitor.say', function() end) end
        space.decide('visitor.say', function() return false end)";
    // Less stack than a frame for each of them would take.
    let thread = std::thread::Builder::new().stack_size(1024 * 1024);
    let asked = thread.spawn(|| {
        let limits = Limits {
            call_time: Duration::from_secs(60),
            cpu_burst: Duration::from_secs(60),
            cycle_steps: 10_000,
            cycle_time: Duration::from_secs(60),
            ..Limits::default()
        };
        let (runtime, host) = start_with(program(vec![claimant("shy", shy)]), limits);
        assert_eq!(say(&runtime, "hello"), Verdict::Refuse);
        assert_eq!(host.take_log(), [""; 0]);
    });
    asked.unwrap().join().unwrap();
}

fn with_objects(placed: Vec<Placed>) -> std::rc::Rc<Recorder> {
    let host = Recorder::default();
    *host.placed.borrow_mut() = placed;
    std::rc::Rc::new(host)
}

fn door(scripts: Vec<PlacedScript>) -> Placed {
    Placed {
        id: 900,
        key: Some("door".into()),
        name: "a door".into(),
        template: "door.iff".into(),
        use_range: None,
        place: Place {
            x: 5.0,
            ..Place::default()
        },
        data: serde_json::json!({ "opens": "at dusk", "steps": [1, 2] }).into(),
        scripts,
    }
}

fn placed_script(package: &str, script: &str) -> PlacedScript {
    PlacedScript {
        package: package.into(),
        script: script.into(),
        args: serde_json::json!({ "key": "red" }).into(),
    }
}

#[test]
fn scripts_find_and_change_what_the_scene_starts_with() {
    let script = "
        local scene = require('sg.shared.capability.scene.v1')
        local door = scene.find('door')
        print(door.name, door.data.opens, #door.data.steps, door:position().x)
        print(scene.find('window'))
        scene.change(door, { name = 'an open door', template = 'open.iff', use_label = '' })
        scene.move(door, { x = 6, y = 0, z = 0 })
        print(door.name, door:position().x)";
    let host = with_objects(vec![door(vec![])]);
    let packages = vec![single("one", script), single("two", &script[..])];
    let start = |packages| Runtime::start(program(packages), host.clone(), Limits::default(), "s");
    // `move` finds nothing in the recorder, which has only what scripts spawn.
    host.objects
        .borrow_mut()
        .insert(900, (String::new(), spawned()));
    let _runtime = start(packages).unwrap();
    assert_eq!(
        host.take_log(),
        [
            "one: a door at dusk 2 5",
            "one: nil",
            "one: an open door 6",
            "two: an open door at dusk 2 6",
            "two: nil",
            "two: an open door 6",
        ]
    );
    let change = Change {
        template: Some("open.iff".into()),
        asset_pack: None,
        name: Some("an open door".into()),
        use_label: Some(String::new()),
        use_range: None,
    };
    assert_eq!(
        host.changes.take(),
        [
            ("one".to_owned(), 900, change.clone()),
            ("two".to_owned(), 900, change),
        ]
    );
}

#[test]
fn scripts_can_look_around_in_the_scene() {
    let script = "
        local scene = require('sg.shared.capability.scene.v1')
        local at = { x = 1, y = 0, z = 2 }
        local mine = scene.spawn{ template = 'a.iff', name = 'mine', use_range = 3, position = at }
        for _, object in scene.objects() do
            print(object.key, object.template, object.name, object.use_range, object:position().x)
        end
        scene.change(mine, { template = 'b.iff', use_range = 4 })
        scene.change(mine, { name = 'still mine' })
        print(mine.template, mine.use_range, scene.objects()[1] == mine)
        scene.remove(mine)
        print(#scene.objects(), mine.template, mine.use_range)

        local info = scene.info()
        print(info.kind, info.spawn.x, info.min.x, info.min.y, info.min.z, info.max.x, info.max.y)
        print(scene.ground(1, 2), scene.water(1, 2))";
    let mut wide_door = door(vec![]);
    wide_door.use_range = Some(12.0);
    let host = with_objects(vec![wide_door]);
    host.scene.set(SceneInfo {
        kind: SceneKind::Outdoor,
        spawn: Place {
            x: 7.0,
            ..Place::default()
        },
        area: Some(([-1.0, -2.0], [3.0, 4.0])),
        height: Some((-5.0, 6.0)),
    });
    host.ground.set(Some(1.5));
    let started = Runtime::start(
        program(vec![single("test", script)]),
        host.clone(),
        Limits::default(),
        "s",
    );
    let _runtime = started.unwrap();
    let mut log = host.take_log();
    log[..2].sort_unstable();
    assert_eq!(
        log,
        [
            "test: door door.iff a door 12 5",
            "test: nil a.iff mine 3 1",
            "test: b.iff 4 true",
            "test: 1 nil nil",
            "test: outdoor 7 -1 -5 -2 3 6",
            "test: 1.5 nil",
        ]
    );
    let ranges: Vec<_> = host
        .changes
        .take()
        .into_iter()
        .map(|c| c.2.use_range)
        .collect();
    assert_eq!(ranges, [Some(4.0), None]);
}

fn spawned() -> Spawn {
    Spawn {
        template: "door.iff".into(),
        asset_pack: String::new(),
        name: String::new(),
        use_label: String::new(),
        use_range: None,
        place: Place::default(),
    }
}

#[test]
fn the_scene_attaches_scripts_to_its_objects() {
    let library = package(&[
        ("module.toml", "id = 'sg.server.script.doors.v1'"),
        (
            "hinge.luau",
            "print(script.target.name, script.args.key)
             script.on_stop(function() print('stops') end)
             script.target:on('object.used', function()
                 require('sg.shared.capability.scene.v1').remove(script.target)
             end)",
        ),
    ]);
    let host = with_objects(vec![door(vec![placed_script(
        "sg.server.script.doors.v1",
        "hinge",
    )])]);
    let program = program(vec![library]);
    let runtime = Runtime::start(program, host.clone(), Limits::default(), "s").unwrap();
    assert_eq!(host.take_log(), ["sg.server.script.doors.v1: a door red"]);
    let mut used = event("object.used", None, serde_json::json!({}));
    used.object = Some(900);
    runtime.event(used);
    assert_eq!(host.take_log(), ["sg.server.script.doors.v1: stops"]);
}

#[test]
fn a_space_does_not_start_without_the_scripts_of_its_scene() {
    let start = |package: &str, script: &str| {
        let host = with_objects(vec![door(vec![placed_script(package, script)])]);
        let program = program(vec![single("mine", "")]);
        let failed = Runtime::start(program, host, Limits::default(), "s");
        failed.err().unwrap().to_string()
    };
    assert_eq!(
        start("sg.server.script.doors.v1", "hinge"),
        "`hinge` of `sg.server.script.doors.v1` does not start: the scene attaches it, but the space does \
         not use its package"
    );
    assert_eq!(
        start("mine", "hinge"),
        "`hinge` of `mine` does not start: the scene attaches it, but there is no such script"
    );
}

#[test]
fn an_object_of_the_scene_outlives_the_scripts_that_use_it() {
    let script = "
        local scene = require('sg.shared.capability.scene.v1')
        scene.spawn{ template = 'mine.iff', position = { x = 0, y = 0, z = 0 } }
        scene.change(scene.find('door'), { name = 'mine now' })
        script.stop()";
    let host = with_objects(vec![door(vec![])]);
    host.objects
        .borrow_mut()
        .insert(900, (String::new(), spawned()));
    let program = program(vec![single("test", script)]);
    let _runtime = Runtime::start(program, host.clone(), Limits::default(), "s").unwrap();
    let left: Vec<u64> = host.objects.borrow().keys().copied().collect();
    assert_eq!(left, [900]);
}

#[test]
fn a_script_asks_for_the_ground_only_where_there_can_be_some() {
    let script = "
        local scene = require('sg.shared.capability.scene.v1')
        for _, ask in { scene.ground, scene.water } do
            print(ask(1, 2))
            for _, at in { { 0 / 0, 0 }, { 0, 0 / 0 }, { math.huge, 0 }, { 0, -math.huge }, { 1e300, 0 } } do
                local fine, reason = pcall(ask, at[1], at[2])
                print(fine, string.match(tostring(reason), 'a position needs a number `[xz]`'))
            end
        end";
    let host = with_objects(vec![]);
    host.ground.set(Some(1.5));
    host.water.set(Some(1.5));
    let program = program(vec![single("test", script)]);
    let _runtime = Runtime::start(program, host.clone(), Limits::default(), "s").unwrap();
    let refused = ["x", "z", "x", "z", "x"];
    let refused = refused.map(|name| format!("test: false a position needs a number `{name}`"));
    let asked = [vec!["test: 1.5".to_owned()], refused.into()].concat();
    assert_eq!(host.take_log(), [asked.clone(), asked].concat());
}

#[test]
fn a_place_without_a_height_is_on_the_floor_there() {
    let script = "
        local scene = require('sg.shared.capability.scene.v1')
        local function try(position)
            local fine, reason = pcall(scene.spawn, { template = 'a.iff', position = position })
            print(fine, string.match(tostring(reason), 'a position [^\\n]*'))
        end
        try({ cell = 2, x = 1, z = 3, yaw = 2 })
        try({ cell = 2, x = 1, y = 0, z = 3 })
        try({ cell = 2, x = 1 })
        try({ cell = 2, x = 1, y = 0 / 0, z = 3 })";
    let host = with_objects(vec![]);
    host.ground.set(Some(1.5));
    let packages = program(vec![single("test", script)]);
    let runtime = Runtime::start(packages.clone(), host.clone(), Limits::default(), "s").unwrap();
    let places: Vec<Place> = host
        .objects
        .borrow()
        .values()
        .map(|(_, it)| it.place)
        .collect();
    let on_floor = Place {
        cell: 2,
        x: 1.0,
        y: 1.5,
        z: 3.0,
        yaw: 2.0,
        ..Place::default()
    };
    let as_given = Place {
        y: 0.0,
        yaw: 0.0,
        ..on_floor
    };
    assert_eq!(places, [on_floor, as_given]);
    assert_eq!(
        host.take_log(),
        [
            "test: true nil",
            "test: true nil",
            "test: false a position needs a number `z`",
            "test: false a position needs a number `y`",
        ]
    );
    drop(runtime);

    let host = with_objects(vec![]);
    let _runtime = Runtime::start(packages, host.clone(), Limits::default(), "s").unwrap();
    let log = host.take_log();
    let no_floor = "test: false a position needs a number `y` where there is no floor";
    assert_eq!(log[0], no_floor);
}

fn load_sabacc_packages(options_json: &str) -> Vec<std::sync::Arc<Package>> {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let kit = std::sync::Arc::new(Package::load(&root.join("modules/kit")).unwrap());
    let sabacc_dir = root.join("examples/cantina-games/modules/sabacc");
    let mut files = BTreeMap::new();
    for rel in [
        "module.toml",
        "house.luau",
        "table.luau",
        "lib/hands.luau",
        "lib/round.luau",
        "texts/rules.txt",
    ] {
        let body = std::fs::read_to_string(sabacc_dir.join(rel)).unwrap();
        files.insert(rel.to_owned(), body);
    }
    files.insert("options.json".to_owned(), options_json.to_owned());
    let sabacc = std::sync::Arc::new(Package::from_files(files).unwrap());
    vec![kit, sabacc]
}

fn answer_latest_window(runtime: &Runtime, host: &Recorder, visit_id: u64, row: u32) {
    let window_id = host
        .windows
        .borrow()
        .keys()
        .filter(|(who, _)| *who == visit_id)
        .map(|(_, id)| *id)
        .max()
        .expect("expected open window");
    runtime.answer(WindowAnswer {
        visit_id,
        window_id,
        confirmed: true,
        row: Some(row),
        text: String::new(),
    });
}

fn use_table(runtime: &Runtime, table_id: u64, visit_id: u64) {
    let mut used = event("object.used", Some(visit_id), json!({}));
    used.object = Some(table_id);
    runtime.event(used);
}

fn sabacc_host() -> std::rc::Rc<Recorder> {
    let host = with_objects(vec![Placed {
        id: 1,
        key: Some("sabacc_table".into()),
        template: "object/tangible/gambling/table/shared_table_base.iff".into(),
        name: "Sabacc".into(),
        use_range: None,
        place: Place::default(),
        data: Value::Nil,
        scripts: Vec::new(),
    }]);
    host.ground.set(Some(0.75));
    host
}

#[test]
fn sabacc_showdown_closes_under_tight_handler_budget_and_skips_stale_reseat_balance() {
    let options = r#"{"table_name":"Sabacc","starting_chips":5,"ante":5,"rounds":1,"turn_seconds":30,"deal_seconds":1}"#;

    // Part 1: Tight handler budget with 3 seated players and 2 folding while seated.
    // Answering the second fold frees only 2 handler slots (turn window + turn timer), which is
    // fewer than the 3 separate timers the old implementation tried to register before `finish()`.
    {
        let watch = single(
            "watch",
            "space.on('sg.server.script.sabacc.v1/hand.won', function(e) print('won', e.data.chips) end)",
        );
        let mut pkgs = load_sabacc_packages(options);
        pkgs.push(watch);
        let host = sabacc_host();
        // Saturate handlers precisely before the second fold.
        let limits = Limits {
            max_handlers: 12,
            ..Limits::default()
        };
        let runtime = Runtime::start(program(pkgs), host.clone(), limits, "s").unwrap();
        let table_id = 1;
        for (id, name) in [(1, "Ana"), (2, "Bob"), (3, "Cid")] {
            enter(&runtime, id, name);
            use_table(&runtime, table_id, id);
            answer_latest_window(&runtime, &host, id, 0);
        }
        // Deal the hand (1s timer): all 3 ante 5 chips (table stakes = 15 chips).
        let due = runtime.next_timer().expect("deal timer");
        runtime.run_timers(due);
        // First seated player throws in their hand (stays seated).
        let fold_current = |runtime: &Runtime, host: &Recorder| {
            let (who, window_id, fold_row) = {
                let windows = host.windows.borrow();
                let (&(who, id), window) = windows
                    .iter()
                    .filter(|(_, w)| w.title.starts_with("Sabacc: round"))
                    .max_by_key(|((_, id), _)| *id)
                    .expect("draw window");
                let fold_row = window
                    .items
                    .iter()
                    .position(|item| item == "Throw in your hand")
                    .expect("fold choice") as u32;
                (who, id, fold_row)
            };
            runtime.answer(WindowAnswer {
                visit_id: who,
                window_id,
                confirmed: true,
                row: Some(fold_row),
                text: String::new(),
            });
        };
        fold_current(&runtime, &host);
        // Saturate every remaining handler slot until opening one more menu window fails.
        let mut saturated = false;
        for id in 4..=15 {
            enter(&runtime, id, &format!("Guest{id}"));
            let before = host.windows.borrow().len();
            use_table(&runtime, table_id, id);
            if host.windows.borrow().len() == before {
                saturated = true;
                break;
            }
        }
        assert!(
            saturated,
            "expected handler budget to be saturated before second fold"
        );
        // Second seated player folds while remaining seated: frees only 2 slots while 3 sit.
        fold_current(&runtime, &host);
        assert!(
            host.take_log().iter().any(|line| line.ends_with("won 15")),
            "showdown must complete and emit hand.won under tight handler budget"
        );
        host.told.borrow_mut().clear();
        // Stopping the table must NOT refund already-settled stakes.
        runtime.stop();
        assert!(
            !host
                .told
                .borrow()
                .iter()
                .any(|(_, text)| text.contains("Everyone has back what they paid")),
            "settled hand must not be refunded on table stop: {:?}",
            host.told.borrow()
        );
    }

    // Part 2: A broke player who leaves and reseats within 500 ms does not get a stale balance.
    {
        let host = sabacc_host();
        let runtime = Runtime::start(
            program(load_sabacc_packages(options)),
            host.clone(),
            Limits::default(),
            "s",
        )
        .unwrap();
        let table_id = 1;
        enter(&runtime, 1, "Ana");
        enter(&runtime, 2, "Bob");
        for id in [1, 2] {
            use_table(&runtime, table_id, id);
            answer_latest_window(&runtime, &host, id, 0);
        }
        // Deal: both ante all 5 chips (0 left).
        let due = runtime.next_timer().expect("deal timer");
        runtime.run_timers(due);
        // The first player throws in their hand (last choice) so they lose with 0 chips while still seated.
        let (loser, window_id, fold_row) = {
            let windows = host.windows.borrow();
            let (&(who, id), window) = windows
                .iter()
                .rev()
                .find(|(_, w)| w.title.starts_with("Sabacc: round"))
                .expect("draw window");
            let fold_row = window
                .items
                .iter()
                .position(|item| item == "Throw in your hand")
                .expect("fold choice") as u32;
            (who, id, fold_row)
        };
        let winner = if loser == 1 { 2 } else { 1 };
        runtime.answer(WindowAnswer {
            visit_id: loser,
            window_id,
            confirmed: true,
            row: Some(fold_row),
            text: String::new(),
        });
        assert!(
            host.performances
                .borrow()
                .iter()
                .any(|p| p.speech.contains("wins 10 chips")),
            "folding must settle the hand immediately"
        );
        host.told.borrow_mut().clear();
        // Loser leaves the table (row 0 = "Leave the table") and immediately reseats (row 0 = "Sit down").
        use_table(&runtime, table_id, loser);
        answer_latest_window(&runtime, &host, loser, 0);
        use_table(&runtime, table_id, loser);
        answer_latest_window(&runtime, &host, loser, 0);
        // Fire the 500 ms showdown notice timer.
        let due = runtime.next_timer().expect("count timer");
        runtime.run_timers(due);
        let told_to = |who: u64| -> Vec<String> {
            host.told
                .borrow()
                .iter()
                .filter(|(to, _)| to.as_ref().is_some_and(|list| list.contains(&who)))
                .map(|(_, text)| text.clone())
                .collect()
        };
        let loser_msgs = told_to(loser);
        assert!(
            loser_msgs
                .iter()
                .any(|m| m.contains("The house lends you 5 chips.")),
            "expected fresh loan for reseated loser: {loser_msgs:?}"
        );
        assert!(
            !loser_msgs.iter().any(|m| m.contains("You have 0 chips.")),
            "reseated loser must not receive stale 0-chip notice: {loser_msgs:?}"
        );
        let winner_msgs = told_to(winner);
        assert!(
            winner_msgs.iter().any(|m| m.contains("You have 10 chips.")),
            "seated winner must still receive showdown chip count: {winner_msgs:?}"
        );
    }
}
