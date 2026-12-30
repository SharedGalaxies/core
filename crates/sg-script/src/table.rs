//! Data tables in the `.tab` format of SWG servers.

use std::collections::BTreeMap;

use crate::value::Value;

enum Kind {
    Text,
    Number,
    Bool,
    /// The names of numbers.
    Enum(BTreeMap<String, f64>),
    /// The names of bits, which a cell lists.
    Flags(BTreeMap<String, u32>),
    Comment,
}

/// Most cells in the tables of a package, with those of comments, and counting each row and each name
/// in a column type as one more.
const MAX_CELLS: usize = 256 * 1024;
/// Most memory that they take up. The scripts of a package could not load more than this.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// What a cell takes up besides its texts.
const CELL_BYTES: usize = size_of::<(String, Value)>();

/// What is left of the bounds on the tables of a package. A short line stands for a cell in every
/// column, so that a small file can hold a very large table.
pub(crate) struct Room {
    cells: usize,
    bytes: usize,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            cells: MAX_CELLS,
            bytes: MAX_BYTES,
        }
    }
}

impl Room {
    /// Makes room for so many more cells, and for so many bytes.
    fn take(&mut self, cells: usize, bytes: usize) -> Result<(), String> {
        let bytes = self.bytes.checked_sub(bytes);
        match (self.cells.checked_sub(cells), bytes) {
            (Some(cells), Some(bytes)) => {
                *self = Self { cells, bytes };
                Ok(())
            }
            _ => Err("holds more than the tables of a package can".into()),
        }
    }
}

struct Column {
    name: String,
    kind: Kind,
    default: String,
}

/// Reads a table: a row of column names, a row of column types, and rows of data, all separated by
/// tabs. A type is a letter and an optional default for empty cells, as in `i[5]`.
///
/// The result is a list with one map for each row. Columns of comments are left out.
pub(crate) fn parse(source: &str, room: &mut Room) -> Result<Value, String> {
    let mut lines = source.lines().enumerate();
    let mut header = |what: &str| -> Result<Vec<&str>, String> {
        let line = lines.next().map(|(_, line)| line.split('\t'));
        let mut cells = Vec::new();
        for cell in line.ok_or_else(|| format!("has no row of column {what}"))? {
            room.take(1, CELL_BYTES)?;
            cells.push(cell.trim());
        }
        Ok(cells)
    };
    let names = header("names")?;
    let types = header("types")?;
    if names.len() != types.len() {
        let (names, types) = (names.len(), types.len());
        return Err(format!("has {names} column names and {types} types"));
    }
    let columns: Vec<Column> = names
        .iter()
        .zip(types)
        .map(|(name, spec)| column(name, spec, room))
        .collect::<Result<_, _>>()?;

    let mut rows = Vec::new();
    for (index, line) in lines {
        if line.trim().is_empty() {
            continue;
        }
        // Short lines and comments take as long to go through as any others.
        room.take(1 + columns.len(), CELL_BYTES)?;
        let mut cells = line.split('\t');
        let mut row = BTreeMap::new();
        for column in &columns {
            let cell = cells.next().unwrap_or("").trim();
            if matches!(column.kind, Kind::Comment) {
                continue;
            }
            let cell = if cell.is_empty() {
                column.default.as_str()
            } else {
                cell
            };
            // Whatever its type, a default is read again for each row.
            room.take(0, CELL_BYTES + column.name.len() + cell.len())?;
            let value = read(&column.kind, cell).ok_or_else(|| {
                let (line, name) = (index + 1, &column.name);
                format!("line {line}: {cell:?} does not fit the column `{name}`")
            })?;
            row.insert(column.name.clone(), value);
        }
        rows.push(Value::Map(row));
    }
    Ok(Value::List(rows))
}

fn between(text: &str, open: char, close: char) -> &str {
    match (text.find(open), text.rfind(close)) {
        (Some(start), Some(end)) if start < end => &text[start + 1..end],
        _ => "",
    }
}

fn column(name: &str, spec: &str, room: &mut Room) -> Result<Column, String> {
    let mut default = between(spec, '[', ']').to_owned();
    let mut labels = || -> Result<Vec<(String, u32)>, String> {
        between(spec, '(', ')')
            .split(',')
            .filter(|label| !label.trim().is_empty())
            .map(|label| {
                room.take(1, CELL_BYTES + label.len())?;
                let number = label
                    .split_once('=')
                    .and_then(|(label, number)| {
                        Some((label.trim().to_owned(), number.trim().parse().ok()?))
                    })
                    .ok_or_else(|| format!("the type {spec:?} of `{name}` is malformed"))?;
                Ok(number)
            })
            .collect()
    };
    let kind = match spec.chars().next().map(|kind| kind.to_ascii_lowercase()) {
        Some('i' | 'f') => {
            if default.is_empty() {
                default = "0".into();
            }
            Kind::Number
        }
        Some('b') => {
            if default != "1" {
                default = "0".into();
            }
            Kind::Bool
        }
        // `h` is text that game servers hash, and `p` packed object variables.
        Some('s' | 'h' | 'p') => Kind::Text,
        Some('c') => Kind::Comment,
        Some('e') => {
            let labels = labels()?.into_iter();
            Kind::Enum(labels.map(|(label, n)| (label, n.into())).collect())
        }
        Some('v') => Kind::Flags(labels()?.into_iter().collect()),
        _ => return Err(format!("the column `{name}` has the unknown type {spec:?}")),
    };
    Ok(Column {
        name: name.to_owned(),
        kind,
        default,
    })
}

