# Catalog fixtures

Everything here is invented for the tests of this repository and has its license. No row, name, text or file is from a game server. Only the shapes are those that `sg_runner::source` reads: the folders, the columns it looks for, enumerators in C++ headers and Lua tables of constants.

| Directory | Shape |
| --- | --- |
| `restoration` | `.tab` tables and string tables of an SOE-lineage engine, for `source::soe` |
| `core3` | C++ headers and command scripts of a Core3 engine, for `source::core3`. It has no skills, as that engine keeps them in a binary file |

They have what is easy to get wrong: names in mixed case, a name twice that differs only in case, a name of 64 bytes, a name with a `|`, cells and whole columns that are missing, a number that a spreadsheet turned into a date, several files in one cell, and values above 32 bits.

Set `SG_RESTORATION_DATA` and `SG_CORE3_DATA` to such directories of real trees to run the tests of `tests/catalog.rs` over them as well, and `SG_CATALOG_DUMP` to a file that an engine wrote with `--dump-catalog`. Neither belongs in this repository.
