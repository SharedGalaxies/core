//! What a script cannot do, however hard it tries.

mod support;

use std::time::{Duration, Instant};

use serde_json::json;
use sg_script::*;
use support::*;

/// Runs a handler of `bad`, next to a well-behaved package. Returns what `bad` logged and how long all
/// of it took.
fn run(script: &str) -> (Vec<String>, Duration) {
    let bad = single("bad", &format!("space.on('go', function() {script} end)"));
    let good = "space.on('go', function() print('still here') end)";
    let (runtime, host) = start(vec![bad, single("good", good)]);
    let begun = Instant::now();
    runtime.event(event("go", None, json!({})));
    let took = begun.elapsed();
    let (good, bad): (Vec<_>, Vec<_>) = host
        .take_log()
        .into_iter()
        .partition(|line| line.starts_with("good"));
    assert_eq!(good, ["good: still here"], "after {script}");
    (bad, took)
}

#[test]
fn a_runaway_script_is_stopped() {
    for script in [
        "while true do end",
        "repeat until false",
        "for i = 1, math.huge do end",
        "local function f() return f() end f()",
        "while true do pcall(function() while true do end end) end",
        "xpcall(function() while true do end end, function() while true do end end)",
        "coroutine.wrap(function() while true do end end)()",
        "local t = setmetatable({}, { __index = function(t, k) return t[k + 1] end }) print(t[1])",
        "table.sort(table.create(100000, 1), function() while true do end end)",
        "('x'):rep(100000):gsub('x', function() while true do end end)",
        "for _ in function() return 1 end do end",
        "local s = ('a'):rep(200000) while true do s:find(('a'):rep(200) .. 'b', 1, true) end",
        "local s = ('a'):rep(200000) s:find('.-.-.-.-b')",
        "table.move({}, 1, 1e9, 2)",
    ] {
        let (log, took) = run(script);
        assert_eq!(log.len(), 1, "{script}: {log:?}");
        assert!(took < Duration::from_secs(2), "{script} took {took:?}");
    }
}

#[test]
fn a_script_that_eats_memory_is_stopped() {
    for script in [
        "local t = {} while true do t[#t + 1] = ('x'):rep(1e6) .. #t end",
        "local s = 'x' while true do s ..= s end",
        "local t = table.create(1e8, 0)",
        "buffer.create(1e9)",
        "local function f() local t = {} f() return t end f()",
        "local function f(...) return f(1, ...) end f()",
        "('x'):rep(1e9)",
        "local t = {} for i = 1, 1e9 do t[i] = coroutine.create(function() end) end",
    ] {
        let (log, took) = run(script);
        assert_eq!(log.len(), 1, "{script}: {log:?}");
        assert!(took < Duration::from_secs(2), "{script} took {took:?}");
    }
}

