//! What scripts see: the globals `space` and `script`, visitors, objects, and the Capabilities.

mod display;
mod flight;
mod hooks;
pub(super) mod origin;

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use mlua::{
    AnyUserData, Function, Lua, MetaMethod, Table, UserData, UserDataFields, UserDataMethods,
};
use sg_modules::{
    RequirementId, SYS_DOUBLE_HOOKS_V1, SYS_FLIGHT_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1,
};
use sg_proto::Rotation;

use super::registry::Kind;
use super::{Action, Event, Inner, Object, Target, MAX_LOG_CHARS};
use crate::host::{
    Change, HostError, Performance, Performer, Place, SceneKind, Spawn, Subject, Window,
    WindowAnswer, WindowKind,
};
use crate::package::{File, Import};
use crate::value::{Handle, Held, Room, Text, Value};

/// Names of tables in the registry of each Luau state, which scripts cannot reach.
const GLOBALS: &str = "sg.globals";
const SCENE: &str = "sg.scene";
const HOOKS: &str = "sg.hooks";
const DISPLAY: &str = "sg.display";
const FLIGHT: &str = "sg.flight";
/// Visitors and objects by [`key`], so that a script always gets the same one.
const HANDLES: &str = "sg.handles";
const STATES: &str = "sg.states";
/// What each file returned, or `false` while it runs.
const LOADED: &str = "sg.loaded";
/// Symbols of Catalogs by their full name, so that a script always gets the same one.
const SYMBOLS: &str = "sg.symbols";

const MAX_NAME_BYTES: usize = 128;
const MIN_REPEAT: f64 = 0.05;
const MAX_DELAY: f64 = 30.0 * 24.0 * 3600.0;

type Result<T> = mlua::Result<T>;

fn fail<T>(message: impl std::fmt::Display) -> Result<T> {
    Err(mlua::Error::runtime(message))
}

/// The runtime that a Luau state belongs to.
struct Home {
    inner: Weak<Inner>,
    vm: usize,
}

/// The script that is running, on whose behalf a function was called.
struct Here {
    inner: Rc<Inner>,
    vm: usize,
    instance: u64,
}

impl Here {
    fn of(lua: &Lua) -> Result<Self> {
        let home = lua.app_data_ref::<Home>();
        let found = home.and_then(|home| Some((home.inner.upgrade()?, home.vm)));
        let Some((inner, vm)) = found else {
            return fail("the space is closed");
        };
        let instance = inner.frames.borrow().last().map(|frame| frame.instance);
        let Some(instance) = instance else {
            return fail("no script is running");
        };
        debug_assert_eq!(inner.frames.borrow().last().map(|frame| frame.vm), Some(vm));
        Ok(Self {
            inner,
            vm,
            instance,
        })
    }

    fn package(&self) -> &str {
        &self.inner.program.packages[self.vm].id
    }

    /// Counts something that costs others work.
    fn spend_effect(&self) -> Result<()> {
        let now = self.inner.host.now();
        if self.inner.vms[self.vm].effects.take(1.0, now) {
            return Ok(());
        }
        self.inner.cut_short();
        fail("the package does too much at once")
    }

    /// Whether something was done that is for `audience`, if it is for some only. It was not if the
    /// visitor it is about has left, or everyone it is for. What is for an empty list is for nobody
    /// who could have left, so it was done. Anything else that is wrong is raised.
    fn was_done(
        &self,
        done: std::result::Result<(), HostError>,
        audience: Option<&[u64]>,
    ) -> Result<bool> {
        match done {
            Ok(()) => Ok(match audience {
                Some(ids) if !ids.is_empty() => {
                    ids.iter().any(|id| self.inner.host.presence(*id).is_some())
                }
                _ => true,
            }),
            Err(HostError::Gone) => Ok(false),
            Err(error) => fail(error),
        }
    }

    /// Checks that the package has to do with a visitor.
    fn check_reach(&self, visitor: u64) -> Result<()> {
        if self.inner.reaches(self.vm, Some(visitor)) {
            return Ok(());
        }
        fail(format!(
            "the visitor's galaxy does not support `{}`, or not all that it needs",
            self.package()
        ))
    }

    fn check_running(&self) -> Result<()> {
        let state = self.inner.state.borrow();
        match state.instances.get(&self.instance) {
            Some(instance) if !instance.stopping => Ok(()),
            _ => fail("the script has stopped"),
        }
    }

    /// Sets something up that lasts as long as the running script.
    fn register(&self, kind: Kind, function: Option<Function>) -> Result<Registered> {
        self.check_running()?;
        self.check_room()?;
        let mut state = self.inner.state.borrow_mut();
        let id = state.registry.add(self.vm, self.instance, kind, function);
        Ok(Registered { id })
    }

    fn check_room(&self) -> Result<()> {
        let count = self.inner.state.borrow().registry.count(self.vm);
        if count >= self.inner.limits.max_handlers {
            return fail("the package has too many handlers, timers and windows");
        }
        Ok(())
    }

    fn on(&self, name: String, about: Option<Handle>, function: Function) -> Result<Registered> {
        checked_name(&name)?;
        self.register(Kind::Event { name, about }, Some(function))
    }

    fn decide(
        &self,
        question: String,
        about: Option<Handle>,
        function: Function,
    ) -> Result<Registered> {
        if !self.inner.program.packages[self.vm]
            .decides
            .contains(&question)
        {
            return fail(format!(
                "`{question}` is not in the `decides` list of `{}`",
                self.package()
            ));
        }
        self.register(Kind::Decider { question, about }, Some(function))
    }

    fn attach(&self, script: &str, target: Target, args: Value) -> Result<u64> {
        let package = &self.inner.program.packages[self.vm];
        let Some(path) = package.find_script(script) else {
            return fail(format!("`{}` has no script `{script}`", package.id));
        };
        if let Target::Attached(Handle::Visitor(visitor)) = target {
            self.check_reach(visitor)?;
        }
        self.spend_effect()?;
        let parent = Some(self.instance);
        let id = self
            .inner
            .add_instance(self.vm, &path, target, args, parent)?;
        self.inner.queue(Action::Start(id));
        Ok(id)
    }
}

