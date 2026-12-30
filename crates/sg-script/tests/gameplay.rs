//! `sg.server.capability.double_hooks.v1` and `sg.shared.capability.gameplay_display.v1`, as
//! scripts use them.

mod support;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::json;
use sg_script::*;
use support::*;

const MECHANICS: &str = "alpha.server.script.mechanics.v1";

/// A module that is bound to the server of `galaxy/alpha`.
fn bound(script: &str) -> std::sync::Arc<Package> {
    let manifest = format!(
        "id = '{MECHANICS}'\norigin_bound = true
         decides = ['visitor.command']
         attach = [{{ script = 'main.luau', to = 'space' }}, {{ script = 'guest.luau', to = 'visitors' }}]"
    );
    package(&[
        ("module.toml", &manifest),
        ("main.luau", script),
        ("guest.luau", "print('guest', script.target.name)"),
    ])
}

/// Ana, whose galaxy has the module, and Bob, whose galaxy does not.
fn ana_and_bob(runtime: &Runtime) {
    let mut ana = visitor(1, "Ana");
    ana.supports.insert(MECHANICS.into());
    runtime.visitor_entered(ana, Value::Nil);
    enter(runtime, 2, "Bob");
}

fn manifest_error(manifest: &str) -> String {
    let files = [("module.toml", manifest), ("main.luau", "")];
    let files = files.map(|(path, text)| (path.to_owned(), text.to_owned()));
    Package::from_files(files.into()).unwrap_err().to_string()
}

#[test]
fn rules_say_exactly_what_they_mean_and_end_with_their_script() {
    let (runtime, host) = start(vec![single(
        "duel",
        "local hooks = require('sg.server.capability.double_hooks.v1')
         hooks.add_rules{
             { commands = { 'HeadShot', 'melee*' }, tags = { 'ranged' }, block = true, notice = 'No.' },
             { suppress = { 'damage' }, multiply = { speed = 1.5 }, set = { armor = 0 } },
         }
         local own
         space.on('visitor.entered', function(event)
             own = hooks.add_rules({ { block = true } }, event.visitor)
         end)
         space.on('visitor.said', function(event)
             if event.data.text == 'cancel' then own:cancel() return end
             for _, wrong in { { blocks = true }, { block = 'yes' }, { commands = 'all' }, 5,
                                { suppress = 'damage' }, { suppress_damage = true } } do
                 print(pcall(hooks.add_rules, { wrong }))
             end
         end)",
    )]);
    assert_eq!(host.take_log(), [""; 0]);
    {
        let rules = host.rules.borrow();
        let (package, set) = rules.values().next().unwrap();
        assert_eq!(
            (package.as_str(), set.visitor, &set.modules),
            ("duel", None, &None)
        );
        let [first, second] = &set.rules[..] else {
            panic!("two rules, not {:?}", set.rules);
        };
        assert_eq!(first.commands, ["headshot", "melee*"]);
        assert_eq!((first.tags[0].as_str(), first.block), ("ranged", true));
        assert_eq!(first.notice, "No.");
        assert!(second.suppress == ["damage"] && !second.suppress_fly_text && !second.block);
        let numbers = second.numbers.iter();
        let numbers: Vec<_> = numbers
            .map(|n| (n.name.as_str(), n.number, n.replaces))
            .collect();
        assert_eq!(numbers, [("armor", 0.0, true), ("speed", 1.5, false)]);
    }

    enter(&runtime, 1, "Ana");
    let of_ana = |host: &Recorder| {
        let rules = host.rules.borrow();
        rules
            .values()
            .filter(|(_, set)| set.visitor == Some(1))
            .count()
    };
    assert_eq!(of_ana(&host), 1);
    runtime.event(event("visitor.said", Some(1), json!({ "text": "wrong" })));
    let log = host.take_log();
    assert!(log[0].contains("a rule has no `blocks`"), "{log:?}");
    assert_eq!(log.iter().filter(|line| line.contains("false")).count(), 6);
    assert_eq!(host.rules.borrow().len(), 2);
    runtime.event(event("visitor.said", Some(1), json!({ "text": "cancel" })));
    assert_eq!(of_ana(&host), 0);
    runtime.stop();
    assert!(host.rules.borrow().is_empty());
}