#[test]
fn a_package_survives_one_mistake_and_not_a_thousand() {
    let bad = "
        space.on('grow', function() local t = {} while true do t[#t + 1] = ('x'):rep(1e6) .. #t end end)
        space.on('spin', function() while true do end end)
        space.on('work', function() print('works') end)
        space.on('visitor.entered', function(e) e.visitor:open_window{ title = 'Bad' } end)";
    let good = "space.on('work', function() print('works') end)";
    let (runtime, host) = start(vec![single("bad", bad), single("good", good)]);
    enter(&runtime, 1, "Ana");
    let go = |name: &str| {
        runtime.event(event(name, None, json!({})));
        host.take_log()
    };
    assert_eq!(go("grow").len(), 1);
    assert_eq!(go("spin").len(), 1);
    assert_eq!(go("work"), ["bad: works", "good: works"]);
    assert_eq!(host.windows.borrow().len(), 1);

    let begun = Instant::now();
    let stopped = (0..1000).find_map(|_| {
        let log = go("spin");
        log.into_iter().find(|line| line.contains("is stopped"))
    });
    assert!(stopped.is_some());
    assert!(begun.elapsed() < Duration::from_secs(10));
    // Nothing is left of it, and the other package does not notice.
    assert_eq!(go("work"), ["good: works"]);
    assert_eq!(host.windows.borrow().len(), 0);
}

#[test]
fn a_flood_is_cut_off() {
    let flood = "
        space.on('go', function() while true do space.emit('again') end end)
        space.on('flood/again', function() space.emit('again') space.emit('again') end)";
    let (runtime, host) = start(vec![single("flood", flood)]);
    let begun = Instant::now();
    runtime.event(event("go", None, json!({})));
    assert!(begun.elapsed() < Duration::from_secs(10));
    assert!(host.log.borrow().len() < 1000);

    let attach = "script.on_stop(function() end) space.attach('main') space.attach('main')";
    let (_runtime, host) = start(vec![single("fork", attach)]);
    assert!(host.log.borrow().len() < 1000);

    let timers = "for i = 1, 1e5 do space.after(1, print) end";
    let limited = Runtime::start(
        program(vec![single("timers", timers)]),
        std::rc::Rc::new(Recorder::default()),
        Limits::default(),
        "s",
    );
    let error = limited.err().unwrap().to_string();
    assert!(error.contains("too many handlers"), "{error}");
}

#[test]
fn packages_that_keep_each_other_busy_are_cut_off() {
    let echo = |id: &str, other: &str| {
        let script = format!(
            "space.on('go', function() space.emit('ball') end)
             space.on('{other}/ball', function() space.emit('ball') end)
             space.on('after', function() print('goes on') end)"
        );
        single(id, &script)
    };
    // Neither package on its own does too much.
    let generous = Limits {
        effects_per_second: 1e9,
        effects_burst: 1e9,
        cpu_burst: Duration::from_secs(3600),
        ..Limits::default()
    };
    for limits in [
        Limits {
            cycle_time: Duration::from_secs(3600),
            ..generous
        },
        Limits {
            cycle_steps: usize::MAX,
            ..generous
        },
    ] {
        let packages = vec![echo("ping", "pong"), echo("pong", "ping")];
        let (runtime, host) = start_with(program(packages), limits);
        let begun = Instant::now();
        runtime.event(event("go", None, json!({})));
        assert!(begun.elapsed() < Duration::from_secs(10));
        let log = host.take_log();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(log[0].contains("too much at once"), "{log:?}");

        // Nothing is left over for the next time, and both packages still run.
        runtime.event(event("after", None, json!({})));
        assert_eq!(host.take_log(), ["ping: goes on", "pong: goes on"]);
    }
}

#[test]
fn what_belongs_to_the_departed_is_cleaned_up_even_after_a_cut_off() {
    let manifest = "id = \"props\"\nattach = [{ script = \"main.luau\", to = \"space\" }]";
    let main = "
        local scene = require('sg.shared.capability.scene.v1')
        local function spawn()
            return scene.spawn{ template = 'a.iff', position = { x = 0, y = 0, z = 0 }, script = 'prop' }
        end
        local prop = spawn()
        space.on('go', function()
            space.emit('again')
            space.emit('again')
            spawn()
            scene.remove(prop)
        end)
        space.on('props/again', function() space.emit('again') end)";
    let prop = "script.on_stop(function() print('stops') end)";
    let props = package(&[
        ("module.toml", manifest),
        ("main.luau", main),
        ("prop.luau", prop),
    ]);
    let limits = Limits {
        cycle_steps: 2,
        ..Limits::default()
    };
    let (runtime, host) = start_with(program(vec![props]), limits);
    runtime.event(event("go", None, json!({})));
    let log = host.take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].contains("too much at once"), "{log:?}");
    assert_eq!(log[1], "props: stops");
}

/// Time enough for any number of steps.
fn unhurried() -> Limits {
    let minute = Duration::from_secs(60);
    Limits {
        call_time: minute,
        cpu_burst: minute,
        cycle_time: minute,
        ..Limits::default()
    }
}

