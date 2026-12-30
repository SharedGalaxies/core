//! The global `catalog`, and the functions of `space` for Origin Runners.

use sg_runner::{Call, Effect, Entry, SymbolKind, SymbolRef};

use super::*;
use crate::runtime::origin::{Budget, Item, Status, Transaction, Way, MAX_EFFECTS};
use crate::runtime::registry::Direction;

type Json = serde_json::Value;

/// Closes a table. To read a field that it does not have calls `missing`.
fn close(
    lua: &Lua,
    table: &Table,
    missing: impl Fn(&Lua, String) -> Result<mlua::Value> + 'static,
) -> Result<()> {
    let meta = lua.create_table()?;
    let index = move |lua: &Lua, (_, Text(name)): (mlua::Value, Text)| missing(lua, name);
    meta.raw_set("__index", lua.create_function(index)?)?;
    meta.raw_set("__metatable", false)?;
    table.set_metatable(Some(meta))?;
    freeze(&mlua::Value::Table(table.clone()))
}

/// `catalog.origin("<galaxy>").<kind>.<name>`
pub(super) fn catalog_table(lua: &Lua) -> Result<Table> {
    let catalog = lua.create_table()?;
    catalog.raw_set(
        "origin",
        lua.create_function(|lua, Text(origin): Text| {
            let inner = Here::of(lua)?.inner;
            let Some(pinned) = inner.catalogs.get(&origin) else {
                return fail(format!("the space pins no Catalog of `{origin}`"));
            };
            let table = lua.create_table()?;
            table.raw_set("id", origin.as_str())?;
            table.raw_set("digest", pinned.digest())?;
            let capabilities = pinned.capabilities.iter().cloned();
            table.raw_set("capabilities", lua.create_sequence_from(capabilities)?)?;
            for kind in SymbolKind::ALL {
                let symbols = lua.create_table()?;
                let origin = origin.clone();
                close(lua, &symbols, move |lua, name| {
                    declared(lua, &origin, kind, name)
                })?;
                table.raw_set(kind.name(), symbols)?;
            }
            close(lua, &table, move |_, name| {
                fail(format!(
                    "the Catalog of `{origin}` has no kind of symbol `{name}`"
                ))
            })?;
            Ok(table)
        })?,
    )?;
    catalog.set_readonly(true);
    Ok(catalog)
}

/// A symbol that the package says it uses, which has been checked before any script ran.
fn declared(lua: &Lua, origin: &str, kind: SymbolKind, name: String) -> Result<mlua::Value> {
    let here = Here::of(lua)?;
    let Some(catalog) = here.inner.catalogs.get(origin) else {
        return fail(format!("the space pins no Catalog of `{origin}`"));
    };
    let symbol = catalog.symbol(kind, &name).map_err(mlua::Error::runtime)?;
    check_declared(&here, &symbol)?;
    Ok(mlua::Value::Table(symbol_table(&here.inner, lua, &symbol)?))
}

/// Checks that the package says that it uses a symbol.
fn check_declared(here: &Here, symbol: &SymbolRef) -> Result<()> {
    let package = &here.inner.program.packages[here.vm];
    let symbols = package.catalog.get(&symbol.origin);
    if symbols.is_some_and(|symbols| symbols.contains(&(symbol.kind, symbol.name.clone()))) {
        return Ok(());
    }
    fail(format!(
        "`{}.{}` is not in the list `{}` below `[catalog]` in the `module.toml` of `{}`",
        symbol.kind.name(),
        symbol.name,
        symbol.origin,
        package.id
    ))
}

fn to_json(value: impl serde::Serialize) -> Result<Json> {
    serde_json::to_value(value).map_err(mlua::Error::external)
}