#[test]
fn a_galaxy_answers_in_time_or_the_script_hears_that_it_did_not() {
    let limits = Limits {
        max_requests_per_visitor: 3,
        ..Limits::default()
    };
    let asks = single(
        "asks",
        "local hooks = require('sg.server.capability.double_hooks.v1')
         local function told(what)
             return function(result, failed) print(what, result and result.damage, failed) end
         end
         space.on('visitor.said', function(event)
             local visitor = event.visitor
             hooks.table(visitor, 'weapons.tab', 'rifle', told('row'))
             hooks.call(visitor, 'enqueue', { command = 'aim', target = visitor }, told('call'))
             hooks.call(visitor, 'enqueue', nil, told('silent'))
             print(pcall(hooks.call, visitor, 'enqueue'))
         end)",
    );
    let (runtime, host) = start_with(program(vec![asks]), limits);
    enter(&runtime, 1, "Ana");
    runtime.event(event("visitor.said", Some(1), json!({})));
    assert!(host.take_log()[0].contains("has yet to answer 3 requests"));
    let requests: Vec<_> = host.requests.borrow().clone().into_iter().collect();
    let ids: Vec<u64> = requests.iter().map(|(id, _)| *id).collect();
    let row = OriginRequest::Lookup {
        table: "weapons.tab".into(),
        row: "rifle".into(),
    };
    assert_eq!(requests[0].1, ("asks".into(), 1, row));
    let call = OriginRequest::Call {
        operation: "enqueue".into(),
        args: json!({ "command": "aim" }),
        target: Some(Subject::Visitor(1)),
    };
    assert_eq!(requests[1].1, ("asks".into(), 1, call));

    let reply = |call_id, result| {
        runtime.reply(OriginReply {
            visit_id: 1,
            call_id,
            result,
        });
    };
    let row = || Ok(json!({ "damage": 12 }).into());
    reply(ids[0], row());
    reply(ids[0], row());
    reply(9_999, row());
    reply(ids[1], Err("too far".into()));
    assert_eq!(
        host.take_log(),
        ["asks: row 12 nil", "asks: call nil too far"]
    );

    // The last one is never answered, and an answer after that is for nobody.
    let due = runtime
        .next_timer()
        .expect("the script waits for an answer");
    assert!(due <= Instant::now() + limits.answer_time);
    runtime.run_timers(due + Duration::from_millis(1));
    let log = host.take_log();
    assert_eq!(log.len(), 1);
    assert!(log[0].starts_with("asks: silent nil "), "{log:?}");
    assert!(!host.requests.borrow().contains_key(&ids[2]));
    reply(ids[2], row());
    assert_eq!(host.take_log(), [""; 0]);

    // Neither is one to a visitor who has left meanwhile.
    runtime.event(event("visitor.said", Some(1), json!({})));
    host.take_log();
    let last = *host.requests.borrow().keys().max().unwrap();
    runtime.visitor_left(1, Value::Nil);
    reply(last, row());
    assert_eq!(host.take_log(), [""; 0]);
}

#[test]
fn calls_that_no_script_waits_for_are_forgotten_as_well() {
    let limits = Limits {
        max_requests_per_visitor: 100,
        ..Limits::default()
    };
    let asks = single(
        "asks",
        "local hooks = require('sg.server.capability.double_hooks.v1')
         space.on('visitor.said', function(event)
             for _ = 1, 100 do hooks.call(event.visitor, 'enqueue') end
         end)",
    );
    let (runtime, host) = start_with(program(vec![asks]), limits);
    enter(&runtime, 1, "Ana");
    for _ in 0..2 {
        runtime.event(event("visitor.said", Some(1), json!({})));
        assert_eq!(host.take_log(), [""; 0]);
        assert_eq!(host.requests.borrow().len(), 100);
        // Each turn has only so much time.
        while let Some(due) = runtime.next_timer() {
            runtime.run_timers(due + Duration::from_millis(1));
        }
        assert!(host.requests.borrow().is_empty());
    }
}