#[test]
fn questions_are_part_of_what_one_thing_can_lead_to() {
    let manifest = "id = 'asks'\ndecides = ['visitor.say', 'visitor.move', 'asks/count']
                    attach = [{ script = 'main.luau', to = 'space' }]";
    let main = "
        local asked = 0
        for _ = 1, 5000 do space.decide('visitor.say', function() asked += 1 end) end
        space.decide('visitor.say', function() return false end)

        space.define('count', function() asked += 1 return asked end)
        space.decide('asks/count', function(_, next) return next() end)
        local function ask_too_much()
            space.emit('later')
            while true do space.ask('asks/count') end
        end
        space.on('go', ask_too_much)
        space.decide('visitor.move', ask_too_much)
        space.on('asks/later', function() print('later') end)

        space.on('report', function() print(asked) asked = 0 end)";
    let asks = package(&[("module.toml", manifest), ("main.luau", main)]);
    let (runtime, host) = start_with(program(vec![asks]), unhurried());
    let asked = || {
        runtime.event(event("report", None, json!({})));
        host.take_log().pop().unwrap()
    };
    let steps = Limits::default().cycle_steps;

    // A chain of deciders. The last one, who would object, is not reached.
    let verdict = runtime.decide(event("visitor.say", None, json!({})));
    assert_eq!(verdict, Verdict::Proceed);
    let log = host.take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("too much at once"), "{log:?}");
    assert_eq!(asked(), format!("asks: {steps}"));

    // Questions of a handler, which was a step itself. Each takes a decider and the definition.
    runtime.event(event("go", None, json!({})));
    let log = host.take_log();
    assert!(
        !log.is_empty() && log.iter().all(|line| line.contains("too much at once")),
        "{log:?}"
    );
    assert_eq!(asked(), format!("asks: {}", (steps - 1) / 2));

    // The same goes for a decider, after which there is nothing left for the event that it sent.
    let verdict = runtime.decide(event("visitor.move", None, json!({})));
    assert_eq!(verdict, Verdict::Proceed);
    let log = host.take_log();
    assert!(
        !log.is_empty() && log.iter().all(|line| line.contains("too much at once")),
        "{log:?}"
    );
    assert_eq!(asked(), format!("asks: {}", (steps - 1) / 2));
}

#[test]
fn what_a_decider_removes_is_cleaned_up_even_if_no_steps_are_left() {
    let manifest = "id = 'props'\ndecides = ['visitor.move']
                    attach = [{ script = 'main.luau', to = 'space' }]";
    let main = "
        local scene = require('sg.shared.capability.scene.v1')
        local prop = scene.spawn{ template = 'a.iff', position = { x = 0, y = 0, z = 0 }, script = 'prop' }
        space.define('nothing', function() end)
        space.decide('visitor.move', function()
            scene.remove(prop)
            space.emit('later')
            while true do space.ask('props/nothing') end
        end)
        space.on('props/later', function() print('later') end)";
    let prop = "script.on_stop(function() print('stops') end)";
    let props = package(&[
        ("module.toml", manifest),
        ("main.luau", main),
        ("prop.luau", prop),
    ]);
    let (runtime, host) = start_with(program(vec![props]), unhurried());
    let verdict = runtime.decide(event("visitor.move", None, json!({})));
    assert_eq!(verdict, Verdict::Proceed);
    let log = host.take_log();
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(log[..2]
        .iter()
        .all(|line| line.contains("too much at once")));
    assert_eq!(log[2], "props: stops");
    assert!(host.objects.borrow().is_empty());
}

#[test]
fn text_is_measured_as_it_is_passed_on() {
    let run = |items: &str| {
        let open = format!("e.visitor:open_window{{ kind = 'list', items = {items} }}");
        let script = format!("space.on('go', function(e) {open} end)");
        let (runtime, host) = start(vec![single("test", &script)]);
        enter(&runtime, 1, "Ana");
        runtime.event(event("go", Some(1), json!({})));
        let opened = host.windows.borrow().len();
        (opened, host.take_log())
    };
    // Each byte that is not UTF-8 becomes three, and a number has as many as its digits.
    for (most, too_many) in [
        ("{ ('\\xff'):rep(20000) }", "{ ('\\xff'):rep(30000) }"),
        ("table.create(3000, 1 / 3)", "table.create(4000, 1 / 3)"),
    ] {
        assert_eq!(run(most), (1, vec![]), "{most}");
        let (opened, log) = run(too_many);
        assert_eq!(opened, 0, "{too_many}");
        assert!(log.len() == 1 && log[0].contains("too large"), "{log:?}");
    }

    let emit = "space.on('go', function() space.emit('all', DATA) end)
                space.on('test/all', function() print('arrives') end)";
    for (data, arrives) in [
        ("{ ('\\xff'):rep(20000) }", true),
        ("{ ('\\xff'):rep(30000) }", false),
        ("{ [('\\xff'):rep(30000)] = 1 }", false),
    ] {
        let (runtime, host) = start(vec![single("test", &emit.replace("DATA", data))]);
        runtime.event(event("go", None, json!({})));
        let log = host.take_log();
        assert_eq!(log == ["test: arrives"], arrives, "{data}: {log:?}");
        assert_eq!(log[0].contains("too large"), !arrives, "{data}: {log:?}");
    }
}