/// A symbol with all that its Catalog says of it. What the Catalog does not know is nil, other than a
/// `crc`, which is 0 then, and any other name is an error.
fn symbol_table(inner: &Inner, lua: &Lua, symbol: &SymbolRef) -> Result<Table> {
    let known: Table = lua.named_registry_value(SYMBOLS)?;
    let key = symbol.to_string();
    if let Some(table) = known.raw_get::<Option<Table>>(key.as_str())? {
        return Ok(table);
    }
    let fields = match inner.entry(symbol)? {
        Entry::Buff(buff) => to_json(buff)?,
        Entry::Command(command) => to_json(command)?,
        Entry::Skill(skill) => to_json(skill)?,
        Entry::State(state) => to_json(state)?,
        Entry::Template(template) => to_json(template)?,
        Entry::String(text) => serde_json::json!({ "text": text }),
        Entry::Table(table) => to_json(table)?,
    };
    let table = lua.create_table()?;
    let mut names = Vec::new();
    if let Json::Object(fields) = fields {
        for (name, value) in fields {
            table.raw_set(name.as_str(), to_lua(inner, lua, &value.into())?)?;
            names.push(name);
        }
    }
    table.raw_set("crc", symbol.crc)?;
    table.raw_set("origin", symbol.origin.as_str())?;
    table.raw_set("kind", symbol.kind.name())?;
    table.raw_set("name", symbol.name.as_str())?;
    let full_name = key.clone();
    close(lua, &table, move |_, name| {
        if names.contains(&name) {
            return Ok(mlua::Value::Nil);
        }
        fail(format!("`{full_name}` has no field `{name}`"))
    })?;
    known.raw_set(key, &table)?;
    Ok(table)
}

/// The symbol of the kind `wanted` that a script means. Only its name counts, and all else comes from the
/// Catalog. The package has to say that it uses it, unless it is one of `handed`, which the script was
/// given and passes on.
fn read_symbol(
    here: &Here,
    value: &Value,
    wanted: SymbolKind,
    handed: &[SymbolRef],
) -> Result<SymbolRef> {
    let field = |name: &str| match value {
        Value::Map(fields) => match fields.get(name) {
            Some(Value::Text(text)) => Some(text.as_str()),
            _ => None,
        },
        _ => None,
    };
    let kind = field("kind").and_then(SymbolKind::from_name);
    let (Some(origin), Some(kind), Some(name)) = (field("origin"), kind, field("name")) else {
        return fail("expected a symbol of a Catalog, as in `catalog.origin(\"…\").buffs.…`");
    };
    if kind != wanted {
        return fail(format!(
            "expected one of the `{}` of `{origin}`, and `{name}` is one of its `{}`",
            wanted.name(),
            kind.name()
        ));
    }
    let Some(catalog) = here.inner.catalogs.get(origin) else {
        return fail(format!("the space pins no Catalog of `{origin}`"));
    };
    let symbol = catalog.symbol(kind, name).map_err(mlua::Error::runtime)?;
    if !handed.contains(&symbol) {
        check_declared(here, &symbol)?;
    }
    Ok(symbol)
}

/// A value as messages to Runners have it.
fn wire(value: &Value) -> Result<Json> {
    Ok(match value {
        Value::Visitor(id) => serde_json::json!({ "visitor": id }),
        Value::Object(id) => serde_json::json!({ "object": id }),
        Value::List(items) => Json::Array(items.iter().map(wire).collect::<Result<_>>()?),
        Value::Map(fields) => {
            let fields = fields.iter();
            let fields = fields.map(|(name, value)| Ok((name.clone(), wire(value)?)));
            Json::Object(fields.collect::<Result<_>>()?)
        }
        other => other.to_json().map_err(mlua::Error::external)?,
    })
}

/// The fields of an effect or a call, as messages have them.
fn wire_fields(
    here: &Here,
    value: &mlua::Value,
    handed: &[SymbolRef],
) -> Result<serde_json::Map<String, Json>> {
    let Value::Map(fields) = Value::from_lua(value)? else {
        return fail("expected a table with named fields");
    };
    let fields = fields.iter().map(|(name, value)| {
        let value = match (name.as_str(), value) {
            ("buff", symbol) => to_json(read_symbol(here, symbol, SymbolKind::Buffs, handed)?)?,
            ("command", symbol) => {
                to_json(read_symbol(here, symbol, SymbolKind::Commands, handed)?)?
            }
            // Luau does not tell an empty list from an empty table.
            ("items", Value::Map(items)) if items.is_empty() => Json::Array(Vec::new()),
            (_, value) => wire(value)?,
        };
        Ok((name.clone(), value))
    });
    fields.collect()
}

fn read_effect(here: &Here, value: &mlua::Value, handed: &[SymbolRef]) -> Result<Effect> {
    let fields = wire_fields(here, value, handed)?;
    serde_json::from_value(Json::Object(fields))
        .map_err(|error| mlua::Error::runtime(format!("this is no effect: {error}")))
}

