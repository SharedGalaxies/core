//! `sg.server.capability.double_hooks.v1`: rules for what the unsaved doubles of visitors do, and
//! requests to their galaxies.

use super::*;
use crate::host::{NumberRule, OriginRequest, Rule, Rules};

pub(super) fn table(lua: &Lua) -> Result<Table> {
    let hooks = lua.create_table()?;
    hooks.raw_set("add_rules", lua.create_function(add_rules)?)?;
    hooks.raw_set(
        "call",
        lua.create_function(
            |lua,
             (visitor, Text(operation), args, function): (
                AnyUserData,
                Text,
                Option<Table>,
                Option<Function>,
            )| {
                let (args, target) = read_args(args)?;
                let request = OriginRequest::Call {
                    operation,
                    args,
                    target,
                };
                ask(lua, &visitor, request, function)
            },
        )?,
    )?;
    hooks.raw_set(
        "table",
        lua.create_function(
            |lua,
             (visitor, Text(table), Text(row), function): (AnyUserData, Text, Text, Function)| {
                let request = OriginRequest::Lookup { table, row };
                ask(lua, &visitor, request, Some(function))
            },
        )?,
    )?;
    hooks.set_readonly(true);
    Ok(hooks)
}

/// Sets rules up for one visitor or for everyone, until they are cancelled or the script stops.
fn add_rules(lua: &Lua, (rules, visitor): (Table, Option<AnyUserData>)) -> Result<Registered> {
    let here = Here::of(lua)?;
    let visitor = visitor.map(|visitor| visitor_of(&visitor)).transpose()?;
    if let Some(visitor) = visitor {
        here.check_reach(visitor)?;
    }
    let rules = Room::default().list(&rules, |room, rule| match rule {
        mlua::Value::Table(rule) => read_rule(room, rule),
        _ => fail("a rule is a table"),
    })?;
    here.check_running()?;
    here.check_room()?;
    here.spend_effect()?;
    let rules = Rules {
        visitor,
        modules: here.inner.program.is_for(here.vm),
        rules,
    };
    let added = here.inner.host.add_rules(here.package(), rules);
    let id = added.map_err(mlua::Error::runtime)?;
    here.register(Kind::Rules { id, visitor }, None)
}

fn read_rule(room: &mut Room, rule: &Table) -> Result<Rule> {
    // A rule that means something else than its author thinks can go unnoticed for long.
    const FIELDS: [&str; 8] = [
        "commands",
        "tags",
        "block",
        "suppress",
        "suppress_fly_text",
        "multiply",
        "set",
        "notice",
    ];
    for pair in rule.pairs::<mlua::Value, mlua::Value>() {
        let name = room.text(&pair?.0)?;
        if !FIELDS.contains(&name.as_str()) {
            return fail(format!("a rule has no `{name}`"));
        }
    }
    let mut list = |name: &str| match rule.get::<Option<Table>>(name)? {
        Some(list) => room.list(&list, Room::text),
        None => Ok(Vec::new()),
    };
    let (commands, tags, suppress) = (list("commands")?, list("tags")?, list("suppress")?);
    let is_set = |name: &str| match rule.get(name)? {
        mlua::Value::Nil => Ok(false),
        mlua::Value::Boolean(is_set) => Ok(is_set),
        _ => fail(format!("`{name}` of a rule is true or false")),
    };
    let mut numbers = Vec::new();
    for (field, replaces) in [("multiply", false), ("set", true)] {
        let Some(table) = rule.get::<Option<Table>>(field)? else {
            continue;
        };
        for pair in table.pairs::<mlua::Value, f32>() {
            let (name, number) = pair?;
            let name = room.text(&name)?;
            numbers.push(NumberRule {
                name,
                number,
                replaces,
            });
        }
    }
    numbers.sort_by(|a, b| a.name.cmp(&b.name));
    let notice = match rule.get("notice")? {
        mlua::Value::Nil => String::new(),
        notice => room.text(&notice)?,
    };
    Ok(Rule {
        commands: commands.iter().map(|name| name.to_lowercase()).collect(),
        tags,
        block: is_set("block")?,
        suppress,
        suppress_fly_text: is_set("suppress_fly_text")?,
        numbers,
        notice,
    })
}

/// Takes the `target` out of the arguments of a call. A galaxy knows visitors and objects by ids of
/// its own, so that none can be among the rest.
fn read_args(args: Option<Table>) -> Result<(serde_json::Value, Option<Subject>)> {
    let mut fields = match args {
        None => Default::default(),
        Some(args) => match Value::from_lua(&mlua::Value::Table(args))? {
            Value::Map(fields) => fields,
            _ => return fail("the arguments of a call have names"),
        },
    };
    let target = match fields.get("target") {
        Some(Value::Visitor(id)) => Some(Subject::Visitor(*id)),
        Some(Value::Object(id)) => Some(Subject::Object(*id)),
        _ => None,
    };
    if target.is_some() {
        fields.remove("target");
    }
    let args = Value::Map(fields).to_json();
    Ok((args.map_err(mlua::Error::external)?, target))
}

fn visitor_of(visitor: &AnyUserData) -> Result<u64> {
    match held(visitor)? {
        Handle::Visitor(id) => Ok(id),
        Handle::Object(_) => fail("expected a visitor"),
    }
}

/// Asks the galaxy of a visitor. `function` gets the result, or nil and what went wrong.
fn ask(
    lua: &Lua,
    visitor: &AnyUserData,
    request: OriginRequest,
    function: Option<Function>,
) -> Result<Registered> {
    let here = Here::of(lua)?;
    let visitor = visitor_of(visitor)?;
    here.check_reach(visitor)?;
    here.check_running()?;
    here.check_room()?;
    let waiting = {
        let state = here.inner.state.borrow();
        state.registry.requests_of(here.vm, visitor)
    };
    let most = here.inner.limits.max_requests_per_visitor;
    if waiting >= most {
        return fail(format!(
            "the visitor's galaxy has yet to answer {most} requests of the package"
        ));
    }
    here.spend_effect()?;
    let asked = here.inner.host.ask_origin(here.package(), visitor, request);
    let kind = Kind::Request {
        visitor,
        id: asked.map_err(mlua::Error::runtime)?,
        due: here.inner.host.now() + here.inner.limits.answer_time,
    };
    here.register(kind, function)
}