#[test]
fn one_long_text_named_many_times_is_not_copied_each_time() {
    // Each of these would come to 10 GB.
    let texts = "local text = ('x'):rep(100000) local many = table.create(100000, text)";
    for (call, message) in [
        (
            "e.visitor:open_window{ kind = 'list', items = many }",
            "too large",
        ),
        (
            "e.visitor:open_window{ kind = 'list', items = table.create(100000, 'x') }",
            "too large",
        ),
        ("e.visitor:open_window{ prompt = text }", "too large"),
        (
            "require('sg.shared.capability.scene.v1').tell(table.create(100000, e.visitor), 'x')",
            "too large",
        ),
        (
            "require('sg.shared.capability.scene.v1').tell(nil, text)",
            "too large",
        ),
        ("space.on(text .. '*', print)", "too large"),
        ("space.on(('x'):rep(1000) .. '*', print)", "128 bytes"),
        ("space.emit('all', many)", "too large"),
    ] {
        let script = format!("space.on('go', function(e) {texts} {call} end)");
        let (runtime, host) = start(vec![single("copies", &script)]);
        enter(&runtime, 1, "Ana");
        let begun = Instant::now();
        runtime.event(event("go", Some(1), json!({})));
        assert!(begun.elapsed() < Duration::from_secs(2), "{call}");
        let log = host.take_log();
        assert!(
            log.len() == 1 && log[0].contains(message),
            "{call}: {log:?}"
        );
        assert!(host.windows.borrow().is_empty());
    }

    // What is only for reading is cut short.
    let print = format!("{texts} print(text) print(table.unpack(many, 1, 5000))");
    let begun = Instant::now();
    let (_runtime, host) = start(vec![single("prints", &print)]);
    assert!(begun.elapsed() < Duration::from_secs(2));
    let lengths: Vec<usize> = host.take_log().iter().map(String::len).collect();
    assert_eq!(lengths, ["prints: ".len() + 2000; 2]);
}

#[test]
fn there_is_no_way_out() {
    let script = "
        for _, name in { 'io', 'os', 'debug', 'package', 'loadstring', 'load', 'dofile', 'getfenv',
                         'setfenv', 'newproxy', 'collectgarbage', 'gcinfo', '_G' } do
            local environment = getmetatable('').__index
            if environment[name] then print('found', name) end
        end
        print(io, os, debug, package, loadstring, getfenv, setfenv, newproxy, collectgarbage, _G)
        print(pcall(function() string.rep = nil end))
        print(pcall(function() space.id = 'other' end))
        print(pcall(function() getmetatable('').__index = nil end))
        print(pcall(function() require('/etc/passwd') end))";
    let error = Package::from_files(
        [
            ("module.toml".to_owned(), "id = 'a'".to_owned()),
            ("a.luau".to_owned(), script.to_owned()),
        ]
        .into(),
    );
    assert!(error.unwrap_err().to_string().contains("/etc/passwd"));

    let script = script.replace("require('/etc/passwd')", "local r = {} r.x.y = 1");
    let (_runtime, host) = start(vec![single("a", &script)]);
    let log = host.take_log();
    assert_eq!(log[0], format!("a: {}", ["nil"; 10].join(" ")));
    assert_eq!(log.len(), 5);
    assert!(log[1..].iter().all(|line| line.starts_with("a: false")));
}