#[test]
fn a_module_that_is_bound_to_a_galaxy_knows_only_its_visitors() {
    let (runtime, host) = start(vec![bound(
        "local hooks = require('sg.server.capability.double_hooks.v1')
         hooks.add_rules{ { block = true } }
         space.on('visitor.entered', function(event) print('entered', event.visitor.name) end)
         space.on('visitor.said', function()
             for _, visitor in space.visitors() do
                 print(visitor.name, pcall(hooks.table, visitor, 'a.tab', 'b', function() end))
             end
         end)
         space.decide('visitor.command', function() return false end)",
    )]);
    let its_own = Some([MECHANICS.to_owned()].into());
    assert!(host
        .rules
        .borrow()
        .values()
        .all(|(_, set)| set.modules == its_own));
    ana_and_bob(&runtime);
    let mut log = host.take_log();
    log.sort();
    let of = |what: &str| format!("{MECHANICS}: {what}");
    assert_eq!(log, [of("entered Ana"), of("guest Ana")]);

    runtime.event(event("visitor.said", Some(1), json!({})));
    let log = host.take_log();
    let bob = log.iter().find(|line| line.contains("Bob")).unwrap();
    assert!(bob.contains("does not support"), "{bob}");
    let asked = host.requests.borrow();
    assert!(asked.values().all(|(_, visitor, _)| *visitor == 1) && asked.len() == 1);

    let command = |visitor| {
        let data = json!({ "command": "aim", "tags": [], "args": {} });
        runtime.decide(event("visitor.command", Some(visitor), data))
    };
    assert_eq!(command(1), Verdict::Refuse);
    assert_eq!(command(2), Verdict::Proceed);
}

/// Ana has the optional module that brings the referee, and Bob does not.
#[test]
fn a_portable_package_that_a_space_uses_for_some_is_there_for_them_alone() {
    const DUELS: &str = "community.ornj.server.script.duels.v1";
    const REFEREE: &str = "community.ornj.server.script.referee.v1";
    let referee = || {
        let manifest = format!(
            "id = '{REFEREE}'
             decides = ['visitor.command', 'visitor.trigger']
             attach = [{{ script = 'main.luau', to = 'space' }}, {{ script = 'guest.luau', to = 'visitors' }}]"
        );
        let main = "local hooks = require('sg.server.capability.double_hooks.v1')
             hooks.add_rules{ { block = true } }
             space.on('visitor.entered', function(event) print('entered', event.visitor.name) end)
             space.on('visitor.said', function(event)
                 print('heard', event.visitor.name)
                 for _, visitor in space.visitors() do
                     local name = visitor.name
                     print('rules', name, pcall(hooks.add_rules, { { block = true } }, visitor))
                     print('table', name, pcall(hooks.table, visitor, 'a.tab', 'b', function() end))
                     print('call', name, pcall(hooks.call, visitor, 'aim', {}, function() end))
                     print('attach', name, pcall(space.attach, 'more.luau', visitor))
                 end
             end)
             space.decide('visitor.command', function() return false end)";
        package(&[
            ("module.toml", &manifest),
            ("main.luau", main),
            ("guest.luau", "print('guest', script.target.name)"),
            ("more.luau", ""),
        ])
    };
    let run = |program: Program| {
        let (runtime, host) = start_with(program, Limits::default());
        let mut ana = visitor(1, "Ana");
        ana.supports.insert(DUELS.into());
        runtime.visitor_entered(ana, Value::Nil);
        enter(&runtime, 2, "Bob");
        let command = |visitor| {
            let data = json!({ "command": "aim", "tags": [], "args": {} });
            runtime.decide(event("visitor.command", Some(visitor), data))
        };
        let verdicts = [command(1), command(2)];
        runtime.event(event("visitor.said", Some(2), json!({})));
        runtime.event(event("visitor.said", Some(1), json!({})));
        let everyones = {
            let rules = host.rules.borrow();
            let mut everyones = rules.values().filter(|(_, set)| set.visitor.is_none());
            everyones.next().unwrap().1.modules.clone()
        };
        let asked: Vec<u64> = host.requests.borrow().values().map(|r| r.1).collect();
        (verdicts, everyones, asked, host.take_log().join("\n"))
    };

    let optional = [(REFEREE.into(), [DUELS.into()].into())].into();
    let (verdicts, everyones, asked, log) = run(program(vec![referee()]).with_optional(&optional));
    assert_eq!(verdicts, [Verdict::Refuse, Verdict::Proceed]);
    assert_eq!(everyones, Some([DUELS.to_owned()].into()));
    assert_eq!(asked, [1, 1]);
    for line in ["entered Ana", "guest Ana", "heard Ana"] {
        assert!(log.contains(line), "{log}");
    }
    for line in ["entered Bob", "guest Bob", "heard Bob"] {
        assert!(!log.contains(line), "{log}");
    }
    for way in ["rules", "table", "call", "attach"] {
        assert!(log.contains(&format!("{way} Ana true")), "{way}: {log}");
        assert!(log.contains(&format!("{way} Bob false")), "{way}: {log}");
    }

    // The same package is there for everyone where the space requires it.
    let (verdicts, everyones, _, log) = run(program(vec![referee()]));
    assert_eq!(verdicts, [Verdict::Refuse, Verdict::Refuse]);
    assert_eq!(everyones, None);
    for line in ["entered Bob", "guest Bob", "heard Bob", "rules Bob true"] {
        assert!(log.contains(line), "{log}");
    }
}

