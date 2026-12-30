//! Data that passes between packages, and between scripts and the Shared Space.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::host::VisitorInfo;

/// Most values in one [`Value`], counting each element of a table.
const MAX_ELEMENTS: usize = 4096;
const MAX_DEPTH: usize = 16;
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// A copy of a Luau value. Packages have separate Luau states, so nothing is shared.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Nil,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
    /// A visitor, by visit.
    Visitor(u64),
    /// An object in the scene.
    Object(u64),
}

/// Why a Luau value cannot be passed on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ValueError {
    #[error("a {0} cannot be passed on here")]
    Unsupported(&'static str),
    #[error("the keys of a table are either names, or the numbers from 1 on without a gap")]
    MixedKeys,
    #[error("the data is too large or too deeply nested")]
    TooLarge,
}

impl From<serde_json::Value> for Value {
    fn from(json: serde_json::Value) -> Self {
        match json {
            serde_json::Value::Null => Self::Nil,
            serde_json::Value::Bool(value) => Self::Bool(value),
            serde_json::Value::Number(value) => Self::Number(value.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(text) => Self::Text(text),
            serde_json::Value::Array(items) => {
                Self::List(items.into_iter().map(Into::into).collect())
            }
            serde_json::Value::Object(fields) => Self::Map(
                fields
                    .into_iter()
                    .map(|(key, value)| (key, value.into()))
                    .collect(),
            ),
        }
    }
}

impl Value {
    /// The value as JSON, with whole numbers written as such. A visitor or object has none, nor has a
    /// number that is not finite.
    pub fn to_json(&self) -> Result<serde_json::Value, ValueError> {
        /// Up to here, every whole number is exact.
        const EXACT: f64 = 9_007_199_254_740_992.0;
        Ok(match self {
            Self::Nil => serde_json::Value::Null,
            Self::Bool(value) => (*value).into(),
            Self::Number(value) if value.fract() == 0.0 && value.abs() <= EXACT => {
                (*value as i64).into()
            }
            Self::Number(value) => serde_json::Number::from_f64(*value)
                .ok_or(ValueError::Unsupported("number that is not finite"))?
                .into(),
            Self::Text(text) => text.as_str().into(),
            Self::List(items) => {
                let items = items.iter().map(Self::to_json);
                serde_json::Value::Array(items.collect::<Result<_, _>>()?)
            }
            Self::Map(fields) => {
                let fields = fields.iter();
                let fields = fields.map(|(key, value)| Ok((key.clone(), value.to_json()?)));
                serde_json::Value::Object(fields.collect::<Result<_, _>>()?)
            }
            Self::Visitor(_) => return Err(ValueError::Unsupported("visitor")),
            Self::Object(_) => return Err(ValueError::Unsupported("object")),
        })
    }
}

impl From<toml::Value> for Value {
    fn from(value: toml::Value) -> Self {
        match value {
            toml::Value::String(text) => Self::Text(text),
            toml::Value::Integer(number) => Self::Number(number as f64),
            toml::Value::Float(number) => Self::Number(number),
            toml::Value::Boolean(value) => Self::Bool(value),
            toml::Value::Datetime(time) => Self::Text(time.to_string()),
            toml::Value::Array(items) => Self::List(items.into_iter().map(Into::into).collect()),
            toml::Value::Table(fields) => Self::Map(
                fields
                    .into_iter()
                    .map(|(key, value)| (key, value.into()))
                    .collect(),
            ),
        }
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

/// A visitor or object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Handle {
    Visitor(u64),
    Object(u64),
}

/// A [`Handle`] as a script holds it, with what is known of a visitor who may be gone by now.
pub(crate) struct Held {
    pub handle: Handle,
    pub visitor: Option<Rc<VisitorInfo>>,
}

/// Text that a script gives, which is measured before it is copied.
pub(crate) struct Text(pub String);

impl mlua::FromLua for Text {
    fn from_lua(value: mlua::Value, _: &mlua::Lua) -> mlua::Result<Self> {
        Room::default().text(&value).map(Self)
    }
}

/// Counts down what is left of the bounds on a [`Value`], or on several that belong together.
pub(crate) struct Room {
    elements: usize,
    text: usize,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            elements: MAX_ELEMENTS,
            text: MAX_TEXT_BYTES,
        }
    }
}