/// The value of a cell. `None` if it does not fit.
fn read(kind: &Kind, cell: &str) -> Option<Value> {
    Some(match kind {
        Kind::Comment => Value::Nil,
        Kind::Text => Value::Text(cell.to_owned()),
        Kind::Number => Value::Number(
            cell.parse()
                .ok()
                .filter(|number: &f64| number.is_finite())?,
        ),
        Kind::Bool => Value::Bool(match cell.to_ascii_lowercase().as_str() {
            "0" | "false" => false,
            "1" | "true" => true,
            _ => return None,
        }),
        Kind::Enum(labels) => Value::Number(*labels.get(cell)?),
        Kind::Flags(labels) => {
            let mut bits = 0u32;
            for label in cell.split(',').map(str::trim) {
                if !matches!(label, "" | "NONE") {
                    bits |= 1u32.checked_shl(labels.get(label)?.checked_sub(1)?)?;
                }
            }
            Value::Number(bits.into())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_type_with_defaults() {
        let source = "name\tprice\tweight\tsold\tsize\tflags\tnote\n\
                      s[nobody]\ti[5]\tf\tb\te(small=1,big=2)[small]\tv(old=1,rare=3)[NONE]\tc\n\
                      robe\t100\t1.5\t1\tbig\told,rare\tignored\n\
                      \n\
                      \t\t\t\t\t\t\n\
                      vest\t7\n";
        let row = |name: &str, price: f64, weight: f64, sold, size: f64, flags: f64| {
            Value::Map(
                [
                    ("name".into(), Value::from(name)),
                    ("price".into(), Value::Number(price)),
                    ("weight".into(), Value::Number(weight)),
                    ("sold".into(), Value::Bool(sold)),
                    ("size".into(), Value::Number(size)),
                    ("flags".into(), Value::Number(flags)),
                ]
                .into(),
            )
        };
        let expected = vec![
            row("robe", 100.0, 1.5, true, 2.0, 5.0),
            row("vest", 7.0, 0.0, false, 1.0, 0.0),
        ];
        assert_eq!(
            parse(source, &mut Room::default()),
            Ok(Value::List(expected))
        );
    }

    #[test]
    fn a_small_file_cannot_hold_a_huge_table() {
        let too_large = Err("holds more than the tables of a package can".to_owned());
        let wide = |columns: usize, spec: &str, rows: usize| {
            let line = |cell: &str| vec![cell; columns].join("\t");
            format!("{}\n{}\n{}", line("a"), line(spec), "-\n".repeat(rows))
        };

        // Every row fills in all columns.
        let sparse = wide(20_000, "s", 200_000);
        assert!(sparse.len() < 1 << 20);
        assert_eq!(parse(&sparse, &mut Room::default()), too_large);
        // Few cells with a long default take up as much.
        let long = wide(10, &format!("s[{}]", "x".repeat(10_000)), 1_000);
        assert_eq!(parse(&long, &mut Room::default()), too_large);
        // So do rows without any data.
        let comments = wide(1, "c", 1_000_000);
        assert_eq!(parse(&comments, &mut Room::default()), too_large);
        // Six billion cells, none of which is kept.
        let comments = wide(60_000, "c", 100_000);
        assert_eq!(parse(&comments, &mut Room::default()), too_large);
        // A long default is read for each row, even if it comes to a single number.
        let (flags, rows) = ("x,".repeat(20_000), "\t.\n".repeat(100_000));
        let flags = format!("a\nv(x=1)[{flags}]\n{rows}");
        let mut room = Room {
            bytes: 1 << 20,
            ..Room::default()
        };
        assert_eq!(parse(&flags, &mut room), too_large);

        // The files of a package share the room.
        let half = wide(100, "s", 2_000);
        let mut room = Room::default();
        assert!(parse(&half, &mut room).is_ok());
        assert_eq!(parse(&half, &mut room), too_large);
    }

    #[test]
    fn says_what_is_wrong_and_where() {
        for (source, message) in [
            ("a\tb", "has no row of column types"),
            ("a\tb\ns", "has 2 column names and 1 types"),
            ("a\nx", "the column `a` has the unknown type \"x\""),
            ("a\ne(x)", "the type \"e(x)\" of `a` is malformed"),
            (
                "a\ni\n1\nmany",
                "line 4: \"many\" does not fit the column `a`",
            ),
            (
                "a\ne(x=1)[x]\ny",
                "line 3: \"y\" does not fit the column `a`",
            ),
        ] {
            let result = parse(source, &mut Room::default());
            assert_eq!(result, Err(message.to_owned()), "{source:?}");
        }
    }
}