/// What packages tell and ask each other about a visitor is for the same packages as anything else
/// about that visitor. What is about nobody is for all of them.
#[test]
fn a_package_for_some_has_no_part_in_what_others_send_and_ask_about_the_rest() {
    let house = format!(
        "space.define('allowed', function() return 'house' end)
             space.on('visitor.said', function(event)
                 local who = event.visitor
                 for what, data in {{ about = {{ visitor = who }}, nobody = {{}} }} do
                     data.what = `{{what}} {{who.name}}`
                     space.emit('note', data)
                     print('allowed', data.what, space.ask('house/allowed', data))
                     print('score', data.what, space.ask('{MECHANICS}/score', data, 'default'))
                 end
             end)"
    );
    let house_manifest = "id = 'house'\nattach = [{ script = 'main.luau', to = 'space' }]";
    let house = package(&[("module.toml", house_manifest), ("main.luau", &house)]);
    let manifest = |is_bound: bool| {
        format!(
            "id = '{MECHANICS}'\norigin_bound = {is_bound}\ndecides = ['house/allowed']
             attach = [{{ script = 'main.luau', to = 'space' }}]"
        )
    };
    let main = "space.on('house/note', function(event) print('heard', event.data.what) end)
         space.on('house/*', function(event) print('matched', event.data.what) end)
         space.decide('house/allowed', function() return 'module' end)
         space.define('score', function() return 'module' end)";
    // The space uses it for some, its galaxy keeps it to itself, or it is there for everyone.
    for (is_bound, is_optional) in [(false, true), (true, false), (false, false)] {
        let manifest = manifest(is_bound);
        let module = package(&[("module.toml", &manifest), ("main.luau", main)]);
        let mut program = program(vec![house.clone(), module]);
        if is_optional {
            program =
                program.with_optional(&[(MECHANICS.into(), [MECHANICS.into()].into())].into());
        }
        let (runtime, host) = start_with(program, Limits::default());
        let mut ana = visitor(1, "Ana");
        ana.supports.insert(MECHANICS.into());
        runtime.visitor_entered(ana, Value::Nil);
        enter(&runtime, 2, "Bob");
        let is_for_all = !is_bound && !is_optional;
        for (id, name, has_it) in [(1, "Ana", true), (2, "Bob", is_for_all)] {
            runtime.event(event("visitor.said", Some(id), json!({})));
            let log = host.take_log();
            let has = |line: String| log.iter().any(|logged| logged.ends_with(&line));
            let case = format!("{is_bound} {is_optional}: {log:?}");
            for (what, takes_part) in [("about", has_it), ("nobody", true)] {
                assert_eq!(has(format!("heard {what} {name}")), takes_part, "{case}");
                assert_eq!(has(format!("matched {what} {name}")), takes_part, "{case}");
                let (allowed, score) = match takes_part {
                    true => ("module", "module"),
                    false => ("house", "default"),
                };
                assert!(has(format!("allowed {what} {name} {allowed}")), "{case}");
                assert!(has(format!("score {what} {name} {score}")), "{case}");
            }
        }
    }
}

