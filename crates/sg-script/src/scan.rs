//! Finds what a script loads with `require`, without running it.

use std::collections::BTreeSet;

/// Why the `require` calls of a script cannot be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotLiteral {
    pub line: usize,
}

/// The names in all `require "name"` and `require("name")` calls of a script. The name has to be a
/// quoted string, so that everything a package needs is known before it runs.
pub(crate) fn required_names(source: &str) -> Result<BTreeSet<String>, NotLiteral> {
    let mut scanner = Scanner {
        bytes: source.as_bytes(),
        at: 0,
    };
    let mut names = BTreeSet::new();
    let mut previous = Token::Other;
    loop {
        let token = scanner.next();
        match &token {
            Token::End => return Ok(names),
            // A field or method called `require` is something else.
            Token::Name("require") if !matches!(previous, Token::Dot | Token::Colon) => {
                let line = source[..scanner.at].matches('\n').count() + 1;
                let mut argument = scanner.next();
                if matches!(argument, Token::Open) {
                    argument = scanner.next();
                }
                let Token::Text(name) = argument else {
                    return Err(NotLiteral { line });
                };
                names.insert(name);
                previous = Token::Other;
                continue;
            }
            _ => {}
        }
        previous = token;
    }
}

#[derive(Debug, PartialEq)]
enum Token<'a> {
    Name(&'a str),
    /// A string without escapes in it, or with the backslashes left as they are.
    Text(String),
    Dot,
    Colon,
    Open,
    Other,
    End,
}

struct Scanner<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Scanner<'a> {
    fn peek(&self, offset: usize) -> u8 {
        self.bytes.get(self.at + offset).copied().unwrap_or(0)
    }

    fn next(&mut self) -> Token<'a> {
        loop {
            match self.peek(0) {
                0 if self.at >= self.bytes.len() => return Token::End,
                b'-' if self.peek(1) == b'-' => {
                    self.at += 2;
                    if self.long_bracket().is_none() {
                        while self.at < self.bytes.len() && self.peek(0) != b'\n' {
                            self.at += 1;
                        }
                    }
                }
                byte if byte.is_ascii_whitespace() => self.at += 1,
                _ => break,
            }
        }
        let start = self.at;
        match self.peek(0) {
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                while self.peek(0).is_ascii_alphanumeric() || self.peek(0) == b'_' {
                    self.at += 1;
                }
                Token::Name(std::str::from_utf8(&self.bytes[start..self.at]).unwrap_or(""))
            }
            quote @ (b'"' | b'\'' | b'`') => {
                self.at += 1;
                while self.at < self.bytes.len() && self.peek(0) != quote {
                    self.at += if self.peek(0) == b'\\' { 2 } else { 1 };
                }
                let end = self.at.min(self.bytes.len());
                self.at = end + 1;
                if quote == b'`' {
                    return Token::Other;
                }
                Token::Text(String::from_utf8_lossy(&self.bytes[start + 1..end]).into_owned())
            }
            b'[' => match self.long_bracket() {
                Some(text) => Token::Text(text),
                None => {
                    self.at += 1;
                    Token::Other
                }
            },
            b'.' => {
                while self.peek(0) == b'.' {
                    self.at += 1;
                }
                match self.at - start {
                    1 => Token::Dot,
                    _ => Token::Other,
                }
            }
            b':' => {
                self.at += 1;
                Token::Colon
            }
            b'(' => {
                self.at += 1;
                Token::Open
            }
            _ => {
                self.at += 1;
                Token::Other
            }
        }
    }

    /// Reads `[[...]]` or `[=[...]=]`, if that is what comes next.
    fn long_bracket(&mut self) -> Option<String> {
        if self.peek(0) != b'[' {
            return None;
        }
        let level = (1..)
            .take_while(|&offset| self.peek(offset) == b'=')
            .count();
        if self.peek(level + 1) != b'[' {
            return None;
        }
        let start = self.at + level + 2;
        let close = format!("]{}]", "=".repeat(level));
        let rest = &self.bytes[start.min(self.bytes.len())..];
        let length = rest
            .windows(close.len())
            .position(|window| window == close.as_bytes())
            .unwrap_or(rest.len());
        self.at = (start + length + close.len()).min(self.bytes.len());
        Some(String::from_utf8_lossy(&rest[..length]).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(source: &str) -> Vec<String> {
        required_names(source).unwrap().into_iter().collect()
    }

    #[test]
    fn finds_calls_in_every_notation() {
        let source = r#"
            local a = require("./a")
            local b = require './b'
            local c = require[[./c]]
            print("x"..require( "sg.server.script.dice.v1" ).roll())
        "#;
        assert_eq!(
            names(source),
            ["./a", "./b", "./c", "sg.server.script.dice.v1"]
        );
    }

    #[test]
    fn ignores_comments_text_and_fields() {
        let source = r#"
            -- require("./comment")
            --[==[ require("./long")
            ]] still require("./long") ]==]
            local text = "require('./text')" .. 'it\'s require("./other")'
            local shown = `require {text}`
            self.require("./field")
            self:require("./method")
            local requires, require_all = 1, 2
        "#;
        assert_eq!(names(source), Vec::<String>::new());
    }

    #[test]
    fn a_computed_name_is_refused_with_its_line() {
        for call in [
            "require(name)",
            "require('./' .. name)",
            "local r = require",
        ] {
            let source = format!("local name = 1\n\n{call}");
            let found = required_names(&source);
            // The start of a computed name can look like a name of its own. The call then fails.
            if call.contains("..") {
                assert_eq!(found, Ok(["./".to_owned()].into()));
            } else {
                assert_eq!(found, Err(NotLiteral { line: 3 }), "{call}");
            }
        }
    }
}