fn effect_table(inner: &Inner, lua: &Lua, effect: &Effect) -> Result<Table> {
    let table = lua.create_table()?;
    let Json::Object(fields) = to_json(effect)? else {
        return fail("an effect has fields");
    };
    for (name, value) in fields {
        match (name.as_str(), effect.symbol()) {
            ("target", _) => {
                let target = match effect.target() {
                    sg_runner::Subject::Visitor(id) => Handle::Visitor(id),
                    sg_runner::Subject::Object(id) => Handle::Object(id),
                };
                table.raw_set(name, handle_value(inner, lua, target)?)?;
            }
            ("buff", Some(symbol)) => table.raw_set(name, symbol_table(inner, lua, symbol)?)?,
            _ => table.raw_set(name, to_lua(inner, lua, &value.into())?)?,
        }
    }
    Ok(table)
}

/// Reads what a visitor does, as a transform of `package` left it.
fn read_intent(package: &str, before: &Event, table: &Table) -> Result<Event> {
    for pair in table.pairs::<Text, mlua::Value>() {
        let (Text(field), _) = pair?;
        if !["name", "visitor", "object", "data"].contains(&field.as_str()) {
            return fail(format!("an input has no field `{field}`"));
        }
    }
    let Text(name) = table.raw_get("name")?;
    let is_own = |name: &str| {
        let own = name.strip_prefix(package);
        own.is_some_and(|name| name.starts_with('/'))
    };
    if name != before.name && !is_own(checked_name(&name)?) {
        return fail(format!(
            "an input becomes something of the package, as in `{package}/<name>`"
        ));
    }
    let visitor: Option<AnyUserData> = table.raw_get("visitor")?;
    let visitor = visitor.map(|visitor| held(&visitor)).transpose()?;
    if visitor != before.visitor.map(Handle::Visitor) {
        return fail("a transform cannot change whose input it is");
    }
    let object: Option<AnyUserData> = table.raw_get("object")?;
    let object = match object.map(|object| held(&object)).transpose()? {
        Some(Handle::Object(id)) => Some(id),
        Some(Handle::Visitor(_)) => return fail("the `object` of an input is an object"),
        None => None,
    };
    Ok(Event {
        name,
        visitor: before.visitor,
        object,
        data: Value::from_lua(&table.raw_get("data")?)?,
    })
}

/// Calls one transform. It changes what it is given, or returns something in its place, or false for
/// nothing. An effect can also become a list of them, other than for clients. Each is charged to `budget`
/// before the next is read.
pub(in crate::runtime) fn transform(
    inner: &Inner,
    lua: &Lua,
    function: &Function,
    direction: Direction,
    item: &Item,
    Way { from, to, about }: Way<'_>,
    budget: &mut Budget,
) -> Result<Vec<Item>> {
    let given = match item {
        Item::Effect(effect) => effect_table(inner, lua, effect)?,
        Item::Intent(event) => event_table(inner, lua, event)?,
    };
    let way = lua.create_table()?;
    way.raw_set("from", from)?;
    way.raw_set("to", to)?;
    let mut handed = Vec::new();
    if let Item::Effect(effect) = item {
        handed.extend(effect.symbol().cloned());
        if let (Direction::Presentation, Some(viewer)) = (direction, about) {
            way.raw_set("can_show", inner.host.can_show(viewer, effect))?;
        }
    }
    let here = Here::of(lua)?;
    let mut read = |table: &Table| {
        let read = match item {
            Item::Effect(_) => {
                let table = mlua::Value::Table(table.clone());
                Item::Effect(read_effect(&here, &table, &handed)?)
            }
            Item::Intent(before) => Item::Intent(read_intent(here.package(), before, table)?),
        };
        budget.charge(read.wire_bytes())?;
        Ok(read)
    };
    match function.call::<mlua::Value>((&given, way))? {
        mlua::Value::Nil => Ok(vec![read(&given)?]),
        mlua::Value::Boolean(false) => Ok(Vec::new()),
        mlua::Value::Table(list) if list.raw_len() > 0 => {
            if !matches!(direction, Direction::Effects | Direction::Projection) {
                return fail("only an effect of a proposal or a projection can become several");
            }
            if list.raw_len() > MAX_EFFECTS {
                return fail(format!(
                    "one thing can become no more than {MAX_EFFECTS} effects"
                ));
            }
            Room::default().list(&list, |_, value| match value {
                mlua::Value::Table(table) => read(table),
                _ => fail("expected a list of effects"),
            })
        }
        mlua::Value::Table(table) => Ok(vec![read(&table)?]),
        _ => fail("a transform returns a table, false or nothing"),
    }
}

