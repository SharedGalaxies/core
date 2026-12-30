//! `sg.shared.capability.gameplay_display.v1`: what a game looks like. Nothing here changes
//! anything but what players see.
//!
//! Each function returns whether it was done, which it is not once a visitor whom it is about has
//! left.

use super::*;
use crate::host::{Action, Attribute, State};

const WHITE: u32 = 0xFF_FFFF;

pub(super) fn table(lua: &Lua) -> Result<Table> {
    let display = lua.create_table()?;
    display.raw_set(
        "set_attribute",
        lua.create_function(
            |lua,
             (who, Text(name), current, maximum, label): (
                AnyUserData,
                Text,
                f32,
                Option<f32>,
                Option<Text>,
            )| {
                let attribute = Attribute {
                    name,
                    shown: Some((current, maximum)),
                    label: label.map(|label| label.0),
                };
                show_attribute(lua, &who, attribute)
            },
        )?,
    )?;
    display.raw_set(
        "clear_attribute",
        lua.create_function(|lua, (who, Text(name)): (AnyUserData, Text)| {
            let hidden = Attribute {
                name,
                shown: None,
                label: None,
            };
            show_attribute(lua, &who, hidden)
        })?,
    )?;
    display.raw_set(
        "set_state",
        lua.create_function(
            |lua, (who, Text(name), options): (AnyUserData, Text, Option<Table>)| {
                let mut state = State {
                    name,
                    active: true,
                    ..Default::default()
                };
                if let Some(options) = options {
                    state.label = text(&options, "label")?;
                    state.effect = text(&options, "effect")?;
                    state.seconds = options.get::<Option<f32>>("seconds")?.unwrap_or(0.0);
                }
                show_state(lua, &who, state)
            },
        )?,
    )?;
    display.raw_set(
        "clear_state",
        lua.create_function(|lua, (who, Text(name)): (AnyUserData, Text)| {
            let ended = State {
                name,
                ..Default::default()
            };
            show_state(lua, &who, ended)
        })?,
    )?;
    display.raw_set(
        "fly_text",
        lua.create_function(
            |lua, (who, Text(text), options): (AnyUserData, Text, Option<Table>)| {
                let here = Here::of(lua)?;
                let who = read_subject(&who)?;
                let (mut color, mut audience) = (WHITE, None);
                if let Some(options) = options {
                    color = options.get::<Option<u32>>("color")?.unwrap_or(WHITE);
                    audience = read_audience(&options.get("to")?)?;
                }
                here.spend_effect()?;
                let host = &here.inner.host;
                let shown = host.show_fly_text(who, text, color, audience.clone());
                here.was_done(shown, audience.as_deref())
            },
        )?,
    )?;
    display.raw_set("act", lua.create_function(act)?)?;
    display.set_readonly(true);
    Ok(display)
}

fn text(options: &Table, name: &str) -> Result<String> {
    let text = options.get::<Option<Text>>(name)?;
    Ok(text.map_or_else(String::new, |text| text.0))
}

/// A visitor, or an object that the package can change.
fn shown_subject(here: &Here, who: &AnyUserData) -> Result<Subject> {
    match held(who)? {
        Handle::Visitor(id) => Ok(Subject::Visitor(id)),
        Handle::Object(_) => own_object(here, who).map(Subject::Object),
    }
}

fn show_attribute(lua: &Lua, who: &AnyUserData, attribute: Attribute) -> Result<bool> {
    let here = Here::of(lua)?;
    let who = shown_subject(&here, who)?;
    here.spend_effect()?;
    here.was_done(here.inner.host.show_attribute(who, attribute), None)
}

fn show_state(lua: &Lua, who: &AnyUserData, state: State) -> Result<bool> {
    let here = Here::of(lua)?;
    let who = shown_subject(&here, who)?;
    here.spend_effect()?;
    here.was_done(here.inner.host.show_state(who, state), None)
}

fn act(lua: &Lua, options: Table) -> Result<bool> {
    let here = Here::of(lua)?;
    let who = |name: &str| -> Result<Option<Subject>> {
        let who: Option<AnyUserData> = options.get(name)?;
        who.map(|who| read_subject(&who)).transpose()
    };
    let Some(actor) = who("actor")? else {
        return fail("`act` needs an `actor`");
    };
    let action = Action {
        actor,
        target: who("target")?,
        animation: text(&options, "animation")?,
        reaction: text(&options, "reaction")?,
        travel_effect: text(&options, "travel_effect")?,
        effect: text(&options, "effect")?,
        audience: read_audience(&options.get("to")?)?,
    };
    here.spend_effect()?;
    let audience = action.audience.clone();
    here.was_done(here.inner.host.show_action(action), audience.as_deref())
}