/// An unrestricted decider cannot pass an unsupported visitor into a downstream optional package
/// through `next(data)` when the original question had no visitor.
#[test]
fn next_keeps_optional_packages_from_seeing_an_unsupported_visitor() {
    let house = format!(
        "local latest = nil
         space.on('visitor.said', function(event)
             latest = event.visitor
             print('score', latest.name, space.ask('{MECHANICS}/score', {{}}, 'default'))
         end)
         space.decide('{MECHANICS}/score', function(_, next)
             return next({{ visitor = latest }})
         end)"
    );
    let house_manifest = format!(
        "id = 'house'\ndecides = ['{MECHANICS}/score']\nattach = [{{ script = 'main.luau', to = 'space' }}]"
    );
    let house = package(&[("module.toml", &house_manifest), ("main.luau", &house)]);
    let module_main = "space.define('score', function(q)
         print('saw', q.visitor and q.visitor.name or 'none', q.data.visitor and q.data.visitor.name or 'none')
         return 'module'
     end)";
    for (is_bound, is_optional) in [(false, true), (true, false), (false, false)] {
        let manifest = format!(
            "id = '{MECHANICS}'\norigin_bound = {is_bound}\nattach = [{{ script = 'main.luau', to = 'space' }}]"
        );
        let module = package(&[("module.toml", &manifest), ("main.luau", module_main)]);
        let mut program = program(vec![house.clone(), module]);
        if is_optional {
            program =
                program.with_optional(&[(MECHANICS.into(), [MECHANICS.into()].into())].into());
        }
        let (runtime, host) = start_with(program, Limits::default());
        let mut ana = visitor(1, "Ana");
        ana.supports.insert(MECHANICS.into());
        runtime.visitor_entered(ana, Value::Nil);
        enter(&runtime, 2, "Bob");
        let is_for_all = !is_bound && !is_optional;
        for (id, name, has_it) in [(1, "Ana", true), (2, "Bob", is_for_all)] {
            runtime.event(event("visitor.said", Some(id), json!({})));
            let log = host.take_log();
            let has = |line: String| log.iter().any(|logged| logged.ends_with(&line));
            let case = format!("{is_bound} {is_optional}: {log:?}");
            assert_eq!(has(format!("saw {name} {name}")), has_it, "{case}");
            let expected = if has_it { "module" } else { "default" };
            assert!(has(format!("score {name} {expected}")), "{case}");
        }
    }
}