/// Adjusts a proposal's `next_timer` hint when `fx:commit()` (or a proposal/projection transform)
/// edits, removes, or makes indefinite any proposed `BuffApplied` durations on the originating
/// Runner. Walks the actual ordered effects sent to the origin so ordered `[applied, removed]`
/// and `[removed, applied]` sequences are respected, and only attributes `proposed_next_timer_ms`
/// to a proposed buff when the millisecond deadlines match within 1 ms (never discarding shorter
/// independent timers).
fn reconcile_committed_next_timer(
    proposed_next_timer_ms: Option<u64>,
    raw_proposed: &[Effect],
    origin_applied: &[Effect],
) -> Option<f64> {
    let mut raw_buffs: std::collections::BTreeMap<(sg_runner::Subject, u32), f32> =
        std::collections::BTreeMap::new();
    for effect in raw_proposed {
        match effect {
            Effect::BuffApplied {
                target,
                buff,
                seconds,
            } => {
                raw_buffs.insert((*target, buff.crc), *seconds);
            }
            Effect::BuffRemoved { target, buff } => {
                raw_buffs.remove(&(*target, buff.crc));
            }
            _ => {}
        }
    }
    let min_raw_buff_ms = raw_buffs
        .values()
        .copied()
        .filter(|s| *s > 0.0)
        .map(|s| (f64::from(s) * 1000.0).round() as u64)
        .min();

    let mut applied_buffs: std::collections::BTreeMap<(sg_runner::Subject, u32), f32> =
        std::collections::BTreeMap::new();
    for effect in origin_applied {
        match effect {
            Effect::BuffApplied {
                target,
                buff,
                seconds,
            } => {
                applied_buffs.insert((*target, buff.crc), *seconds);
            }
            Effect::BuffRemoved { target, buff } => {
                applied_buffs.remove(&(*target, buff.crc));
            }
            _ => {}
        }
    }
    let min_committed_buff_secs = applied_buffs
        .values()
        .copied()
        .filter(|s| *s > 0.0)
        .map(f64::from)
        .fold(None::<f64>, |acc, s| Some(acc.map_or(s, |cur| cur.min(s))));

    let proposed_secs = proposed_next_timer_ms.map(|ms| Duration::from_millis(ms).as_secs_f64());
    let earliest_was_proposed_buff = match (proposed_next_timer_ms, min_raw_buff_ms) {
        (Some(p), Some(b)) => p.abs_diff(b) <= 1,
        _ => false,
    };

    if earliest_was_proposed_buff {
        min_committed_buff_secs
    } else {
        match (proposed_secs, min_committed_buff_secs) {
            (Some(p), Some(c)) => Some(p.min(c)),
            (Some(p), None) => Some(p),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        }
    }
}