fn checked_name(name: &str) -> Result<&str> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return fail(format!("a name has 1 to {MAX_NAME_BYTES} bytes"));
    }
    Ok(name)
}

fn key(handle: Handle) -> String {
    match handle {
        Handle::Visitor(id) => format!("visitor {id}"),
        Handle::Object(id) => format!("object {id}"),
    }
}

/// The script's object for a visitor or object. It is the same each time, until that is gone.
fn handle_value(inner: &Inner, lua: &Lua, handle: Handle) -> Result<mlua::Value> {
    let handles: Table = lua.named_registry_value(HANDLES)?;
    let key = key(handle);
    let known: mlua::Value = handles.raw_get(key.as_str())?;
    if !known.is_nil() {
        return Ok(known);
    }
    let (visitor, exists) = {
        let state = inner.state.borrow();
        match handle {
            Handle::Visitor(id) => {
                let visitor = state.visitors.get(&id).cloned();
                let exists = visitor.is_some();
                (visitor, exists)
            }
            Handle::Object(id) => (None, state.objects.contains_key(&id)),
        }
    };
    let value = lua.create_userdata(Held { handle, visitor })?;
    if exists {
        handles.raw_set(key, &value)?;
    }
    Ok(mlua::Value::UserData(value))
}

/// Drops what a package remembers of a visitor or object.
pub(super) fn forget(lua: &Lua, handle: Handle) {
    for table in [HANDLES, STATES] {
        if let Ok(table) = lua.named_registry_value::<Table>(table) {
            let _ = table.raw_set(key(handle), mlua::Value::Nil);
        }
    }
}

fn to_lua(inner: &Inner, lua: &Lua, value: &Value) -> Result<mlua::Value> {
    value.to_lua(lua, &|handle| handle_value(inner, lua, handle))
}

fn place_table(lua: &Lua, place: Place) -> Result<Table> {
    let table = lua.create_table()?;
    table.raw_set("cell", place.cell)?;
    table.raw_set("x", place.x)?;
    table.raw_set("y", place.y)?;
    table.raw_set("z", place.z)?;
    table.raw_set("yaw", place.yaw)?;
    if let Some(rotation) = place.rotation {
        set_rotation(&table, rotation)?;
    }
    Ok(table)
}

const ROTATION: [&str; 4] = ["qx", "qy", "qz", "qw"];

fn parts_of(Rotation { x, y, z, w }: Rotation) -> [f32; 4] {
    [x, y, z, w]
}

fn set_rotation(table: &Table, rotation: [f32; 4]) -> Result<()> {
    let mut parts = ROTATION.into_iter().zip(rotation);
    parts.try_for_each(|(name, part)| table.raw_set(name, part))
}

/// Reads a quaternion, or else the angles `yaw`, `pitch` and `roll` if they are more than a yaw.
fn read_rotation(table: &Table) -> Result<Option<Rotation>> {
    let angle = |name: &str| Ok::<_, mlua::Error>(table.get::<Option<f32>>(name)?.unwrap_or(0.0));
    let parts = ROTATION.map(|name| table.get::<Option<f32>>(name));
    let [x, y, z, w] = parts;
    let rotation = match (x?, y?, z?, w?) {
        (Some(x), Some(y), Some(z), Some(w)) => Rotation { x, y, z, w },
        (None, None, None, None) => {
            let (yaw, pitch, roll) = (angle("yaw")?, angle("pitch")?, angle("roll")?);
            if pitch == 0.0 && roll == 0.0 {
                return Ok(None);
            }
            Rotation::from_angles(yaw, pitch, roll)
        }
        _ => return fail("a rotation needs all of `qx`, `qy`, `qz` and `qw`"),
    };
    match rotation.normalized() {
        Some(rotation) => Ok(Some(rotation)),
        None => fail("a rotation is a quaternion with a length of 1"),
    }
}

/// Reads where something is. Without a `y` it is on the floor there.
fn read_place(lua: &Lua, table: &Table) -> Result<Place> {
    let is_on_floor = matches!(table.get("y")?, mlua::Value::Nil);
    if !is_on_floor {
        return read_place_of(table, true);
    }
    let mut place = read_place_of(table, false)?;
    let (x, z) = (
        table.get::<Option<f32>>("x")?,
        table.get::<Option<f32>>("z")?,
    );
    let nowhere = f32::NAN;
    (place.x, place.z) = on_the_map((x.unwrap_or(nowhere), z.unwrap_or(nowhere)))?;
    match Here::of(lua)?
        .inner
        .host
        .floor(place.cell, place.x, place.z)
    {
        Some(floor) => place.y = floor,
        None => return fail("a position needs a number `y` where there is no floor"),
    }
    Ok(place)
}

/// Reads where something is, or only how it is turned.
fn read_place_of(table: &Table, is_somewhere: bool) -> Result<Place> {
    let coordinate = |name: &str| -> Result<f32> {
        match table.get::<Option<f32>>(name)? {
            Some(value) if value.is_finite() => Ok(value),
            None if name == "yaw" || !is_somewhere => Ok(0.0),
            _ => fail(format!("a position needs a number `{name}`")),
        }
    };
    let yaw = coordinate("yaw")?;
    let rotation = read_rotation(table)?;
    Ok(Place {
        cell: table.get::<Option<u32>>("cell")?.unwrap_or(0),
        x: coordinate("x")?,
        y: coordinate("y")?,
        z: coordinate("z")?,
        yaw: rotation.map_or(yaw, Rotation::yaw),
        rotation: rotation.map(parts_of),
    })
}

/// Checks an x and z that a script asks about.
fn on_the_map((x, z): (f32, f32)) -> Result<(f32, f32)> {
    for (name, value) in [("x", x), ("z", z)] {
        if !value.is_finite() {
            return fail(format!("a position needs a number `{name}`"));
        }
    }
    Ok((x, z))
}

fn held(value: &AnyUserData) -> Result<Handle> {
    match value.borrow::<Held>() {
        Ok(held) => Ok(held.handle),
        Err(_) => fail("expected a visitor or an object"),
    }
}