#[test]
fn packages_do_not_share_variables() {
    let writer = "
        shared = 1
        string.mine = nil
        space.define('table', function() return { secret = 1 } end)";
    let writer = writer.replace("string.mine = nil", "");
    let reader = "
        space.on('go', function()
            print(shared)
            local a = space.ask('writer/table')
            a.secret = 2
            print(space.ask('writer/table').secret)
        end)";
    let (runtime, host) = start(vec![single("writer", &writer), single("reader", reader)]);
    runtime.event(event("go", None, json!({})));
    assert_eq!(host.take_log(), ["reader: nil", "reader: 1"]);
}

#[test]
fn an_object_belongs_to_the_package_that_made_it() {
    let maker = "
        local scene = require('sg.shared.capability.scene.v1')
        local thing = scene.spawn{ template = 'a.iff', position = { x = 0, y = 0, z = 0 } }
        space.define('thing', function() return thing end)";
    let thief = "
        local scene = require('sg.shared.capability.scene.v1')
        space.on('go', function()
            local thing = space.ask('maker/thing')
            print(thing:position().x, pcall(scene.remove, thing))
        end)";
    let (runtime, host) = start(vec![single("maker", maker), single("thief", thief)]);
    runtime.event(event("go", None, json!({})));
    let log = host.take_log();
    assert!(log[0].contains("belongs to another package"), "{log:?}");
    assert_eq!(host.objects.borrow().len(), 1);
}

#[test]
fn what_comes_of_a_timer_shares_the_time_of_the_timers() {
    let manifest = "id = 'slow'\nattach = [{ script = 'main.luau', to = 'space' }]";
    let main = "
        local scene = require('sg.shared.capability.scene.v1')
        local place = { x = 0, y = 0, z = 0 }
        local prop = scene.spawn{ template = 'a.iff', position = place, script = 'prop' }
        local function work(seconds)
            local begun = space.time()
            while space.time() - begun < seconds do end
        end
        for _ = 1, 8 do
            space.on('slow/tick', function() print('begins') work(0.04) end)
        end
        space.after(0, function() space.emit('tick') scene.remove(prop) end)
        space.after(0.05, function() print('next') end)
        space.on('after', function() work(0.04) print('goes on') end)";
    // Long enough to be cut off if it had to share that time as well.
    let prop = "
        script.on_stop(function()
            local sum = 0
            for i = 1, 10000 do sum += math.sqrt(i) end
            print('stops')
        end)";
    let slow = package(&[
        ("module.toml", manifest),
        ("main.luau", main),
        ("prop.luau", prop),
    ]);
    let (runtime, host) = start(vec![slow]);
    let begun = Instant::now();
    runtime.run_timers(begun);
    let took = begun.elapsed();
    let log = host.take_log();
    // The handlers alone would take 320 ms.
    assert!(took < Duration::from_millis(300), "{took:?}: {log:?}");
    let count = |text: &str| log.iter().filter(|line| line.contains(text)).count();
    assert!((1..8).contains(&count("begins")), "{log:?}");
    // One is cut off in the middle, unless the time was over between two of them.
    assert!(count("takes too long") <= 1, "{log:?}");
    assert_eq!(count("too much at once"), 1, "{log:?}");
    // What is gone is still cleaned up, with all the time that this may take.
    assert_eq!(log.last().unwrap(), "slow: stops");
    assert!(host.objects.borrow().is_empty());

    // Whatever comes next has its own time.
    runtime.event(event("after", None, json!({})));
    assert_eq!(host.take_log(), ["slow: goes on"]);
    runtime.run_timers(begun + Duration::from_secs(1));
    assert_eq!(host.take_log(), ["slow: next"]);
}

#[test]
fn a_timer_is_not_begun_with_little_time_left() {
    // Two of them fit into the time for timers. The third one would be cut off.
    let slow = "
        for _ = 1, 3 do
            space.after(0, function()
                local begun = space.time()
                while space.time() - begun < 0.02 do end
                print('done')
            end)
        end";
    let (runtime, host) = start(vec![single("slow", slow)]);
    while runtime.next_timer().is_some() {
        runtime.run_timers(Instant::now());
    }
    assert_eq!(host.take_log(), ["slow: done"; 3]);
}