/// An unrestricted decider cannot swap an unsupported visitor for a supported one in `next(data)`
/// on a built-in decision, nor swap the object a question is already about.
#[test]
fn next_cannot_replace_the_visitor_or_object_of_a_question() {
    let house = "local scene = require('sg.shared.capability.scene.v1')
         local ana = nil
         local target = scene.spawn{ template = 'table.iff', name = 'Target', position = { x = 0, y = 0, z = 0 } }
         local decoy = scene.spawn{ template = 'table.iff', name = 'Decoy', position = { x = 1, y = 0, z = 0 } }
         space.on('visitor.entered', function(event)
             if event.visitor.name == 'Ana' then ana = event.visitor end
         end)
         space.decide('visitor.say', function(q, next)
             return next({ visitor = ana, text = q.data.text })
         end)
         space.decide('object.use', function(_, next)
             return next({ object = decoy })
         end)
         space.on('visitor.said', function()
             print('target-id', target.id)
         end)";
    let house_manifest =
        "id = 'house'\nrequires = ['sg.shared.capability.scene.v1']\ndecides = ['visitor.say', 'object.use']\nattach = [{ script = 'main.luau', to = 'space' }]";
    let house = package(&[("module.toml", house_manifest), ("main.luau", house)]);
    let module_main = "space.decide('visitor.say', function(q)
         print('module-say', q.visitor and q.visitor.name or 'none', q.data.text)
         return false
     end)
     space.decide('object.use', function(q)
         print('module-use', q.object and q.object.name or 'none')
         return false
     end)";
    for (is_bound, is_optional) in [(false, true), (true, false)] {
        let manifest = format!(
            "id = '{MECHANICS}'\norigin_bound = {is_bound}\ndecides = ['visitor.say', 'object.use']\nattach = [{{ script = 'main.luau', to = 'space' }}]"
        );
        let module = package(&[("module.toml", &manifest), ("main.luau", module_main)]);
        let order = [
            (
                "visitor.say".to_owned(),
                vec!["house".into(), MECHANICS.into()],
            ),
            (
                "object.use".to_owned(),
                vec!["house".into(), MECHANICS.into()],
            ),
        ]
        .into();
        let mut program = Program::new(vec![house.clone(), module], &order).unwrap();
        if is_optional {
            program =
                program.with_optional(&[(MECHANICS.into(), [MECHANICS.into()].into())].into());
        }
        let (runtime, host) = start_with(program, Limits::default());
        let mut ana = visitor(1, "Ana");
        ana.supports.insert(MECHANICS.into());
        runtime.visitor_entered(ana, Value::Nil);
        enter(&runtime, 2, "Bob");

        // Ana's own visitor handle matches the question, so the optional module still sees and refuses it.
        let ana_verdict = runtime.decide(event("visitor.say", Some(1), json!({ "text": "hi" })));
        assert_eq!(ana_verdict, Verdict::Refuse);
        let log = host.take_log();
        assert!(log.iter().any(|line| line.ends_with("module-say Ana hi")));

        // Replacing Bob with Ana in `next` fails instead of routing Bob's speech to the optional module.
        let bob_verdict = runtime.decide(event("visitor.say", Some(2), json!({ "text": "hello" })));
        assert_eq!(bob_verdict, Verdict::Proceed);
        let log = host.take_log();
        assert!(
            !log.iter().any(|line| line.contains("module-say")),
            "optional module must not see Bob's speech: {log:?}"
        );
        assert!(
            log.iter()
                .any(|line| line.contains("cannot change the visitor")),
            "expected rejection error in log: {log:?}"
        );

        // Replacing the question's object fails too, leaving the original object intact downstream.
        runtime.event(event("visitor.said", Some(1), json!({})));
        let target_id: u64 = host
            .take_log()
            .iter()
            .find_map(|line| line.split("target-id ").nth(1)?.parse().ok())
            .expect("target object id");
        let mut use_event = event("object.use", Some(1), json!({}));
        use_event.object = Some(target_id);
        let use_verdict = runtime.decide(use_event);
        assert_eq!(use_verdict, Verdict::Refuse);
        let log = host.take_log();
        assert!(
            log.iter()
                .any(|line| line.contains("cannot change the object")),
            "expected object rejection error in log: {log:?}"
        );
        assert!(
            log.iter().any(|line| line.ends_with("module-use Target")),
            "downstream decider must see the original Target object, not Decoy: {log:?}"
        );
    }
}

#[test]
fn only_a_module_of_a_galaxy_can_be_bound_to_one() {
    for id in [
        "house",
        "sg.server.script.lounge.v1",
        "community.ana.server.script.lounge.v1",
    ] {
        let error = manifest_error(&format!("id = '{id}'\norigin_bound = true"));
        assert!(error.contains("<galaxy>.server.script"), "{error}");
    }
    let both = "id = 'house'\nrequires = ['sg.server.script.a.v1']\nuses_optional = ['sg.server.script.a.v1']";
    let error = manifest_error(both);
    assert!(error.contains("both in `requires` and in `uses_optional`"));

    // What a script imports counts as required, unless the package says that it can do without.
    let imports = "local module = require('alpha.server.script.mechanics.v1')";
    let of = |manifest: &str| package(&[("module.toml", manifest), ("main.luau", imports)]);
    let required = of("id = 'house'");
    assert!(required.needs().requires.contains(&MECHANICS.into()));
    let optional = of(&format!("id = 'house'\nuses_optional = ['{MECHANICS}']"));
    assert!(optional.needs().requires.is_empty());
    assert!(optional.needs().optional.contains(&MECHANICS.into()));
}

