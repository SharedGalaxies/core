//! Memory that scripts could take up outside of their Luau states, where their limit does not count it.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Duration;

use serde_json::json;
use sg_script::*;
use support::*;

/// Counts what each thread, and so each test, allocated and did not free yet.
struct Counting;

thread_local! {
    static HELD: Cell<isize> = const { Cell::new(0) };
    /// The most that was held at once.
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn count(bytes: isize) {
    let held = HELD.get() + bytes;
    HELD.set(held);
    PEAK.set(PEAK.get().max(held));
}

// SAFETY: everything is left to the allocator of the system.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        System.dealloc(memory, layout);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: isize = 1024 * 1024;

#[test]
fn a_kept_next_does_not_keep_the_question() {
    let manifest = "id = 'hoards'\ndecides = ['hoards/question']
                    attach = [{ script = 'main.luau', to = 'space' }]";
    let main = "
        local kept = {}
        local text = ('x'):rep(60000)
        space.define('question', function() return text end)
        space.decide('hoards/question', function(_, next)
            table.insert(kept, next)
            next()
        end)
        space.on('go', function() space.ask('hoards/question', text, text) end)
        space.on('report', function() print(#kept, pcall(kept[1])) end)";
    let hoards = package(&[("module.toml", manifest), ("main.luau", main)]);
    let limits = Limits {
        memory: 8 * 1024 * 1024,
        cpu_burst: Duration::from_secs(60),
        ..Limits::default()
    };
    let (runtime, host) = start_with(program(vec![hoards]), limits);
    let before = HELD.get();
    for _ in 0..500 {
        runtime.event(event("go", None, json!({})));
    }
    let held = HELD.get() - before;
    // The questions, defaults and answers come to 90 MB.
    assert!(held < 10 * MIB, "{held} bytes are still held");

    runtime.event(event("report", None, json!({})));
    let log = host.take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("hoards: 500 false"), "{log:?}");
    assert!(
        log[0].contains("only while the question is open"),
        "{log:?}"
    );
}

#[test]
fn stopping_a_script_again_and_again_queues_it_once() {
    let manifest = "id = 'stops'\nattach = [{ script = 'main.luau', to = 'space' }]";
    let main = "
        script.on_stop(function() print('main stops') end)
        local child = space.attach('child')
        space.on('stops/between', function() print('between') end)
        space.on('child', function()
            child:stop()
            space.emit('between')
            for _ = 1, 100000 do child:stop() end
        end)
        space.on('itself', function()
            for _ = 1, 100000 do script.stop() end
        end)";
    let child = "
        script.on_stop(function()
            for _ = 1, 100000 do script.stop() end
            print('child stops')
        end)";
    let stops = package(&[
        ("module.toml", manifest),
        ("main.luau", main),
        ("child.luau", child),
    ]);
    let minute = Duration::from_secs(60);
    let limits = Limits {
        call_time: minute,
        cpu_burst: minute,
        cycle_time: minute,
        ..Limits::default()
    };
    let (runtime, host) = start_with(program(vec![stops]), limits);
    // The second time, the child is gone already.
    for (name, expected) in [
        ("child", &["stops: child stops", "stops: between"][..]),
        ("child", &["stops: between"]),
        ("itself", &["stops: main stops"]),
        ("itself", &[]),
    ] {
        let before = HELD.get();
        PEAK.set(before);
        runtime.event(event(name, None, json!({})));
        let grown = PEAK.get() - before;
        assert_eq!(host.take_log(), expected, "{name}");
        // As many actions in the queue would come to more than 10 MB.
        assert!(grown < MIB, "{name}: {grown} bytes more were held");
    }
}

#[test]
fn a_script_takes_what_it_was_started_with_along() {
    let manifest = "id = 'starts'\nattach = [{ script = 'main.luau', to = 'space' }]";
    let main = "
        space.on('go', function()
            local text = ('x'):rep(60000)
            for _ = 1, 500 do space.attach('child', nil, text) end
        end)";
    let child = "space.on('report', function() print(#script.args) end)";
    let starts = package(&[
        ("module.toml", manifest),
        ("main.luau", main),
        ("child.luau", child),
    ]);
    let minute = Duration::from_secs(60);
    let limits = Limits {
        memory: 8 * 1024 * 1024,
        call_time: minute,
        cpu_burst: minute,
        cycle_time: minute,
        effects_burst: 2000.0,
        ..Limits::default()
    };
    let (runtime, host) = start_with(program(vec![starts]), limits);
    let before = HELD.get();
    runtime.event(event("go", None, json!({})));
    let held = HELD.get() - before;
    // The Luau state has the text once. A copy for each script would come to 30 MB.
    assert!(held < 10 * MIB, "{held} bytes are still held");

    runtime.event(event("report", None, json!({})));
    assert_eq!(host.take_log(), vec!["starts: 60000"; 500]);
}