#[test]
fn what_a_script_does_at_the_start_is_one_thing_that_happens() {
    let script = |id: &str, ask: &str| {
        let script = format!(
            "space.define('one', function() return 1 end)
             space.on('{id}/later', function() print('later') end)
             {ask}
             space.emit('later')"
        );
        single(id, &script)
    };
    let limits = Limits {
        cycle_steps: 1,
        ..Limits::default()
    };
    let packages = vec![
        script("asks", "print(space.ask('asks/one'))"),
        script("other", ""),
    ];
    let (_runtime, host) = start_with(program(packages), limits);
    let log = host.take_log();
    // Its only step went to the question. The other script has its own.
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log[0], "asks: 1");
    assert!(
        log[1].starts_with("asks: ") && log[1].contains("too much at once"),
        "{log:?}"
    );
    assert_eq!(log[2], "other: later");
}

#[test]
fn events_left_over_from_a_cut_off_cost_next_to_nothing() {
    let manifest = "id = 'flood'\nattach = [{ script = 'main.luau', to = 'space' }]";
    let main = "
        local scene = require('sg.shared.capability.scene.v1')
        local place = { x = 0, y = 0, z = 0 }
        for _ = 1, 8000 do space.on('flood/tick', function() print('ticks') end) end
        local prop = scene.spawn{ template = 'a.iff', position = place, script = 'prop' }
        space.after(0, function()
            for _ = 1, 900 do space.emit('tick') end
            scene.remove(prop)
            while true do end
        end)
        space.on('go', function()
            for _ = 1, 900 do space.emit('tick') end
        end)";
    let prop = "script.on_stop(function() print('stops') end)";
    let flood = package(&[
        ("module.toml", manifest),
        ("main.luau", main),
        ("prop.luau", prop),
    ]);
    let limits = Limits {
        // Enough to set up this many handlers in one call, on a busy machine as well.
        call_time: Duration::from_millis(250),
        effects_burst: 1e9,
        cycle_steps: 1,
        ..Limits::default()
    };
    let (runtime, host) = start_with(program(vec![flood]), limits);

    // The timer uses up the time, and still has its step.
    let begun = Instant::now();
    runtime.run_timers(begun);
    let took = begun.elapsed();
    let log = host.take_log();
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(log[0].contains("takes too long"), "{log:?}");
    assert!(log[1].contains("too much at once"), "{log:?}");
    assert_eq!(log[2], "flood: stops");
    // To look for the handlers of each event would take seconds.
    assert!(took < Duration::from_secs(1), "{took:?}");

    // This handler uses up the steps, and hardly any time.
    let begun = Instant::now();
    runtime.event(event("go", None, json!({})));
    let took = begun.elapsed();
    let log = host.take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("too much at once"), "{log:?}");
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn a_script_that_is_slow_to_start_takes_no_time_from_the_others() {
    let quick = "
        space.on('quick/ready', function() print('ready') end)
        space.emit('ready')";
    let slow = "
        local begun = space.time()
        while space.time() - begun < 0.4 do end";
    let limits = Limits {
        call_time: Duration::from_secs(10),
        cpu_burst: Duration::from_secs(10),
        cycle_time: Duration::from_millis(100),
        ..Limits::default()
    };
    let packages = vec![single("quick", quick), single("slow", slow)];
    let (_runtime, host) = start_with(program(packages), limits);
    assert_eq!(host.take_log(), ["quick: ready"]);
}

#[test]
fn a_package_that_is_stopped_at_the_start_takes_no_time_from_the_others() {
    let hog = "
        local place = { x = 0, y = 0, z = 0 }
        require('sg.shared.capability.scene.v1').spawn{ template = 'a.iff', position = place }";
    let last = "
        print('starts')
        space.on('last/ready', function() print('ready') end)
        space.emit('ready')";
    let limits = Limits {
        call_time: Duration::from_secs(10),
        cpu_burst: Duration::from_millis(100),
        cycle_time: Duration::from_millis(100),
        ..Limits::default()
    };
    let host = std::rc::Rc::new(Recorder::default());
    // The package uses up more than it may, and to clean up after it takes longer than a cycle may.
    host.spawn_time.set(Duration::from_millis(400));
    host.removal_time.set(Duration::from_millis(400));
    let program = program(vec![single("hog", hog), single("last", last)]);
    let _runtime = Runtime::start(program, host.clone(), limits, "s").unwrap();
    let log = host.take_log();
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(log[0].starts_with("hog: is stopped"), "{log:?}");
    assert_eq!(log[1..], ["last: starts", "last: ready"]);
    assert!(host.objects.borrow().is_empty());
}