fn read_performer(lua: &Lua, value: &mlua::Value) -> Result<Performer> {
    Ok(match value {
        mlua::Value::Nil => Performer::Nobody,
        mlua::Value::UserData(data) => match held(data)? {
            Handle::Visitor(id) => Performer::Visitor(id),
            Handle::Object(id) => Performer::Object(id),
        },
        mlua::Value::Table(table) => Performer::Place(read_place(lua, table)?),
        _ => return fail("expected a visitor, an object or a position"),
    })
}

fn read_subject(value: &AnyUserData) -> Result<Subject> {
    Ok(match held(value)? {
        Handle::Visitor(id) => Subject::Visitor(id),
        Handle::Object(id) => Subject::Object(id),
    })
}

/// Where a visitor, an object or a position is. `None` if it is gone.
fn place_of(inner: &Inner, what: Performer) -> Result<Option<Place>> {
    Ok(match what {
        Performer::Nobody => return fail("expected a visitor, an object or a position"),
        Performer::Place(place) => Some(place),
        Performer::Visitor(id) => inner.host.presence(id).map(|presence| presence.place),
        Performer::Object(id) => {
            let state = inner.state.borrow();
            state.objects.get(&id).map(|object| object.place)
        }
    })
}

/// Reads one visitor or a list of them. `None` is everyone.
fn read_audience(value: &mlua::Value) -> Result<Option<Vec<u64>>> {
    let visitor = |data: &AnyUserData| match held(data)? {
        Handle::Visitor(id) => Ok(id),
        Handle::Object(_) => fail("expected a visitor"),
    };
    match value {
        mlua::Value::Nil => Ok(None),
        mlua::Value::UserData(data) => Ok(Some(vec![visitor(data)?])),
        mlua::Value::Table(list) => {
            let ids = Room::default().list(list, |_, value| match value {
                mlua::Value::UserData(data) => visitor(data),
                _ => fail("expected a visitor"),
            })?;
            Ok(Some(ids))
        }
        _ => fail("expected a visitor or a list of visitors"),
    }
}

/// A handler, timer or window, for the script that set it up.
struct Registered {
    id: u64,
}

impl UserData for Registered {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        fn end(lua: &Lua, this: &Registered, (): ()) -> Result<()> {
            let here = Here::of(lua)?;
            let kind = here.inner.state.borrow_mut().registry.remove(this.id);
            if let Some(kind) = kind {
                kind.undo(&*here.inner.host);
            }
            Ok(())
        }
        methods.add_method("cancel", end);
        methods.add_method("close", end);
    }
}

/// A script that another one attached.
struct Attached {
    id: u64,
}

impl UserData for Attached {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("stop", |lua, this, (): ()| {
            Here::of(lua)?.inner.queue_stop(this.id);
            Ok(())
        });
    }
}

/// Something about an object. `None` for a visitor and for an object that is gone.
fn of_object<T>(
    lua: &Lua,
    held: &Held,
    read: impl FnOnce(&Object) -> Option<T>,
) -> Result<Option<T>> {
    let Handle::Object(id) = held.handle else {
        return Ok(None);
    };
    let inner = Here::of(lua)?.inner;
    let state = inner.state.borrow();
    Ok(state.objects.get(&id).and_then(read))
}

impl UserData for Held {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("kind", |_, this| {
            Ok(match this.handle {
                Handle::Visitor(_) => "visitor",
                Handle::Object(_) => "object",
            })
        });
        fields.add_field_method_get("id", |_, this| {
            let (Handle::Visitor(id) | Handle::Object(id)) = this.handle;
            Ok(id.to_string())
        });
        fields.add_field_method_get("name", |lua, this| {
            if let Some(visitor) = &this.visitor {
                return Ok(visitor.name.clone());
            }
            let Handle::Object(id) = this.handle else {
                return Ok(String::new());
            };
            let inner = Here::of(lua)?.inner;
            let state = inner.state.borrow();
            let object = state.objects.get(&id);
            Ok(object.map_or_else(String::new, |object| object.name.clone()))
        });
        fields.add_field_method_get("galaxy", |_, this| {
            Ok(this.visitor.as_ref().map(|visitor| visitor.galaxy.clone()))
        });
        fields.add_field_method_get("character", |_, this| {
            let visitor = this.visitor.as_ref();
            Ok(visitor.map(|visitor| visitor.character.clone()))
        });
        fields.add_field_method_get("title", |_, this| {
            Ok(this.visitor.as_ref().map(|visitor| visitor.title.clone()))
        });
        // How the visitor takes part: "participant" or "spectator".
        fields.add_field_method_get("role", |_, this| {
            let visitor = this.visitor.as_ref();
            Ok(visitor.map(|visitor| match visitor.is_spectator {
                true => "spectator",
                false => "participant",
            }))
        });
        // The Script Modules that the visitor's galaxy brings along.
        fields.add_field_method_get("modules", |lua, this| {
            let Some(visitor) = &this.visitor else {
                return Ok(None);
            };
            let modules = visitor.supports.iter();
            let modules = modules.filter(|id| !RequirementId::from(id.as_str()).is_capability());
            Ok(Some(lua.create_sequence_from(modules.cloned())?))
        });
        // A copy of what the scene says about an object.
        fields.add_field_method_get("data", |lua, this| {
            let Handle::Object(id) = this.handle else {
                return Ok(mlua::Value::Nil);
            };
            let inner = Here::of(lua)?.inner;
            let data = {
                let state = inner.state.borrow();
                state.objects.get(&id).map(|object| object.data.clone())
            };
            to_lua(&inner, lua, &data.unwrap_or_default())
        });
        // What the scene calls an object, or nil.
        fields.add_field_method_get("key", |lua, this| {
            of_object(lua, this, |object| object.key.clone())
        });
        fields.add_field_method_get("template", |lua, this| {
            of_object(lua, this, |object| Some(object.template.clone()))
        });
        // How far away visitors can use an object, if that is set for it.
        fields.add_field_method_get("use_range", |lua, this| {
            of_object(lua, this, |object| object.use_range)
        });
        // A table that the package can keep things in. It lasts as long as the visitor or object.
        fields.add_field_method_get("state", |lua, this| {
            let states: Table = lua.named_registry_value(STATES)?;
            let key = key(this.handle);
            if let Some(table) = states.raw_get::<Option<Table>>(key.as_str())? {
                return Ok(table);
            }
            let table = lua.create_table()?;
            let inner = Here::of(lua)?.inner;
            let state = inner.state.borrow();
            let exists = match this.handle {
                Handle::Visitor(id) => state.visitors.contains_key(&id),
                Handle::Object(id) => state.objects.contains_key(&id),
            };
            if exists {
                states.raw_set(key, &table)?;
            }
            Ok(table)
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::ToString, |_, this, (): ()| {
            Ok(match &this.visitor {
                Some(visitor) => format!("visitor {}", visitor.name),
                None => key(this.handle),
            })
        });
        methods.add_meta_method(MetaMethod::Eq, |_, this, other: AnyUserData| {
            Ok(other
                .borrow::<Held>()
                .is_ok_and(|other| other.handle == this.handle))
        });
        // Where it is, or nil if it is gone.
        methods.add_method("position", |lua, this, (): ()| {
            let inner = Here::of(lua)?.inner;
            let place = match this.handle {
                Handle::Visitor(id) => place_of(&inner, Performer::Visitor(id))?,
                Handle::Object(id) => place_of(&inner, Performer::Object(id))?,
            };
            place.map(|place| place_table(lua, place)).transpose()
        });
        // How a visitor flies: the position, the velocity and the ship. Nil for anyone else.
        methods.add_method("flight", |lua, this, (): ()| {
            let Handle::Visitor(id) = this.handle else {
                return Ok(None);
            };
            let flight = Here::of(lua)?.inner.host.flight(id);
            let flight = flight.map(|flight| flight::flight_table(lua, flight));
            flight.transpose()
        });
        methods.add_method("posture", |lua, this, (): ()| {
            let Handle::Visitor(id) = this.handle else {
                return Ok(None);
            };
            let presence = Here::of(lua)?.inner.host.presence(id);
            Ok(presence.map(|presence| presence.posture))
        });
        // Whether the space can use a Capability or Script Module with the visitor.
        methods.add_method("supports", |_, this, Text(id): Text| {
            let visitor = this.visitor.as_ref();
            Ok(visitor.is_some_and(|visitor| visitor.supports.contains(&id)))
        });
        methods.add_method(
            "on",
            |lua, this, (Text(name), function): (Text, Function)| {
                Here::of(lua)?.on(name, Some(this.handle), function)
            },
        );
        methods.add_method(
            "decide",
            |lua, this, (Text(question), function): (Text, Function)| {
                Here::of(lua)?.decide(question, Some(this.handle), function)
            },
        );
        methods.add_method("open_window", |lua, this, options: Table| {
            let Handle::Visitor(visitor) = this.handle else {
                return fail("only visitors have windows");
            };
            open_window(&Here::of(lua)?, visitor, &options)
        });
    }
}