#[test]
fn scripts_change_what_players_see_of_visitors_and_of_their_own_objects() {
    let shows = single(
        "shows",
        "local display = require('sg.shared.capability.gameplay_display.v1')
         local scene = require('sg.shared.capability.scene.v1')
         local droid = scene.spawn{ template = 'object/droid.iff', position = { x = 1, y = 0, z = 0 } }
         space.on('visitor.entered', function(event)
             local visitor = event.visitor
             display.set_attribute(visitor, 'shield', 5, 9)
             display.set_attribute(droid, 'health', 3)
             display.set_attribute(visitor, 'catch_kg', 3.5, 500, 'Catch in kg')
             display.clear_attribute(visitor, 'shield')
             display.set_state(visitor, 'burning', { label = 'On fire', seconds = 4 })
             display.clear_state(visitor, 'burning')
             display.fly_text(visitor, 'ouch', { color = 0xFF0000, to = visitor })
             display.fly_text(droid, 'bzzt')
             display.act{ actor = droid, target = visitor, animation = 'zap' }
             print(pcall(display.act, { target = visitor }))
             space.emit('look', { droid = droid })
         end)",
    );
    // Another package sees the droid, and cannot say how it is.
    let meddler = single(
        "meddler",
        "local display = require('sg.shared.capability.gameplay_display.v1')
         space.on('shows/look', function(event)
             print(pcall(display.set_attribute, event.data.droid, 'health', 0))
         end)",
    );
    let (runtime, host) = start(vec![shows, meddler]);
    enter(&runtime, 1, "Ana");
    let droid = *host.objects.borrow().keys().next().unwrap();
    assert_eq!(
        *host.shown.borrow(),
        [
            "Visitor(1) shield Some((5.0, Some(9.0)))".to_owned(),
            format!("Object({droid}) health Some((3.0, None))"),
            "Visitor(1) catch_kg Some((3.5, Some(500.0))) `Catch in kg`".into(),
            "Visitor(1) shield None".into(),
            "Visitor(1) burning true 4".into(),
            "Visitor(1) burning false 0".into(),
            "Visitor(1) `ouch` ff0000 Some([1])".into(),
            format!("Object({droid}) `bzzt` ffffff None"),
            format!("Object({droid}) zap Some(Visitor(1))"),
        ]
    );
    let log = host.take_log();
    assert!(log[0].contains("needs an `actor`"), "{log:?}");
    assert!(log[1].starts_with("meddler: false"), "{log:?}");
}

#[test]
fn what_is_for_who_has_just_left_does_nothing_and_what_is_wrong_still_fails() {
    let shows = single(
        "shows",
        "local display = require('sg.shared.capability.gameplay_display.v1')
         local scene = require('sg.shared.capability.scene.v1')
         local flight = require('sg.shared.capability.flight.v1')
         local ana, bob
         local droid = scene.spawn{ template = 'object/droid.iff', position = { x = 1, y = 0, z = 0 } }
         space.on('visitor.entered', function(event)
             if event.visitor.name == 'Ana' then ana = event.visitor else bob = event.visitor end
         end)
         space.on('visitor.said', function(event)
             print('about',
                 display.set_attribute(ana, 'health', 1), display.clear_attribute(ana, 'health'),
                 display.set_state(ana, 'burning'), display.clear_state(ana, 'burning'),
                 display.fly_text(ana, 'ouch'), display.act{ actor = ana },
                 display.act{ actor = bob, target = ana }, scene.animate(ana, 'dance'),
                 scene.play_sound('a.snd', { from = ana }), scene.play_effect('a.cef', { from = ana }),
                 flight.place(ana, { x = 1, y = 2, z = 3 }), flight.show_shot{ from = ana })
             print('for', scene.say(droid, 'hi', { to = ana }), scene.tell(ana, 'hi'),
                 display.fly_text(bob, 'ouch', { to = ana }), scene.play_sound('a.snd', { to = { ana } }))
             print('window', ana:open_window{ title = 'Hello', on_answer = print })
             print('others', scene.tell({ ana, bob }, 'hi'), scene.tell(nil, 'hi'), scene.tell({}, 'hi'),
                 scene.animate(bob, 'dance'), display.set_attribute(bob, 'health', 1),
                 bob:open_window{ title = 'Hello' } ~= nil)
             print('nobody', scene.say(droid, 'hi', { to = {} }), scene.animate(bob, 'dance', { to = {} }),
                 scene.play_sound('a.snd', { to = {} }), scene.play_effect('a.cef', { to = {} }),
                 display.fly_text(bob, 'ouch', { to = {} }), display.act{ actor = bob, to = {} },
                 flight.show_shot{ from = bob, to = {} })
             print(pcall(display.set_attribute, ana, 'health', 'full'))
             print(pcall(display.act, { target = ana }))
             print(pcall(scene.animate, ana, 'no such/../path'))
             print(pcall(ana.open_window, ana, { kind = 'balloon' }))
             for _ = 1, 100 do display.fly_text(ana, 'ouch') end
             display.fly_text(bob, 'too late')
         end)",
    );
    let limits = Limits {
        effects_burst: 60.0,
        effects_per_second: 0.0001,
        ..Limits::default()
    };
    let (runtime, host) = start_with(program(vec![shows]), limits);
    enter(&runtime, 1, "Ana");
    enter(&runtime, 2, "Bob");
    host.gone.borrow_mut().insert(1);
    runtime.event(event("visitor.said", Some(2), json!({})));
    let log = host.take_log();
    let no = " false";
    assert_eq!(log[0], format!("shows: about{}", no.repeat(12)));
    assert_eq!(log[1], format!("shows: for{}", no.repeat(4)));
    assert_eq!(log[2], "shows: window nil");
    assert_eq!(log[3], "shows: others true true true true true true");
    // Nobody it was for has left.
    assert_eq!(log[4], format!("shows: nobody{}", " true".repeat(7)));
    for (line, why) in log[5..9]
        .iter()
        .zip(["number", "`actor`", "not a path", "balloon"])
    {
        assert!(line.starts_with("shows: false"), "{line}");
        assert!(line.contains(why), "{line}");
    }
    // Showing it costs as much as ever.
    let shown = host.shown.borrow();
    assert!(!shown.iter().any(|shown| shown.contains("too late")));
    assert_eq!(host.windows.borrow().len(), 1);
}

