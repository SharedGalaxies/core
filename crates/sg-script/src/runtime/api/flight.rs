//! `sg.shared.capability.flight.v1`: ships, the way they point, and shots as others see them.
//! Nothing here knows of hits or damage, which are up to packages.

use sg_proto::{Rotation, Vector3};

use super::*;
use crate::host::{Flight, FlightPlace, Shot};

pub(super) fn table(lua: &Lua) -> Result<Table> {
    let flight = lua.create_table()?;
    // Puts the ship of a visitor somewhere, standing still unless the pose says otherwise.
    flight.raw_set(
        "place",
        lua.create_function(|lua, (visitor, pose): (AnyUserData, Table)| {
            let here = Here::of(lua)?;
            let Handle::Visitor(id) = held(&visitor)? else {
                return fail("only visitors fly");
            };
            let place = FlightPlace {
                place: read_place(lua, &pose)?,
                velocity: [
                    number(&pose, "vx")?,
                    number(&pose, "vy")?,
                    number(&pose, "vz")?,
                ],
                throttle: number(&pose, "throttle")?,
            };
            here.spend_effect()?;
            here.was_done(here.inner.host.place_flight(id, place), None)
        })?,
    )?;
    flight.raw_set("show_shot", lua.create_function(show_shot)?)?;
    // Where a direction of something that is turned points in the scene: `turn(pose, 0, 0, 1)` is where
    // its nose does.
    flight.raw_set(
        "turn",
        lua.create_function(|_, (turned, x, y, z): (Table, f32, f32, f32)| {
            let place = read_place_of(&turned, false)?;
            let direction = Vector3::new(x, y, z);
            let turned = rotation_of(place).turn(direction);
            // Turning can take a number out of the range of an `f32`.
            if !direction.is_finite() || !turned.is_finite() {
                return fail("a direction needs finite numbers");
            }
            Ok((turned.x, turned.y, turned.z))
        })?,
    )?;
    // The rotation that points the nose in a direction, with level wings.
    flight.raw_set(
        "look",
        lua.create_function(|lua, (x, y, z): (f32, f32, f32)| {
            let Some(ahead) = Vector3::new(x, y, z).normalized() else {
                return fail("a direction needs numbers that are not all 0");
            };
            let (yaw, up) = (ahead.x.atan2(ahead.z), ahead.y.clamp(-1.0, 1.0).asin());
            let table = lua.create_table()?;
            set_rotation(&table, parts_of(Rotation::from_angles(yaw, -up, 0.0)))?;
            Ok(table)
        })?,
    )?;
    flight.set_readonly(true);
    Ok(flight)
}

/// A finite number, or 0 if there is none.
fn number(table: &Table, name: &str) -> Result<f32> {
    match table.get::<Option<f32>>(name)? {
        None => Ok(0.0),
        Some(number) if number.is_finite() => Ok(number),
        _ => fail(format!("`{name}` has to be a finite number")),
    }
}

fn rotation_of(place: Place) -> Rotation {
    match place.rotation {
        Some([x, y, z, w]) => Rotation { x, y, z, w },
        None => Rotation::from_angles(place.yaw, 0.0, 0.0),
    }
}

/// How a visitor flies, as scripts read it.
pub(super) fn flight_table(lua: &Lua, flight: Flight) -> Result<Table> {
    let table = place_table(lua, flight.at.place)?;
    let [vx, vy, vz] = flight.at.velocity;
    for (name, value) in [("vx", vx), ("vy", vy), ("vz", vz)] {
        table.raw_set(name, value)?;
    }
    table.raw_set("speed", Vector3::new(vx, vy, vz).length())?;
    table.raw_set("throttle", flight.at.throttle)?;
    table.raw_set("template", flight.template)?;
    table.raw_set("asset_pack", flight.asset_pack)?;
    table.raw_set("ship_name", flight.ship_name)?;
    Ok(table)
}

fn show_shot(lua: &Lua, options: Table) -> Result<bool> {
    let here = Here::of(lua)?;
    let who = |name: &str| -> Result<Option<Subject>> {
        let who: Option<AnyUserData> = options.get(name)?;
        who.map(|who| read_subject(&who)).transpose()
    };
    let Some(shooter) = who("from")? else {
        return fail("a shot needs someone or something that it is `from`");
    };
    let shot = Shot {
        shooter,
        target: who("target")?,
        weapon: options
            .get::<Option<Text>>("weapon")?
            .map_or_else(String::new, |weapon| weapon.0),
        mount: options.get::<Option<u32>>("mount")?.unwrap_or(0),
        origin: [
            number(&options, "x")?,
            number(&options, "y")?,
            number(&options, "z")?,
        ],
        direction: [
            number(&options, "dx")?,
            number(&options, "dy")?,
            number(&options, "dz")?,
        ],
        audience: read_audience(&options.get("to")?)?,
    };
    here.spend_effect()?;
    let audience = shot.audience.clone();
    here.was_done(here.inner.host.show_shot(shot), audience.as_deref())
}
