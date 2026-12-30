//! Builds a [`Catalog`] from the text that engines are built from.
//!
//! An Origin Runner emits its Catalog from what it has loaded, and that is the one a Shared Space
//! pins. This is for development and tests, where no Runner is at hand.

use std::collections::BTreeMap;
use std::path::Path;
use std::{fs, io};

use serde_json::Value;
use sg_assets::swg_crc32_normalized;

use crate::catalog::{
    Buff, BuffEffect, Catalog, Command, Skill, State, Table, Template, CATALOG_SCHEMA_VERSION,
};

/// Why source text cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("cannot read {path}: {source}")]
    Unreadable { path: String, source: io::Error },
    #[error("{path}: {message}")]
    Malformed { path: String, message: String },
}

fn malformed(path: &str, message: impl Into<String>) -> SourceError {
    SourceError::Malformed {
        path: path.to_owned(),
        message: message.into(),
    }
}

/// Reads a file. Those of the engines are older than UTF-8.
fn read(root: &Path, path: &str) -> Result<String, SourceError> {
    match fs::read(root.join(path)) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(source) => Err(SourceError::Unreadable {
            path: root.join(path).display().to_string(),
            source,
        }),
    }
}

/// A row of a `.tab` file by column, with the defaults filled in.
type Row = BTreeMap<String, Value>;

/// Reads a `.tab` file: the names of its columns, their types, and the rows.
fn read_tab(root: &Path, path: &str) -> Result<(Vec<String>, Vec<Row>), SourceError> {
    let text = read(root, path)?;
    let mut lines = text.lines().map(|line| line.trim_end_matches('\r'));
    let (Some(names), Some(types)) = (lines.next(), lines.next()) else {
        return Err(malformed(
            path,
            "a table has a line of names and one of types",
        ));
    };
    let names: Vec<String> = names.split('\t').map(str::to_owned).collect();
    let types: Vec<&str> = types.split('\t').collect();
    if names.len() != types.len() {
        return Err(malformed(path, "there are not as many types as names"));
    }
    let mut rows = Vec::new();
    for (number, line) in (3..).zip(lines).filter(|(_, line)| !line.trim().is_empty()) {
        let mut cells = line.split('\t');
        let mut row = Row::new();
        for (name, kind) in names.iter().zip(&types) {
            let cell = cells.next().unwrap_or("").trim();
            let value = read_cell(kind, cell)
                .map_err(|message| malformed(path, format!("line {number}, {name}: {message}")))?;
            row.insert(name.clone(), value);
        }
        rows.push(row);
    }
    Ok((names, rows))
}

/// Reads a cell of a type such as `f`, `b[1]` or `e(self=0,group=1)[group]`. Names of an enumeration
/// stay names.
fn read_cell(kind: &str, cell: &str) -> Result<Value, String> {
    let (kind, default) = match kind.rsplit_once('[') {
        Some((kind, default)) => (kind, default.trim_end_matches(']')),
        None => (kind, ""),
    };
    let cell = if cell.is_empty() { default } else { cell };
    let number = |cell: &str| match cell {
        "" => Ok(0.0),
        cell => leading_number(cell).ok_or_else(|| format!("`{cell}` is no number")),
    };
    Ok(match kind.chars().next().map(|c| c.to_ascii_lowercase()) {
        Some('i') => (number(cell)? as i64).into(),
        Some('f') => number(cell)?.into(),
        Some('b') => (number(cell)? != 0.0).into(),
        _ => cell.into(),
    })
}

/// Reads a number as the engines' `atof` does, which takes what a cell begins with. A spreadsheet has
/// made `01. Mai` of a few numbers in the command table of Restoration, which its engine reads as 1.
fn leading_number(cell: &str) -> Option<f64> {
    if let Ok(number) = cell.parse() {
        return Some(number);
    }
    let end = cell.find(|c: char| !matches!(c, '0'..='9' | '.' | '-' | '+'))?;
    let number = cell[..end].parse().ok()?;
    tracing::warn!(cell, number, "a cell for a number has more than that");
    Some(number)
}

/// Takes a text out of a row. `None` if it is empty.
fn text(row: &mut Row, column: &str) -> Option<String> {
    match row.remove(column) {
        Some(Value::String(text)) if !text.is_empty() => Some(text),
        _ => None,
    }
}