impl Room {
    /// Copies a string, or a number as a string.
    pub fn text(&mut self, value: &mlua::Value) -> mlua::Result<String> {
        match value {
            mlua::Value::String(text) => self.string(text),
            mlua::Value::Integer(_) | mlua::Value::Number(_) => {
                let text = value.to_string()?;
                self.take(0, text.len()).map_err(mlua::Error::external)?;
                Ok(text)
            }
            other => {
                let message = format!("expected text and got a {}", other.type_name());
                Err(mlua::Error::runtime(message))
            }
        }
    }

    /// Copies a string. Bytes that are not UTF-8 are replaced, which can make it three times as long.
    fn string(&mut self, text: &mlua::LuaString) -> mlua::Result<String> {
        let bytes = text.as_bytes();
        self.take(0, bytes.len()).map_err(mlua::Error::external)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let more = text.len().saturating_sub(bytes.len());
        self.take(0, more).map_err(mlua::Error::external)?;
        Ok(text)
    }

    /// Copies a list of what `read` makes of each of its elements. It is an error if the table has
    /// anything else in it, or a gap.
    pub fn list<T>(
        &mut self,
        list: &mlua::Table,
        mut read: impl FnMut(&mut Self, &mlua::Value) -> mlua::Result<T>,
    ) -> mlua::Result<Vec<T>> {
        let length = list.raw_len();
        self.take(length, 0).map_err(mlua::Error::external)?;
        if !has_only_items(list, length)? {
            return Err(mlua::Error::runtime(
                "the keys of a list are the numbers from 1 on without a gap",
            ));
        }
        (1..=length)
            .map(|index| read(self, &list.raw_get(index)?))
            .collect()
    }

    fn take(&mut self, elements: usize, text: usize) -> Result<(), ValueError> {
        self.elements = self
            .elements
            .checked_sub(elements)
            .ok_or(ValueError::TooLarge)?;
        self.text = self.text.checked_sub(text).ok_or(ValueError::TooLarge)?;
        Ok(())
    }
}

impl Value {
    pub(crate) fn from_lua(value: &mlua::Value) -> mlua::Result<Self> {
        read(value, &mut Room::default(), 0)
    }

    /// Copies the value into `lua`. `handle` finds the script's object for a visitor or object.
    pub(crate) fn to_lua(
        &self,
        lua: &mlua::Lua,
        handle: &dyn Fn(Handle) -> mlua::Result<mlua::Value>,
    ) -> mlua::Result<mlua::Value> {
        Ok(match self {
            Self::Nil => mlua::Value::Nil,
            Self::Bool(value) => mlua::Value::Boolean(*value),
            Self::Number(value) => mlua::Value::Number(*value),
            Self::Text(text) => mlua::Value::String(lua.create_string(text)?),
            Self::List(items) => {
                let table = lua.create_table_with_capacity(items.len(), 0)?;
                for (index, item) in items.iter().enumerate() {
                    table.raw_set(index + 1, item.to_lua(lua, handle)?)?;
                }
                mlua::Value::Table(table)
            }
            Self::Map(fields) => {
                let table = lua.create_table_with_capacity(0, fields.len())?;
                for (key, value) in fields {
                    table.raw_set(key.as_str(), value.to_lua(lua, handle)?)?;
                }
                mlua::Value::Table(table)
            }
            Self::Visitor(id) => handle(Handle::Visitor(*id))?,
            Self::Object(id) => handle(Handle::Object(*id))?,
        })
    }
}

/// Whether the keys of a table are exactly the numbers from 1 to its `length`.
///
/// The length says nothing of other keys, nor of gaps before it. No key comes twice, so as many as the
/// length, all of them within it, are all that there should be.
fn has_only_items(table: &mlua::Table, length: usize) -> mlua::Result<bool> {
    let mut keys = 0;
    for pair in table.pairs::<mlua::Value, mlua::Value>() {
        let (key, _) = pair?;
        let index = key.as_usize();
        if !index.is_some_and(|index| (1..=length).contains(&index)) {
            return Ok(false);
        }
        keys += 1;
    }
    Ok(keys == length)
}