/// What a script decides about: the `effects` that a Runner proposes, `commit` and `cancel`.
pub(in crate::runtime) fn transaction_table(
    inner: &Rc<Inner>,
    lua: &Lua,
    transaction: &Rc<Transaction>,
    raw_effects: &[Effect],
    effects: &[Effect],
    next_timer_ms: Option<u64>,
) -> Result<Table> {
    fn open(transaction: &Weak<Transaction>) -> Result<Rc<Transaction>> {
        let open = transaction.upgrade();
        open.ok_or_else(|| {
            let message = "a proposal is committed or cancelled before its function returns";
            mlua::Error::runtime(message)
        })
    }
    let table = lua.create_table()?;
    table.raw_set("origin", transaction.origin.as_str())?;
    let raw_proposed = raw_effects.to_vec();
    let effects = effects.iter();
    let effects = effects.map(|effect| effect_table(inner, lua, effect));
    let effects = effects.collect::<Result<Vec<_>>>()?;
    table.raw_set("effects", lua.create_sequence_from(effects)?)?;
    // Stored in an infallible Rust Cell read via __index so `table.freeze(fx); fx:commit()` stays atomic.
    let next_timer_cell = Rc::new(std::cell::Cell::new(
        next_timer_ms.map(|ms| Duration::from_millis(ms).as_secs_f64()),
    ));

    let weak = Rc::downgrade(transaction);
    let next_timer_for_commit = Rc::clone(&next_timer_cell);
    let commit = lua.create_function(move |lua, fx: Table| {
        let transaction = open(&weak)?;
        if transaction.status.get() != Status::Open {
            return Ok(false);
        }
        let here = Here::of(lua)?;
        let effects: Table = fx.raw_get("effects")?;
        if effects.raw_len() > MAX_EFFECTS {
            return fail(format!("a transaction has up to {MAX_EFFECTS} effects"));
        }
        // If the commit fails, the script can try again with as much as before.
        let budget = &mut { transaction.budget };
        let effects = Room::default().list(&effects, |_, value| {
            let effect = read_effect(&here, value, &transaction.handed)?;
            budget.charge(effect.wire_bytes())?;
            here.spend_effect()?;
            Ok(effect)
        })?;
        let origin_applied = here.inner.commit(&transaction, &effects, budget)?;
        next_timer_for_commit.set(reconcile_committed_next_timer(
            next_timer_ms,
            &raw_proposed,
            &origin_applied,
        ));
        Ok(true)
    })?;
    table.raw_set("commit", commit)?;
    let weak = Rc::downgrade(transaction);
    let cancel = lua.create_function(move |lua, (_, reason): (Table, Option<Text>)| {
        let transaction = open(&weak)?;
        if transaction.status.get() != Status::Open {
            return Ok(false);
        }
        transaction.status.set(Status::Aborted);
        let reason = reason.map_or_else(|| "the script cancelled it".to_owned(), |text| text.0);
        let host = &Here::of(lua)?.inner.host;
        host.abort(&transaction.origin, transaction.tx_id, &reason);
        Ok(true)
    })?;
    table.raw_set("cancel", cancel)?;

    let meta = lua.create_table()?;
    let unknown = |name: &str| fail(format!("a proposal has no field `{name}`"));
    let index = lua.create_function(move |_, (_, Text(name)): (Table, Text)| {
        if name == "next_timer" {
            return Ok(match next_timer_cell.get() {
                Some(secs) => mlua::Value::Number(secs),
                None => mlua::Value::Nil,
            });
        }
        unknown(&name)
    })?;
    meta.raw_set("__index", index)?;
    let set = lua.create_function(
        move |_, (_, Text(name), _): (Table, Text, mlua::Value)| -> Result<()> {
            unknown(&name).map(drop)
        },
    )?;
    meta.raw_set("__newindex", set)?;
    table.set_metatable(Some(meta))?;
    Ok(table)
}

/// `space.invoke("<galaxy>", { actor = …, kind = … , … }, function(fx, failed) … end)`
fn invoke(
    lua: &Lua,
    (Text(origin), options, function): (Text, Table, Function),
) -> Result<Registered> {
    let here = Here::of(lua)?;
    let actor: AnyUserData = options.get("actor")?;
    let actor = held(&actor)?;
    if let Handle::Visitor(visitor) = actor {
        here.check_reach(visitor)?;
    }
    let mut payload = wire_fields(&here, &mlua::Value::Table(options), &[])?;
    payload.remove("actor");
    let kind = payload.remove("kind").unwrap_or_default();
    let call = serde_json::json!({ "kind": kind, "payload": payload });
    let call: Call = serde_json::from_value(call)
        .map_err(|error| mlua::Error::runtime(format!("a Runner cannot run this: {error}")))?;
    here.check_running()?;
    here.check_room()?;
    let waiting = {
        let state = here.inner.state.borrow();
        state.registry.invocations_of(here.vm, actor)
    };
    let most = here.inner.limits.max_requests_per_visitor;
    if waiting >= most {
        return fail(format!(
            "Runners have yet to answer {most} calls of the package for this one"
        ));
    }
    here.spend_effect()?;
    here.inner.check_current(&origin)?;
    let subject = match actor {
        Handle::Visitor(id) => sg_runner::Subject::Visitor(id),
        Handle::Object(id) => sg_runner::Subject::Object(id),
    };
    let invoked = here.inner.host.invoke(&origin, subject, call);
    let kind = Kind::Invocation {
        origin,
        tx_id: invoked.map_err(mlua::Error::runtime)?,
        actor,
        due: here.inner.host.now() + here.inner.limits.answer_time,
    };
    here.register(kind, Some(function))
}