fn number(row: &mut Row, column: &str) -> Option<f64> {
    row.remove(column)?.as_f64()
}

/// The table of an engine that a `.tab` file becomes.
fn table_name(path: &str) -> String {
    format!("{}.iff", path.trim_end_matches(".tab"))
}

/// Builds the Catalog of an engine of SWG Source or Restoration from its `dsrc`: `root` is
/// `sku.0/sys.shared/compiled/game`.
pub fn soe(origin_id: &str, root: &Path) -> Result<Catalog, SourceError> {
    const BUFFS: &str = "datatables/buff/buff.tab";
    const COMMANDS: &str = "datatables/command/command_table.tab";
    const SKILLS: &str = "datatables/skill/skills.tab";
    const STATES: &str = "datatables/include/state.tab";
    let mut catalog = Catalog {
        origin_id: origin_id.to_owned(),
        schema_version: CATALOG_SCHEMA_VERSION,
        ..Catalog::default()
    };
    for table in ["ui_buff", "cmd_n"] {
        for line in read(root, &format!("string/en/{table}.tab"))?.lines() {
            if let Some((key, text)) = line.split_once('\t') {
                let key = format!("{table}:{key}");
                catalog.strings.insert(key, text.to_owned());
            }
        }
    }
    let mut tables = BTreeMap::new();
    let mut rows_of = |path: &str| -> Result<Vec<Row>, SourceError> {
        let (columns, rows) = read_tab(root, path)?;
        let count = rows.len();
        tables.insert(
            table_name(path),
            Table {
                columns,
                rows: count,
            },
        );
        Ok(rows)
    };

    for mut row in rows_of(BUFFS)? {
        let Some(name) = text(&mut row, "NAME") else {
            continue;
        };
        // One cell can name several.
        for path in ["PARTICLE", "STANCE_PARTICLE"] {
            let paths = row.get(path).and_then(Value::as_str).unwrap_or("");
            for path in paths.split(',').filter(|path| path.contains('/')) {
                add_template(&mut catalog, path);
            }
        }
        let effects = (1..=5).filter_map(|index| {
            let name = text(&mut row, &format!("EFFECT{index}_PARAM"));
            let value = number(&mut row, &format!("EFFECT{index}_VALUE"));
            Some(BuffEffect {
                name: name?,
                value: value?,
            })
        });
        let effects = effects.collect();
        let buff = Buff {
            // `getStringCrc(name.toLowerCase())` in `script.library.buff`.
            crc: swg_crc32_normalized(&name),
            display_name: catalog.strings.get(&format!("cmd_n:{name}")).cloned(),
            description: catalog.strings.get(&format!("ui_buff:{name}")).cloned(),
            icon: text(&mut row, "ICON"),
            duration: number(&mut row, "DURATION"),
            debuff: row.remove("DEBUFF").and_then(|debuff| debuff.as_bool()),
            effects,
            native: row,
        };
        // Their names do not depend on the case, and some are there twice. The later one counts.
        catalog.buffs.retain(|other, known| {
            let is_other = known.crc != buff.crc;
            if !is_other {
                tracing::warn!(other, name, "the table of buffs has a row twice");
            }
            is_other
        });
        catalog.buffs.insert(name, buff);
    }

    for mut row in rows_of(COMMANDS)? {
        let Some(name) = text(&mut row, "commandName") else {
            continue;
        };
        let command = Command {
            crc: swg_crc32_normalized(&name),
            display_name: catalog.strings.get(&format!("cmd_n:{name}")).cloned(),
            cooldown: number(&mut row, "cooldownTime"),
            native: row,
        };
        if catalog.commands.insert(name.clone(), command).is_some() {
            tracing::warn!(name, "the table of commands has a row twice");
        }
    }

    for mut row in rows_of(SKILLS)? {
        let Some(name) = text(&mut row, "NAME") else {
            continue;
        };
        let commands = text(&mut row, "COMMANDS").unwrap_or_default();
        let mods = text(&mut row, "SKILL_MODS").unwrap_or_default();
        let mods = mods.split(',').filter_map(|skill_mod| {
            let (name, value) = skill_mod.split_once('=')?;
            Some((name.trim().to_owned(), value.trim().parse().ok()?))
        });
        let skill = Skill {
            parent: text(&mut row, "PARENT"),
            commands: names(&commands),
            skill_mods: mods.collect(),
            native: row,
        };
        catalog.skills.insert(name, skill);
    }

    for mut row in rows_of(STATES)? {
        let bit = row.get("value").and_then(Value::as_u64);
        // The invalid one is -1.
        if let Some((name, bit)) = text(&mut row, "state").zip(bit.and_then(|b| b.try_into().ok()))
        {
            catalog.states.insert(name, State { bit });
        }
    }
    catalog.tables = tables;
    Ok(catalog)
}