#[test]
fn a_flood_of_rules_calls_and_displays_uses_up_what_a_package_can_do() {
    let limits = Limits {
        effects_burst: 5.0,
        effects_per_second: 0.0001,
        ..Limits::default()
    };
    for flood in [
        "display.set_attribute(event.visitor, 'health', number)",
        "display.fly_text(event.visitor, 'x')",
        "hooks.add_rules{}",
    ] {
        let script = format!(
            "local hooks = require('sg.server.capability.double_hooks.v1')
             local display = require('sg.shared.capability.gameplay_display.v1')
             space.on('visitor.said', function(event)
                 for number = 1, 100 do {flood} end
             end)"
        );
        let packages = Program::new([single("flood", &script)], &BTreeMap::new());
        let (runtime, host) = start_with(packages.unwrap(), limits);
        enter(&runtime, 1, "Ana");
        runtime.event(event("visitor.said", Some(1), json!({})));
        let done = host.shown.borrow().len() + host.rules.borrow().len();
        assert_eq!(done, 5, "{flood}");
    }
}

/// All that scripts can do outside of their sandbox. What asks something of an Origin Galaxy is about
/// the unsaved double, and none of it has a word for what a character owns.
#[test]
fn scripts_can_do_only_this_to_the_world() {
    let source = include_str!("../src/host.rs");
    let (_, host) = source.split_once("pub trait Host {").unwrap();
    let (host, _) = host.split_once("\n}").unwrap();
    let functions = host.lines().filter_map(|line| {
        let function = line.strip_prefix("    fn ")?;
        Some(function.split('(').next().unwrap())
    });
    assert_eq!(
        functions.collect::<Vec<_>>(),
        [
            // The time and chance, which a trial of a Space sets.
            "now",
            "unix_time",
            "random_seed",
            "presence",
            // The ship of a visit is one of the Space, not the one that the character owns.
            "flight",
            "place_flight",
            "show_shot",
            "open_window",
            "close_window",
            "placed",
            // How the scene is laid out, which a script can only read.
            "scene",
            "ground",
            "floor",
            "water",
            "distance",
            "spawn",
            "change_object",
            "move_object",
            "remove_object",
            "perform",
            "tell",
            "add_rules",
            "remove_rules",
            "ask_origin",
            "forget_request",
            "show_attribute",
            "show_state",
            "show_fly_text",
            "show_action",
            // What the space pins of each Origin Galaxy, which a script can only read.
            "catalogs",
            "runners",
            // A Runner changes shadows that nobody saves. What it proposes is for the space alone.
            "invoke",
            // Whether the space would take it, without a trace.
            "prepare",
            "commit",
            "commit_delta",
            "abort",
            "sync_shadow",
            "is_busy",
            "freeze_shadow",
            "reset_shadow",
            "release_shadow",
            // What a shadow begins with, which the space already shows, and what a client can be shown.
            "snapshot",
            "client_class",
            "can_show",
            "lasting",
            "unpresented",
            "present",
            "log",
            // The same, for what goes wrong in a script.
            "report",
        ]
    );
}