/// Opens a window. `None` if the visitor has just left.
fn open_window(here: &Here, visitor: u64, options: &Table) -> Result<Option<Registered>> {
    let kind = options.get::<Option<Text>>("kind")?.map(|kind| kind.0);
    let kind = match kind.as_deref() {
        None | Some("message") => WindowKind::Message,
        Some("list") => WindowKind::List,
        Some("input") => WindowKind::Input,
        Some(other) => return fail(format!("there is no kind of window `{other}`")),
    };
    // A script can name one long string many times, so all texts of the window share one limit.
    let mut room = Room::default();
    let items = match options.get::<Option<Table>>("items")? {
        Some(items) => room.list(&items, Room::text)?,
        None => Vec::new(),
    };
    let mut text = |name: &str, default: &str| match options.get(name)? {
        mlua::Value::Nil => Ok(default.to_owned()),
        value => room.text(&value),
    };
    let on_answer: Option<Function> = options.get("on_answer")?;
    let window = Window {
        kind,
        title: text("title", "")?,
        prompt: text("prompt", "")?,
        items: items.clone(),
        max_length: options.get::<Option<_>>("max_length")?.unwrap_or(127),
        ok: text("ok", "OK")?,
        cancel: text("cancel", "Cancel")?,
    };
    here.check_running()?;
    here.check_room()?;
    let open = here
        .inner
        .state
        .borrow()
        .registry
        .windows_of(here.vm, visitor);
    let most = here.inner.limits.max_windows_per_visitor;
    if open >= most {
        return fail(format!(
            "the package already has {most} windows open for the visitor"
        ));
    }
    here.spend_effect()?;
    let window = match here.inner.host.open_window(visitor, window) {
        Ok(window) => window,
        Err(HostError::Gone) => return Ok(None),
        Err(error) => return fail(error),
    };
    let kind = Kind::Window {
        visitor,
        window,
        items: items.into(),
    };
    here.register(kind, on_answer).map(Some)
}

pub(super) fn answer_table(lua: &Lua, answer: &WindowAnswer, items: &[String]) -> Result<Table> {
    let table = lua.create_table()?;
    let row = answer.row.and_then(|row| usize::try_from(row).ok());
    // The row comes from a client and may be one that was never shown.
    if let Some((row, item)) = row.and_then(|row| Some((row, items.get(row)?))) {
        table.raw_set("index", row + 1)?;
        table.raw_set("item", item.as_str())?;
    }
    let chosen = items.is_empty() || table.raw_get::<Option<u32>>("index")?.is_some();
    table.raw_set("confirmed", answer.confirmed && chosen)?;
    table.raw_set("text", answer.text.as_str())?;
    Ok(table)
}

/// What the function that waits for the answer of a galaxy gets: the result, or nil and what went
/// wrong.
pub(super) fn reply_values(
    inner: &Inner,
    lua: &Lua,
    result: &std::result::Result<Value, String>,
) -> Result<(mlua::Value, Option<String>)> {
    Ok(match result {
        Ok(value) => (to_lua(inner, lua, value)?, None),
        Err(error) => (mlua::Value::Nil, Some(error.clone())),
    })
}