fn names(list: &str) -> Vec<String> {
    let names = list.split(',').map(str::trim);
    names
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

fn add_template(catalog: &mut Catalog, path: &str) {
    let crc = swg_crc32_normalized(path);
    catalog.templates.insert(path.to_owned(), Template { crc });
}

/// Builds the Catalog of SWGEmu Core3 from its source: `root` is `MMOCoreORB`. Its skills are in a
/// binary file and are left out.
pub fn core3(origin_id: &str, root: &Path) -> Result<Catalog, SourceError> {
    const BUFFS: &str = "src/server/zone/objects/creature/buffs/BuffCRC.h";
    const STATES: &str = "src/templates/params/creature/CreatureState.h";
    const COMMANDS: &str = "bin/scripts/commands";
    let mut catalog = Catalog {
        origin_id: origin_id.to_owned(),
        schema_version: CATALOG_SCHEMA_VERSION,
        ..Catalog::default()
    };
    for (name, value) in enumerators(BUFFS, &read(root, BUFFS)?)? {
        let crc =
            u32::try_from(value).map_err(|_| malformed(BUFFS, format!("{name} is no CRC")))?;
        let buff = Buff {
            crc,
            ..Buff::default()
        };
        catalog.buffs.insert(name, buff);
    }
    for (name, value) in enumerators(STATES, &read(root, STATES)?)? {
        if value.is_power_of_two() {
            let bit = value.trailing_zeros();
            catalog.states.insert(name, State { bit });
        }
    }

    let directory = root.join(COMMANDS);
    let unreadable = |source| SourceError::Unreadable {
        path: directory.display().to_string(),
        source,
    };
    for file in fs::read_dir(&directory).map_err(unreadable)? {
        let file = file.map_err(unreadable)?.file_name();
        let Some(file) = file.to_str().filter(|file| file.ends_with(".lua")) else {
            continue;
        };
        let mut native = lua_fields(&read(&directory, file)?);
        // A few files there only load the others.
        let Some(name) = text(&mut native, "name") else {
            continue;
        };
        if let Some(effect) = native.get("clientEffect").and_then(Value::as_str) {
            add_template(&mut catalog, effect);
        }
        let command = Command {
            crc: swg_crc32_normalized(&name),
            native,
            ..Command::default()
        };
        catalog.commands.insert(name, command);
    }
    Ok(catalog)
}

/// The enumerators of a C++ header that have a hexadecimal value.
fn enumerators(path: &str, header: &str) -> Result<Vec<(String, u64)>, SourceError> {
    let mut found = Vec::new();
    for line in header.lines() {
        let line = line.split("//").next().unwrap_or("");
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim().trim_end_matches(','));
        let is_name = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_';
        let Some(value) = value
            .strip_prefix("0x")
            .filter(|_| name.bytes().all(is_name))
        else {
            continue;
        };
        let value = u64::from_str_radix(value, 16)
            .map_err(|_| malformed(path, format!("{name} has no value")))?;
        found.push((name.to_owned(), value));
    }
    Ok(found)
}

/// The fields of a table that holds only constants, one on a line, as Core3's commands do.
fn lua_fields(script: &str) -> Row {
    let lines = script
        .lines()
        .map(|line| line.split("--").next().unwrap_or(""));
    let fields = lines.filter_map(|line| {
        let (name, value) = line.split_once('=')?;
        let value = value.trim().trim_end_matches(',').trim();
        if value.is_empty() || value.contains(['{', '(']) {
            return None;
        }
        let value = match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            Some(text) => text.into(),
            None => value
                .parse::<f64>()
                .map_or_else(|_| value.into(), Value::from),
        };
        Some((name.trim().to_owned(), value))
    });
    fields.collect()
}