/// `space.transform("<direction>", { from = "<galaxy>", to = "<galaxy>" }, function(it, way) … end)`
fn add_transform(
    lua: &Lua,
    (Text(direction), options, function): (Text, Table, Function),
) -> Result<Registered> {
    let here = Here::of(lua)?;
    let direction = match direction.as_str() {
        "input" => Direction::Input,
        "projection" => Direction::Projection,
        "effects" => Direction::Effects,
        "presentation" => Direction::Presentation,
        other => {
            return fail(format!(
                "`{other}` is no direction: they are `input`, `projection`, `effects` and \
                 `presentation`"
            ));
        }
    };
    let (mut from, mut to) = (None, None);
    for pair in options.pairs::<Text, Text>() {
        let (Text(name), Text(origin)) = pair?;
        if !here.inner.catalogs.contains_key(&origin) {
            return fail(format!("the space pins no Catalog of `{origin}`"));
        }
        match name.as_str() {
            "from" => from = Some(origin),
            "to" if direction != Direction::Input => to = Some(origin),
            "to" => return fail("an input goes to the space, and to no galaxy"),
            _ => return fail(format!("a transform has no option `{name}`")),
        }
    }
    let kind = Kind::Transform {
        direction,
        from,
        to,
    };
    here.register(kind, Some(function))
}

pub(super) fn install(lua: &Lua, space: &Table) -> Result<()> {
    space.raw_set("transform", lua.create_function(add_transform)?)?;
    space.raw_set("invoke", lua.create_function(invoke)?)?;
    // Puts something on the shadows of a Runner without running anything there. `from` says which galaxy
    // it is from if it has no symbol to tell.
    space.raw_set(
        "project",
        lua.create_function(
            |lua, (Text(origin), effect, options): (Text, mlua::Value, Option<Table>)| {
                let here = Here::of(lua)?;
                let from = options.map(|options| options.get::<Option<Text>>("from"));
                let from = from.transpose()?.flatten().map(|from| from.0);
                if let Some(from) = from
                    .as_ref()
                    .filter(|f| !here.inner.catalogs.contains_key(*f))
                {
                    return fail(format!("the space pins no Catalog of `{from}`"));
                }
                let effect = read_effect(&here, &effect, &[])?;
                here.spend_effect()?;
                here.inner.project_onto(&origin, &effect, from.as_deref())
            },
        )?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sg_runner::SymbolKind;

    fn buff_effect(seconds: f32) -> Effect {
        Effect::BuffApplied {
            target: sg_runner::Subject::Visitor(1),
            buff: SymbolRef {
                origin: "core3".into(),
                kind: SymbolKind::Buffs,
                name: "state_buff_tumbling".into(),
                crc: 1,
            },
            seconds,
        }
    }

    fn buff_removed() -> Effect {
        Effect::BuffRemoved {
            target: sg_runner::Subject::Visitor(1),
            buff: SymbolRef {
                origin: "core3".into(),
                kind: SymbolKind::Buffs,
                name: "state_buff_tumbling".into(),
                crc: 1,
            },
        }
    }

    #[test]
    fn commit_reconciles_extended_shortened_and_indefinite_buff_timers() {
        // Extended 1s -> 30s (whether edited by proposal transform or script!)
        assert_eq!(
            reconcile_committed_next_timer(Some(1_000), &[buff_effect(1.0)], &[buff_effect(30.0)]),
            Some(30.0)
        );
        // Made indefinite 10s -> 0s
        assert_eq!(
            reconcile_committed_next_timer(Some(10_000), &[buff_effect(10.0)], &[buff_effect(0.0)]),
            None
        );
        // Ordered [applied, removed] yields None (not 30s!)
        assert_eq!(
            reconcile_committed_next_timer(
                Some(1_000),
                &[buff_effect(1.0)],
                &[buff_effect(30.0), buff_removed()]
            ),
            None
        );
        // Independent 900ms timer is NOT discarded when a 1s buff is removed (1ms tolerance, not 150ms!)
        assert_eq!(
            reconcile_committed_next_timer(Some(900), &[buff_effect(1.0)], &[]),
            Some(0.9)
        );
        // Shorter non-buff timer (3s) preserved when buff extended (60s -> 120s)
        assert_eq!(
            reconcile_committed_next_timer(
                Some(3_000),
                &[buff_effect(60.0)],
                &[buff_effect(120.0)]
            ),
            Some(3.0)
        );
        // Shorter edited buff (1.5s) tightens wakeup below non-buff timer (3s)
        assert_eq!(
            reconcile_committed_next_timer(Some(3_000), &[buff_effect(60.0)], &[buff_effect(1.5)]),
            Some(1.5)
        );
    }
}