fn read(value: &mlua::Value, room: &mut Room, depth: usize) -> mlua::Result<Value> {
    let fail = |error: ValueError| Err(mlua::Error::external(error));
    if depth > MAX_DEPTH {
        return fail(ValueError::TooLarge);
    }
    room.take(1, 0).map_err(mlua::Error::external)?;
    Ok(match value {
        mlua::Value::Nil => Value::Nil,
        mlua::Value::Boolean(value) => Value::Bool(*value),
        mlua::Value::Integer(value) => Value::Number(*value as f64),
        mlua::Value::Number(value) => Value::Number(*value),
        mlua::Value::String(text) => Value::Text(room.string(text)?),
        mlua::Value::UserData(data) => match data.borrow::<Held>() {
            Ok(held) => match held.handle {
                Handle::Visitor(id) => Value::Visitor(id),
                Handle::Object(id) => Value::Object(id),
            },
            Err(_) => return fail(ValueError::Unsupported("userdata")),
        },
        mlua::Value::Table(table) => {
            let length = table.raw_len();
            if length > 0 {
                room.take(0, length).map_err(mlua::Error::external)?;
                if !has_only_items(table, length)? {
                    return fail(ValueError::MixedKeys);
                }
                let mut items = Vec::new();
                for index in 1..=length {
                    items.push(read(&table.raw_get(index)?, room, depth + 1)?);
                }
                return Ok(Value::List(items));
            }
            let mut fields = BTreeMap::new();
            for pair in table.pairs::<mlua::Value, mlua::Value>() {
                let (key, value) = pair?;
                let mlua::Value::String(key) = key else {
                    return fail(ValueError::MixedKeys);
                };
                let key = room.string(&key)?;
                fields.insert(key, read(&value, room, depth + 1)?);
            }
            Value::Map(fields)
        }
        other => return fail(ValueError::Unsupported(other.type_name())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passed_on(table: &str) -> Result<Value, String> {
        let lua = mlua::Lua::new();
        let table = lua.load(table).eval().unwrap();
        Value::from_lua(&table).map_err(|error| error.to_string())
    }

    /// Tables that are neither a list nor empty.
    const NO_LISTS: [&str; 9] = [
        "{ [0] = 'a', [1] = 'b' }",
        "{ [0] = 'a' }",
        "{ [-1] = 'a', [1] = 'b' }",
        "{ [1] = 'a', [1.5] = 'b' }",
        "{ [1] = 'a', [math.huge] = 'b' }",
        "{ [2] = 'b' }",
        "{ 'a', nil, 'c' }",
        "{ [1] = 'a', [2] = 'b', [4] = 'd' }",
        "{ 'a', name = 'b' }",
    ];

    #[test]
    fn a_list_has_the_numbers_from_1_on_as_keys() {
        let list = Value::List(vec!["a".into(), "b".into()]);
        for table in ["{ 'a', 'b' }", "{ [2] = 'b', [1] = 'a' }"] {
            assert_eq!(passed_on(table), Ok(list.clone()), "{table}");
        }
        assert_eq!(passed_on("{}"), Ok(Value::Map(BTreeMap::new())));

        for table in NO_LISTS {
            let error = passed_on(table).expect_err(table);
            assert!(error.contains("without a gap"), "{table}: {error}");
        }
    }

    #[test]
    fn a_list_of_one_kind_is_read_whole_or_not_at_all() {
        let lua = mlua::Lua::new();
        let texts = |table: &str| {
            let table = lua.load(table).eval().unwrap();
            let texts = Room::default().list(&table, Room::text);
            texts.map_err(|error| error.to_string())
        };
        for (table, expected) in [
            ("{}", vec![]),
            ("{ 'a', 'b' }", vec!["a", "b"]),
            ("{ [2] = 'b', [1] = 'a' }", vec!["a", "b"]),
        ] {
            assert_eq!(texts(table).unwrap(), expected, "{table}");
        }
        for table in NO_LISTS.into_iter().chain(["{ name = 'a' }"]) {
            let error = texts(table).expect_err(table);
            assert!(error.contains("without a gap"), "{table}: {error}");
        }

        assert_eq!(texts("table.create(4096, 'x')").unwrap().len(), 4096);
        let error = texts("table.create(4097, 'x')").unwrap_err();
        assert!(error.contains("too large"), "{error}");
    }
}