#[test]
fn a_package_that_is_stopped_at_the_start_starts_no_more_scripts() {
    let manifest = "id = 'hog'\nattach = [
        { script = 'first.luau', to = 'space' },
        { script = 'second.luau', to = 'space' },
        { script = 'greets.luau', to = 'visitors' },
    ]";
    let first = "
        local place = { x = 0, y = 0, z = 0 }
        require('sg.shared.capability.scene.v1').spawn{ template = 'a.iff', position = place }";
    let hog = package(&[
        ("module.toml", manifest),
        ("first.luau", first),
        ("second.luau", "print('starts')"),
        ("greets.luau", "print('starts')"),
    ]);
    let healthy = |id: &str, event: &str| {
        let script =
            format!("print('starts') space.on('{event}', function() print('{event}') end)");
        single(id, &script)
    };
    let limits = Limits {
        call_time: Duration::from_secs(10),
        cpu_burst: Duration::from_millis(100),
        cycle_steps: 1,
        ..Limits::default()
    };
    let host = std::rc::Rc::new(Recorder::default());
    host.spawn_time.set(Duration::from_millis(400));
    let packages = vec![
        healthy("before", "go"),
        hog,
        healthy("later", "visitor.entered"),
    ];
    let runtime = Runtime::start(program(packages), host.clone(), limits, "s").unwrap();
    let log = host.take_log();
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log[0], "before: starts");
    assert!(log[1].starts_with("hog: is stopped"), "{log:?}");
    assert_eq!(log[2], "later: starts");
    assert!(host.objects.borrow().is_empty());

    runtime.event(event("go", None, json!({})));
    assert_eq!(host.take_log(), ["before: go"]);
    // Nor do they start with a visitor, which would use up the only step.
    for visit_id in 1..=2 {
        enter(&runtime, visit_id, "Ana");
        assert_eq!(host.take_log(), ["later: visitor.entered"]);
    }
}

/// Starts packages of which any that spawns an object uses up all the CPU time that it may.
fn start_with_costly_spawns(
    program: Program,
    cycle_steps: usize,
) -> (Runtime, std::rc::Rc<Recorder>) {
    let limits = Limits {
        cpu_burst: Duration::from_millis(100),
        cycle_steps,
        ..unhurried()
    };
    let (runtime, host) = start_with(program, limits);
    host.spawn_time.set(Duration::from_millis(400));
    (runtime, host)
}

const SPAWN: &str = "require('sg.shared.capability.scene.v1').spawn{
    template = 'a.iff', position = { x = 0, y = 0, z = 0 } }";

#[test]
fn a_package_that_is_stopped_during_an_event_takes_no_steps_from_the_others() {
    let hog = format!(
        "space.on('go', function() {SPAWN} end)
         space.on('go', function() print('goes') end)"
    );
    let healthy = "space.on('go', function() print('goes') end)";
    let packages = vec![single("hog", &hog), single("healthy", healthy)];
    // One for the first handler of the hog, and one for the healthy package.
    let (runtime, host) = start_with_costly_spawns(program(packages), 2);

    runtime.event(event("go", None, json!({})));
    let log = host.take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0], "healthy: goes");
    assert!(log[1].starts_with("hog: is stopped"), "{log:?}");

    runtime.event(event("go", None, json!({})));
    assert_eq!(host.take_log(), ["healthy: goes"]);
}