pub(super) fn event_table(inner: &Inner, lua: &Lua, event: &Event) -> Result<Table> {
    let table = lua.create_table()?;
    table.raw_set("name", event.name.as_str())?;
    if let Some(id) = event.visitor {
        table.raw_set("visitor", handle_value(inner, lua, Handle::Visitor(id))?)?;
    }
    if let Some(id) = event.object {
        table.raw_set("object", handle_value(inner, lua, Handle::Object(id))?)?;
    }
    let data = match &event.data {
        Value::Nil => mlua::Value::Table(lua.create_table()?),
        data => to_lua(inner, lua, data)?,
    };
    table.raw_set("data", data)?;
    Ok(table)
}

/// Those who are still to be asked a question. It exists only until the decider returns.
pub(super) struct Rest {
    pub chain: Rc<[u64]>,
    pub index: usize,
    pub question: Event,
    pub default: Value,
    /// What came of asking them, which happens only once. `None` until then.
    pub outcome: RefCell<Option<Result<Value>>>,
}

/// The `next` of a decider. It asks the others, about other data if some is given.
///
/// A script can keep it for good. The question and its answer do not count towards the memory of the
/// script, so it does not keep them.
pub(super) fn next_function(inner: &Rc<Inner>, lua: &Lua, rest: &Rc<Rest>) -> Result<Function> {
    let (inner, rest) = (Rc::downgrade(inner), Rc::downgrade(rest));
    lua.create_function(move |lua, data: mlua::Value| {
        let Some((inner, rest)) = inner.upgrade().zip(rest.upgrade()) else {
            return fail("`next` works only while the question is open");
        };
        let known = rest.outcome.borrow().clone();
        let outcome = match known {
            Some(outcome) => outcome,
            None => {
                let mut question = rest.question.clone();
                if !data.is_nil() {
                    let next_data = Value::from_lua(&data)?;
                    if let Value::Map(fields) = &next_data {
                        if let Some(Value::Visitor(id)) = fields.get("visitor") {
                            if question.visitor.is_some_and(|existing| existing != *id) {
                                return fail("`next` cannot change the visitor of a question");
                            }
                            question.visitor = Some(*id);
                        }
                        if let Some(Value::Object(id)) = fields.get("object") {
                            if question.object.is_some_and(|existing| existing != *id) {
                                return fail("`next` cannot change the object of a question");
                            }
                            question.object = Some(*id);
                        }
                    }
                    question.data = next_data;
                }
                let default = rest.default.clone();
                // One of them may have got hold of this function.
                let asking = fail("`next` is still asking");
                *rest.outcome.borrow_mut() = Some(asking);
                let outcome = inner.ask_next(rest.chain.clone(), rest.index, question, default);
                *rest.outcome.borrow_mut() = Some(outcome.clone());
                outcome
            }
        };
        to_lua(&inner, lua, &outcome?)
    })
}

/// Makes an event or question of what a script gives. It is about the `visitor` and `object` in it.
fn event_from(name: String, data: Value) -> Event {
    let field = |name: &str| match &data {
        Value::Map(fields) => fields.get(name),
        _ => None,
    };
    let visitor = match field("visitor") {
        Some(Value::Visitor(id)) => Some(*id),
        _ => None,
    };
    let object = match field("object") {
        Some(Value::Object(id)) => Some(*id),
        _ => None,
    };
    Event {
        name,
        visitor,
        object,
        data,
    }
}

/// Runs an attached script from its beginning.
pub(super) fn run_attached(
    inner: &Rc<Inner>,
    lua: &Lua,
    vm: usize,
    id: u64,
    script: &str,
) -> Result<()> {
    let table = lua.create_table()?;
    let (target, args) = {
        let mut state = inner.state.borrow_mut();
        match state.instances.get_mut(&id) {
            Some(instance) => (instance.target, std::mem::take(&mut instance.args)),
            None => return Ok(()),
        }
    };
    if let Target::Attached(handle) = target {
        table.raw_set("target", handle_value(inner, lua, handle)?)?;
    }
    table.raw_set("args", to_lua(inner, lua, &args)?)?;
    drop(args);
    table.raw_set("package", inner.program.packages[vm].id.as_str())?;
    table.raw_set("name", script)?;
    table.raw_set(
        "on_stop",
        lua.create_function(move |lua, function: Function| {
            let mut here = Here::of(lua)?;
            here.instance = id;
            here.register(Kind::Stop, Some(function))
        })?,
    )?;
    table.raw_set(
        "stop",
        lua.create_function(move |lua, (): ()| {
            Here::of(lua)?.inner.queue_stop(id);
            Ok(())
        })?,
    )?;
    table.set_readonly(true);
    load(inner, lua, vm, script, Some(table))?.call(())
}

/// The function that runs a script file, which has its own global variables.
fn load(
    inner: &Inner,
    lua: &Lua,
    package: usize,
    path: &str,
    script: Option<Table>,
) -> Result<Function> {
    let owner = &inner.program.packages[package];
    let Some(File::Script { bytecode, .. }) = owner.files.get(path) else {
        return fail(format!("`{}` has no script `{path}`", owner.id));
    };
    let environment = lua.create_table()?;
    let from = path.to_owned();
    let require =
        lua.create_function(move |lua, Text(name): Text| require(lua, package, &from, &name))?;
    environment.raw_set("require", require)?;
    environment.raw_set("script", script)?;
    let fallback = lua.create_table()?;
    fallback.raw_set("__index", lua.named_registry_value::<Table>(GLOBALS)?)?;
    fallback.raw_set("__metatable", false)?;
    environment.set_metatable(Some(fallback))?;
    lua.load(bytecode.as_slice())
        .set_mode(mlua::chunk::ChunkMode::Binary)
        .set_name(format!("={}/{path}", owner.id))
        .set_environment(environment)
        .into_function()
}

fn require(lua: &Lua, package: usize, from: &str, name: &str) -> Result<mlua::Value> {
    let inner = Here::of(lua)?.inner;
    let program = inner.program.clone();
    let import = match program.packages[package].files.get(from) {
        Some(File::Script { imports, .. }) => imports.get(name),
        _ => None,
    };
    let (package, path) = match import {
        Some(Import::File(path)) => (package, path),
        Some(Import::Package(id)) => {
            let index = program.index_of(id);
            let main = index.and_then(|i| Some((i, program.packages[i].main.as_ref()?)));
            match main {
                Some(main) => main,
                None => return fail(format!("`{id}` cannot be loaded")),
            }
        }
        Some(Import::Capability(id)) => {
            let table = match id.as_str() {
                SYS_SCENE_V1 => SCENE,
                SYS_DOUBLE_HOOKS_V1 => HOOKS,
                SYS_GAMEPLAY_DISPLAY_V1 => DISPLAY,
                SYS_FLIGHT_V1 => FLIGHT,
                _ => return fail(format!("`{id}` has no functions for scripts")),
            };
            return lua.named_registry_value(table);
        }
        None => return fail(format!("`require` takes a name in quotes, not `{name}`")),
    };
    let key = format!("{package} {path}");
    let loaded: Table = lua.named_registry_value(LOADED)?;
    match loaded.raw_get::<mlua::Value>(key.as_str())? {
        mlua::Value::Nil => {}
        mlua::Value::Boolean(false) => {
            return fail(format!("`{name}` requires itself through other files"));
        }
        value => return Ok(value),
    }
    let value = match program.packages[package].files.get(path) {
        Some(File::Data(data)) => {
            let value = to_lua(&inner, lua, data)?;
            freeze(&value)?;
            value
        }
        _ => {
            loaded.raw_set(key.as_str(), false)?;
            let result = load(&inner, lua, package, path, None).and_then(|file| file.call(()));
            loaded.raw_set(key.as_str(), mlua::Value::Nil)?;
            match result? {
                mlua::Value::Nil | mlua::Value::Boolean(false) => {
                    return fail(format!("`{name}` returns nothing"));
                }
                value => value,
            }
        }
    };
    loaded.raw_set(key, &value)?;
    Ok(value)
}

fn freeze(value: &mlua::Value) -> Result<()> {
    if let mlua::Value::Table(table) = value {
        for pair in table.pairs::<mlua::Value, mlua::Value>() {
            freeze(&pair?.1)?;
        }
        table.set_readonly(true);
    }
    Ok(())
}

/// Gives the Luau state of a package everything that its scripts can use, and closes it.
pub(super) fn install(inner: &Rc<Inner>, vm: usize) -> Result<()> {
    let Some(lua) = inner.vms[vm].lua.borrow().clone() else {
        return Ok(());
    };
    lua.set_app_data(Home {
        inner: Rc::downgrade(inner),
        vm,
    });
    let globals = lua.globals();
    globals.raw_set("space", space_table(inner, &lua)?)?;
    globals.raw_set(
        "print",
        lua.create_function(|lua, values: mlua::Variadic<mlua::Value>| {
            let here = Here::of(lua)?;
            here.spend_effect()?;
            here.inner.log(here.vm, &printed(&values)?);
            Ok(())
        })?,
    )?;
    lua.set_named_registry_value(SCENE, scene_table(&lua)?)?;
    lua.set_named_registry_value(HOOKS, hooks::table(&lua)?)?;
    lua.set_named_registry_value(DISPLAY, display::table(&lua)?)?;
    lua.set_named_registry_value(FLIGHT, flight::table(&lua)?)?;
    globals.raw_set("catalog", origin::catalog_table(&lua)?)?;
    for name in [HANDLES, STATES, LOADED, SYMBOLS] {
        lua.set_named_registry_value(name, lua.create_table()?)?;
    }
    lua.set_named_registry_value(GLOBALS, globals)?;
    lua.sandbox(true)?;
    Ok(())
}

/// The values side by side, up to what fits into the log.
fn printed(values: &[mlua::Value]) -> Result<String> {
    const MOST: usize = MAX_LOG_CHARS * char::MAX.len_utf8();
    let mut text = String::new();
    for (index, value) in values.iter().enumerate() {
        if text.len() >= MOST {
            break;
        }
        if index > 0 {
            text.push(' ');
        }
        match value {
            mlua::Value::String(string) => {
                let bytes = string.as_bytes();
                let shown = &bytes[..bytes.len().min(MOST)];
                text.push_str(&String::from_utf8_lossy(shown));
            }
            other => text.push_str(&other.to_string()?),
        }
    }
    Ok(text)
}

fn delay(seconds: f64, least: f64) -> Result<Duration> {
    if !(least..=MAX_DELAY).contains(&seconds) {
        return fail(format!(
            "the time has to be between {least} and {MAX_DELAY} seconds"
        ));
    }
    Ok(Duration::from_secs_f64(seconds))
}