#[test]
fn a_package_that_is_stopped_during_a_question_takes_no_steps_from_the_others() {
    let decides = |id: &str, script: &str| {
        let manifest = format!(
            "id = '{id}'\ndecides = ['visitor.say']
             attach = [{{ script = 'main.luau', to = 'space' }}]"
        );
        package(&[("module.toml", &manifest), ("main.luau", script)])
    };
    let hog = format!(
        "space.decide('visitor.say', function() {SPAWN} end)
         space.decide('visitor.say', function() print('decides') end)"
    );
    let healthy = "space.decide('visitor.say', function() return false end)";
    let packages = [decides("hog", &hog), decides("healthy", healthy)];
    let order = ["hog".to_owned(), "healthy".to_owned()].into();
    let order = [("visitor.say".to_owned(), order)].into();
    let program = Program::new(packages, &order).unwrap();
    // One for the first decider of the hog, and one for the healthy package.
    let (runtime, host) = start_with_costly_spawns(program, 2);

    let question = || event("visitor.say", None, json!({}));
    assert_eq!(runtime.decide(question()), Verdict::Refuse);
    let log = host.take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("hog: is stopped"), "{log:?}");

    assert_eq!(runtime.decide(question()), Verdict::Refuse);
    assert_eq!(host.take_log(), [""; 0]);
}

#[test]
fn a_question_whose_package_is_stopped_meanwhile_has_no_answer() {
    let manifest = "id = 'hog'\ndecides = ['hog/price']
                    attach = [{ script = 'main.luau', to = 'space' }]";
    let main = format!(
        "space.define('price', function() return 1 end)
         space.decide('hog/price', function() {SPAWN} end)"
    );
    let hog = package(&[("module.toml", manifest), ("main.luau", &main)]);
    let asks = "
        space.on('go', function()
            print(pcall(space.ask, 'hog/price', nil, 'default'))
            space.emit('later')
        end)
        space.on('asks/later', function() print('later') end)";
    // One each for the handler, the decider and the event that comes after.
    let program = program(vec![hog, single("asks", asks)]);
    let (runtime, host) = start_with_costly_spawns(program, 3);

    runtime.event(event("go", None, json!({})));
    let log = host.take_log();
    assert_eq!(log.len(), 3, "{log:?}");
    // Whoever asked is told, and does not get the default.
    assert!(
        log[0].starts_with("asks: false") && log[0].contains("`hog` has been stopped"),
        "{log:?}"
    );
    assert!(log[1].starts_with("hog: is stopped"), "{log:?}");
    assert_eq!(log[2], "asks: later");
}

#[test]
fn a_list_with_other_keys_or_a_gap_is_turned_down() {
    for call in [
        "e.visitor:open_window{ kind = 'list', items = { [0] = 'a', 'b' } }",
        "e.visitor:open_window{ kind = 'list', items = { 'a', nil, 'c' } }",
        "scene.tell({ [0] = e.visitor }, 'x')",
        "scene.tell({ e.visitor, nil, e.visitor }, 'x')",
        "scene.play_sound('a.snd', { to = { [0] = e.visitor, e.visitor } })",
    ] {
        let script = format!(
            "local scene = require('sg.shared.capability.scene.v1')
             space.on('go', function(e) {call} end)"
        );
        let (runtime, host) = start(vec![single("test", &script)]);
        enter(&runtime, 1, "Ana");
        runtime.event(event("go", Some(1), json!({})));
        let log = host.take_log();
        assert!(
            log.len() == 1 && log[0].contains("without a gap"),
            "{call}: {log:?}"
        );
        assert!(host.windows.borrow().is_empty(), "{call}");
        assert!(host.told.borrow().is_empty(), "{call}");
        assert!(host.performances.borrow().is_empty(), "{call}");
    }
}

#[test]
fn an_event_that_nothing_can_come_of_is_reported() {
    let script = "space.on('go', function() print('goes') end)";
    let limits = Limits {
        cycle_steps: 0,
        ..Limits::default()
    };
    let (runtime, host) = start_with(program(vec![single("quiet", script)]), limits);
    assert_eq!(host.take_log(), [""; 0]);
    // No script has run by then, so it is nobody's in particular.
    for _ in 0..2 {
        runtime.event(event("go", None, json!({})));
        let log = host.take_log();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(
            log[0].starts_with("space: ") && log[0].contains("too much at once"),
            "{log:?}"
        );
    }
}