fn space_table(inner: &Inner, lua: &Lua) -> Result<Table> {
    let space = lua.create_table()?;
    space.raw_set("id", inner.space_id.as_str())?;
    space.raw_set(
        "on",
        lua.create_function(|lua, (Text(name), function): (Text, Function)| {
            Here::of(lua)?.on(name, None, function)
        })?,
    )?;
    space.raw_set(
        "emit",
        lua.create_function(|lua, (Text(name), data): (Text, mlua::Value)| {
            let here = Here::of(lua)?;
            here.spend_effect()?;
            let name = format!("{}/{}", here.package(), checked_name(&name)?);
            let event = event_from(name, Value::from_lua(&data)?);
            here.inner.queue(Action::Event(event));
            Ok(())
        })?,
    )?;
    space.raw_set(
        "after",
        lua.create_function(|lua, (seconds, function): (f64, Function)| {
            let here = Here::of(lua)?;
            let due = here.inner.host.now() + delay(seconds, 0.0)?;
            here.register(Kind::Timer { due, every: None }, Some(function))
        })?,
    )?;
    space.raw_set(
        "every",
        lua.create_function(|lua, (seconds, function): (f64, Function)| {
            let every = delay(seconds, MIN_REPEAT)?;
            let here = Here::of(lua)?;
            let kind = Kind::Timer {
                due: here.inner.host.now() + every,
                every: Some(every),
            };
            here.register(kind, Some(function))
        })?,
    )?;
    space.raw_set(
        "visitors",
        lua.create_function(|lua, (): ()| {
            let inner = Here::of(lua)?.inner;
            let ids: Vec<u64> = inner.state.borrow().visitors.keys().copied().collect();
            let visitors = ids.into_iter();
            visitors
                .map(|id| handle_value(&inner, lua, Handle::Visitor(id)))
                .collect::<Result<Vec<_>>>()
        })?,
    )?;
    // The visitor with this `id`, or nil if they are gone.
    space.raw_set(
        "visitor",
        lua.create_function(|lua, Text(id): Text| {
            let inner = Here::of(lua)?.inner;
            let id = id.parse().unwrap_or(0);
            if !inner.state.borrow().visitors.contains_key(&id) {
                return Ok(mlua::Value::Nil);
            }
            handle_value(&inner, lua, Handle::Visitor(id))
        })?,
    )?;
    space.raw_set(
        "decide",
        lua.create_function(|lua, (Text(question), function): (Text, Function)| {
            Here::of(lua)?.decide(question, None, function)
        })?,
    )?;
    space.raw_set(
        "define",
        lua.create_function(|lua, (Text(name), function): (Text, Function)| {
            let here = Here::of(lua)?;
            let question = format!("{}/{}", here.package(), checked_name(&name)?);
            if here.inner.state.borrow().registry.is_defined(&question) {
                return fail(format!("`{question}` is already defined"));
            }
            here.register(Kind::Definition { question }, Some(function))
        })?,
    )?;
    space.raw_set(
        "ask",
        lua.create_function(
            |lua, (Text(question), data, default): (Text, mlua::Value, mlua::Value)| {
                let inner = Here::of(lua)?.inner;
                if !checked_name(&question)?.contains('/') {
                    return fail("scripts can ask only packages, as in `<package>/<question>`");
                }
                let question = event_from(question, Value::from_lua(&data)?);
                let answer = inner.ask(question, Value::from_lua(&default)?)?;
                to_lua(&inner, lua, &answer)
            },
        )?,
    )?;
    space.raw_set(
        "attach",
        lua.create_function(
            |lua, (Text(script), target, args): (Text, Option<AnyUserData>, mlua::Value)| {
                let target = match target {
                    Some(target) => Target::Attached(held(&target)?),
                    None => Target::Space,
                };
                let id = Here::of(lua)?.attach(&script, target, Value::from_lua(&args)?)?;
                Ok(Attached { id })
            },
        )?,
    )?;
    space.raw_set(
        "distance",
        lua.create_function(|lua, (from, to): (mlua::Value, mlua::Value)| {
            let inner = Here::of(lua)?.inner;
            let places = (
                place_of(&inner, read_performer(lua, &from)?)?,
                place_of(&inner, read_performer(lua, &to)?)?,
            );
            let (Some(from), Some(to)) = places else {
                return Ok(None);
            };
            Ok(inner.host.distance(from, to))
        })?,
    )?;
    space.raw_set(
        "time",
        lua.create_function(|lua, (): ()| {
            let inner = Here::of(lua)?.inner;
            let passed = inner.host.now().duration_since(inner.started);
            Ok(passed.as_secs_f64())
        })?,
    )?;
    space.raw_set(
        "clock",
        lua.create_function(|lua, (): ()| Ok(Here::of(lua)?.inner.host.unix_time()))?,
    )?;
    origin::install(lua, &space)?;
    space.set_readonly(true);
    Ok(space)
}

fn perform(lua: &Lua, performance: Performance) -> Result<bool> {
    let here = Here::of(lua)?;
    here.spend_effect()?;
    let audience = performance.audience.clone();
    let done = here.inner.host.perform(here.package(), performance);
    here.was_done(done, audience.as_deref())
}

/// Reads `from` and `to`, which say where something can be heard or seen from, and by whom.
fn read_stage(lua: &Lua, options: Option<Table>) -> Result<Performance> {
    let mut performance = Performance::default();
    if let Some(options) = options {
        performance.performer = read_performer(lua, &options.get("from")?)?;
        performance.audience = read_audience(&options.get("to")?)?;
    }
    Ok(performance)
}

/// The object with this handle, if the package made it or the scene has it from the start.
fn own_object(here: &Here, object: &AnyUserData) -> Result<u64> {
    let Handle::Object(id) = held(object)? else {
        return fail("expected an object");
    };
    let state = here.inner.state.borrow();
    let Some(object) = state.objects.get(&id) else {
        return fail("the object is gone");
    };
    let Some(instance) = object.instance else {
        return Ok(id);
    };
    match state.instances.get(&instance) {
        Some(owner) if owner.vm == here.vm => Ok(id),
        Some(_) => fail("the object belongs to another package"),
        None => fail("the object is gone"),
    }
}

/// `sg.shared.capability.scene.v1`
fn scene_table(lua: &Lua) -> Result<Table> {
    let scene = lua.create_table()?;
    scene.raw_set("spawn", lua.create_function(spawn)?)?;
    scene.raw_set("change", lua.create_function(change)?)?;
    // The object that the scene calls `key`, or nil if it is gone.
    scene.raw_set(
        "find",
        lua.create_function(|lua, Text(key): Text| {
            let inner = Here::of(lua)?.inner;
            let id = {
                let state = inner.state.borrow();
                let id = state.placed.get(&key).copied();
                id.filter(|id| state.objects.contains_key(id))
            };
            id.map(|id| handle_value(&inner, lua, Handle::Object(id)))
                .transpose()
        })?,
    )?;
    // Every object there is, in the order in which they came.
    scene.raw_set(
        "objects",
        lua.create_function(|lua, (): ()| {
            let inner = Here::of(lua)?.inner;
            let ids: Vec<u64> = inner.state.borrow().objects.keys().copied().collect();
            let objects = ids.into_iter();
            objects
                .map(|id| handle_value(&inner, lua, Handle::Object(id)))
                .collect::<Result<Vec<_>>>()
        })?,
    )?;
    scene.raw_set("info", lua.create_function(scene_info)?)?;
    scene.raw_set(
        "ground",
        lua.create_function(|lua, at: (f32, f32)| {
            let (x, z) = on_the_map(at)?;
            Ok(Here::of(lua)?.inner.host.ground(x, z))
        })?,
    )?;
    scene.raw_set(
        "water",
        lua.create_function(|lua, at: (f32, f32)| {
            let (x, z) = on_the_map(at)?;
            Ok(Here::of(lua)?.inner.host.water(x, z))
        })?,
    )?;
    scene.raw_set(
        "move",
        lua.create_function(
            |lua, (object, to, speed): (AnyUserData, Table, Option<f32>)| {
                let here = Here::of(lua)?;
                let id = own_object(&here, &object)?;
                let place = read_place(lua, &to)?;
                let speed = speed.unwrap_or(0.0);
                if !speed.is_finite() || speed < 0.0 {
                    return fail("the speed cannot be negative");
                }
                here.spend_effect()?;
                let moved = here
                    .inner
                    .host
                    .move_object(here.package(), id, place, speed);
                moved.map_err(mlua::Error::runtime)?;
                if let Some(object) = here.inner.state.borrow_mut().objects.get_mut(&id) {
                    object.place = place;
                }
                Ok(())
            },
        )?,
    )?;
    scene.raw_set(
        "remove",
        lua.create_function(|lua, object: AnyUserData| {
            let here = Here::of(lua)?;
            let id = own_object(&here, &object)?;
            here.inner.remove_object(here.vm, id);
            Ok(())
        })?,
    )?;
    scene.raw_set(
        "say",
        lua.create_function(
            |lua, (who, Text(speech), options): (mlua::Value, Text, Option<Table>)| {
                let stage = read_stage(lua, options)?;
                perform(
                    lua,
                    Performance {
                        performer: read_performer(lua, &who)?,
                        speech,
                        ..stage
                    },
                )
            },
        )?,
    )?;
    scene.raw_set(
        "animate",
        lua.create_function(
            |lua, (who, Text(animation), options): (mlua::Value, Text, Option<Table>)| {
                let stage = read_stage(lua, options)?;
                perform(
                    lua,
                    Performance {
                        performer: read_performer(lua, &who)?,
                        animation,
                        ..stage
                    },
                )
            },
        )?,
    )?;
    scene.raw_set(
        "play_sound",
        lua.create_function(|lua, (Text(sound), options): (Text, Option<Table>)| {
            let stage = read_stage(lua, options)?;
            perform(lua, Performance { sound, ..stage })
        })?,
    )?;
    scene.raw_set(
        "play_effect",
        lua.create_function(|lua, (Text(effect), options): (Text, Option<Table>)| {
            let stage = read_stage(lua, options)?;
            perform(lua, Performance { effect, ..stage })
        })?,
    )?;
    scene.raw_set(
        "tell",
        lua.create_function(|lua, (to, Text(text)): (mlua::Value, Text)| {
            let here = Here::of(lua)?;
            here.spend_effect()?;
            let audience = read_audience(&to)?;
            let told = here.inner.host.tell(audience.clone(), text);
            here.was_done(told, audience.as_deref())
        })?,
    )?;
    scene.set_readonly(true);
    Ok(scene)
}

/// What the scene is: its `kind`, where visitors arrive, and between which corners they can go.
fn scene_info(lua: &Lua, (): ()) -> Result<Table> {
    let info = Here::of(lua)?.inner.host.scene();
    let table = lua.create_table()?;
    let kind = match info.kind {
        SceneKind::Indoor => "indoor",
        SceneKind::Outdoor => "outdoor",
        SceneKind::Space => "space",
    };
    table.raw_set("kind", kind)?;
    table.raw_set("spawn", place_table(lua, info.spawn)?)?;
    if let Some((min, max)) = info.area {
        let (low, high) = info.height.unzip();
        for (name, [x, z], y) in [("min", min, low), ("max", max, high)] {
            let corner = lua.create_table()?;
            corner.raw_set("x", x)?;
            corner.raw_set("y", y)?;
            corner.raw_set("z", z)?;
            table.raw_set(name, corner)?;
        }
    }
    Ok(table)
}

fn change(lua: &Lua, (object, options): (AnyUserData, Table)) -> Result<()> {
    let here = Here::of(lua)?;
    let id = own_object(&here, &object)?;
    let text = |name: &str| -> Result<Option<String>> {
        let text = options.get::<Option<Text>>(name)?;
        Ok(text.map(|text| text.0))
    };
    let change = Change {
        template: text("template")?,
        asset_pack: text("asset_pack")?,
        name: text("name")?,
        use_label: text("use_label")?,
        use_range: options.get("use_range")?,
    };
    here.spend_effect()?;
    let Change {
        name,
        template,
        use_range,
        ..
    } = change.clone();
    let changed = here.inner.host.change_object(here.package(), id, change);
    changed.map_err(mlua::Error::runtime)?;
    let mut state = here.inner.state.borrow_mut();
    if let Some(object) = state.objects.get_mut(&id) {
        object.use_range = use_range.or(object.use_range);
        if let Some(name) = name {
            object.name = name;
        }
        if let Some(template) = template {
            object.template = template;
        }
    }
    Ok(())
}

fn spawn(lua: &Lua, options: Table) -> Result<mlua::Value> {
    let here = Here::of(lua)?;
    here.check_running()?;
    let text = |name: &str| -> Result<String> {
        let text = options.get::<Option<Text>>(name)?;
        Ok(text.map_or_else(String::new, |text| text.0))
    };
    let Some(position) = options.get::<Option<Table>>("position")? else {
        return fail("an object needs a `position`");
    };
    let spawn = Spawn {
        template: text("template")?,
        asset_pack: text("asset_pack")?,
        name: text("name")?,
        use_label: text("use_label")?,
        use_range: options.get("use_range")?,
        place: read_place(lua, &position)?,
    };
    let script: Option<Text> = options.get("script")?;
    let args = Value::from_lua(&options.get("args")?)?;
    here.spend_effect()?;
    let Spawn {
        place,
        name,
        template,
        use_range,
        ..
    } = spawn.clone();
    let spawned = here.inner.host.spawn(here.package(), spawn);
    let id = spawned.map_err(mlua::Error::runtime)?;
    let object = Object {
        instance: Some(here.instance),
        key: None,
        template,
        use_range,
        place,
        name,
        data: Value::Nil,
    };
    here.inner.state.borrow_mut().objects.insert(id, object);
    if let Some(script) = script {
        let target = Target::Attached(Handle::Object(id));
        if let Err(error) = here.attach(&script.0, target, args) {
            here.inner.remove_object(here.vm, id);
            return Err(error);
        }
    }
    handle_value(&here.inner, lua, Handle::Object(id))
}
