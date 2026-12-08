//! Valve's KeyValues text format.
//!
//! `gameinfo.txt`, `.vmt` materials and the entity lump of a compiled `.bsp`
//! are all the same little language: a key, then either a quoted value or a
//! `{ ... }` block. Source calls it KeyValues; the parser lives here because
//! every loader in this engine that reads Source content needs it and none of
//! them should grow its own slightly different tokenizer.
//!
//! ```text
//! "GameInfo"
//! {
//!     game "Real Engine"
//!     FileSystem
//!     {
//!         SearchPaths
//!         {
//!             Game |gameinfo_path|.
//!         }
//!     }
//! }
//! ```
//!
//! Comments (`//` and `/* */`) are discarded, quoted strings keep their
//! spaces, and platform conditions such as `[$WIN32]` are skipped: this engine
//! only runs on Windows, so every condition that matters is already true.
//!
//! The parser is deliberately forgiving about layout and strict about
//! structure. A missing brace is an error with a line number rather than a
//! silent empty block; a duplicated key keeps the first value, which is what
//! Source does and what makes a patch material's base texture win.

use std::fmt;

/// A parsed KeyValues document: the contents of one block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Block {
    pub entries: Vec<Entry>,
}

/// One key in a block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// `key value`
    Value { key: String, value: String },
    /// `key { ... }`
    Block { key: String, block: Block },
}

impl Block {
    /// The value of `key`, matched case-insensitively.
    ///
    /// Source treats keys that way: `$BaseTexture` and `$basetexture` are the
    /// same key, and a material written by a tool that capitalises differently
    /// must still load.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find_map(|entry| match entry {
            Entry::Value { key: k, value } if k.eq_ignore_ascii_case(key) => Some(value.as_str()),
            _ => None,
        })
    }

    /// The child block named `key`, matched case-insensitively.
    pub fn block(&self, key: &str) -> Option<&Block> {
        self.entries.iter().find_map(|entry| match entry {
            Entry::Block { key: k, block } if k.eq_ignore_ascii_case(key) => Some(block),
            _ => None,
        })
    }

    /// Every value entry, in file order.
    pub fn values(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().filter_map(|entry| match entry {
            Entry::Value { key, value } => Some((key.as_str(), value.as_str())),
            Entry::Block { .. } => None,
        })
    }

    /// Every child block, in file order.
    pub fn blocks(&self) -> impl Iterator<Item = (&str, &Block)> {
        self.entries.iter().filter_map(|entry| match entry {
            Entry::Block { key, block } => Some((key.as_str(), block)),
            Entry::Value { .. } => None,
        })
    }
}

/// Why a KeyValues document could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KvError {
    /// A quote, brace or bracket was never closed.
    Unterminated { line: usize, what: &'static str },
    /// The document ended where a value or block was expected.
    UnexpectedEnd { line: usize, expected: &'static str },
    /// A block appeared without a name in front of it.
    MissingBlockName { line: usize },
}

impl fmt::Display for KvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KvError::Unterminated { line, what } => {
                write!(f, "line {line}: unterminated {what}")
            }
            KvError::UnexpectedEnd { line, expected } => {
                write!(
                    f,
                    "line {line}: expected {expected}, found the end of the file"
                )
            }
            KvError::MissingBlockName { line } => {
                write!(f, "line {line}: a block has no name")
            }
        }
    }
}

impl std::error::Error for KvError {}

/// One token and the line it started on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    text: String,
    line: usize,
}

/// Parse a document whose root block is named `name`.
///
/// A `.vmt` has a root such as `"LightmappedGeneric"`, a `gameinfo.txt` has
/// `"GameInfo"`. The root name is returned to the caller through [`Block`]'s
/// entries only if it is a value; callers that need it can use
/// [`parse_with_root`].
pub fn parse(text: &str) -> Result<Block, KvError> {
    parse_with_root(text).map(|(_, block)| block)
}

/// Parse a document and return its root block name as well.
pub fn parse_with_root(text: &str) -> Result<(String, Block), KvError> {
    let tokens = tokenize(text)?;
    let mut reader = Reader { tokens, next: 0 };
    let root = reader.next().ok_or(KvError::UnexpectedEnd {
        line: 1,
        expected: "a root block name",
    })?;
    let block = reader.block(&root)?;
    Ok((root.text, block))
}

/// Parse the entity lump of a compiled `.bsp`.
///
/// That text is a sequence of anonymous blocks:
///
/// ```text
/// {
///     "classname" "worldspawn"
/// }
/// {
///     "classname" "info_player_start"
///     "origin" "64 0 16"
/// }
/// ```
///
/// Each returned [`Block`] is one entity's key list.
pub fn parse_anonymous_blocks(text: &str) -> Result<Vec<Block>, KvError> {
    let tokens = tokenize(text)?;
    let mut reader = Reader { tokens, next: 0 };
    let mut blocks = Vec::new();
    while reader.peek().is_some() {
        if reader.next_text() != "{" {
            // A stray token between entities is not worth failing a whole map
            // over; skip it rather than refusing to show the level.
            continue;
        }
        blocks.push(reader.block_body()?);
    }
    Ok(blocks)
}

struct Reader {
    tokens: Vec<Token>,
    next: usize,
}

impl Reader {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.next)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.next).cloned();
        if token.is_some() {
            self.next += 1;
        }
        token
    }

    fn next_text(&mut self) -> String {
        self.next().map(|token| token.text).unwrap_or_default()
    }

    fn block(&mut self, name: &Token) -> Result<Block, KvError> {
        match self.next() {
            Some(token) if token.text == "{" => self.block_body(),
            Some(_) => Err(KvError::MissingBlockName { line: name.line }),
            None => Err(KvError::UnexpectedEnd {
                line: name.line,
                expected: "a block after the root name",
            }),
        }
    }

    fn block_body(&mut self) -> Result<Block, KvError> {
        let mut block = Block::default();
        loop {
            let Some(token) = self.next() else {
                return Err(KvError::UnexpectedEnd {
                    line: self.tokens.last().map(|t| t.line).unwrap_or(1),
                    expected: "a closing brace",
                });
            };
            if token.text == "}" {
                return Ok(block);
            }
            if token.text == "{" {
                return Err(KvError::MissingBlockName { line: token.line });
            }
            let key = token.text;
            let Some(next) = self.next() else {
                return Err(KvError::UnexpectedEnd {
                    line: token.line,
                    expected: "a value or block",
                });
            };
            if next.text == "{" {
                let child = self.block_body()?;
                block.entries.push(Entry::Block { key, block: child });
            } else if next.text == "}" {
                return Err(KvError::UnexpectedEnd {
                    line: next.line,
                    expected: "a value before the closing brace",
                });
            } else {
                block.entries.push(Entry::Value {
                    key,
                    value: next.text,
                });
            }
        }
    }
}

fn tokenize(text: &str) -> Result<Vec<Token>, KvError> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    let mut line = 1usize;

    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b'\n' => {
                line += 1;
                index += 1;
            }
            b' ' | b'\t' | b'\r' => index += 1,
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                let start = line;
                index += 2;
                loop {
                    if index + 1 >= bytes.len() {
                        return Err(KvError::Unterminated {
                            line: start,
                            what: "a comment",
                        });
                    }
                    if bytes[index] == b'\n' {
                        line += 1;
                    }
                    if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
            }
            b'[' => {
                let start = line;
                index += 1;
                while index < bytes.len() && bytes[index] != b']' {
                    if bytes[index] == b'\n' {
                        line += 1;
                    }
                    index += 1;
                }
                if index >= bytes.len() {
                    return Err(KvError::Unterminated {
                        line: start,
                        what: "a condition",
                    });
                }
                index += 1;
            }
            b'{' | b'}' => {
                tokens.push(Token {
                    text: (byte as char).to_string(),
                    line,
                });
                index += 1;
            }
            b'"' => {
                let start = line;
                index += 1;
                let mut value = String::new();
                loop {
                    if index >= bytes.len() {
                        return Err(KvError::Unterminated {
                            line: start,
                            what: "a quoted string",
                        });
                    }
                    match bytes[index] {
                        b'"' => {
                            index += 1;
                            break;
                        }
                        b'\\' if index + 1 < bytes.len() => {
                            let escaped = bytes[index + 1];
                            match escaped {
                                b'n' => value.push('\n'),
                                b't' => value.push('\t'),
                                b'"' => value.push('"'),
                                b'\\' => value.push('\\'),
                                other => value.push(other as char),
                            }
                            index += 2;
                        }
                        b'\n' => {
                            line += 1;
                            value.push('\n');
                            index += 1;
                        }
                        other => {
                            value.push(other as char);
                            index += 1;
                        }
                    }
                }
                tokens.push(Token {
                    text: value,
                    line: start,
                });
            }
            _ => {
                let start = line;
                let begin = index;
                while index < bytes.len() {
                    match bytes[index] {
                        b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'"' | b'[' => break,
                        _ => index += 1,
                    }
                }
                if begin != index {
                    tokens.push(Token {
                        text: String::from_utf8_lossy(&bytes[begin..index]).into_owned(),
                        line: start,
                    });
                }
            }
        }
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_and_a_block_are_both_read() {
        let block = parse(
            r#"
            "GameInfo"
            {
                game "Real Engine"
                FileSystem
                {
                    SearchPaths
                    {
                        Game |gameinfo_path|.
                    }
                }
            }
            "#,
        )
        .expect("parses");
        assert_eq!(block.get("game"), Some("Real Engine"));
        assert_eq!(
            block
                .block("FileSystem")
                .and_then(|fs| fs.block("SearchPaths"))
                .and_then(|sp| sp.get("Game")),
            Some("|gameinfo_path|.")
        );
    }

    #[test]
    fn comments_and_conditions_are_skipped() {
        let block = parse(
            r#"
            "Root"
            {
                // a line comment
                key "value" [$WIN32]
                /* a block
                   comment */
                other 12
            }
            "#,
        )
        .expect("parses");
        assert_eq!(block.get("key"), Some("value"));
        assert_eq!(block.get("other"), Some("12"));
    }

    #[test]
    fn a_missing_brace_is_an_error_with_a_line() {
        let error = parse("\"Root\"\n{\n key value\n").expect_err("must fail");
        assert!(matches!(error, KvError::UnexpectedEnd { .. }));
    }

    #[test]
    fn anonymous_entity_blocks_are_read_in_order() {
        let blocks = parse_anonymous_blocks(
            r#"
            {
                "classname" "worldspawn"
            }
            {
                "classname" "info_player_start"
                "origin" "64 0 16"
            }
            "#,
        )
        .expect("parses");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].get("classname"), Some("worldspawn"));
        assert_eq!(blocks[1].get("origin"), Some("64 0 16"));
    }

    #[test]
    fn keys_are_case_insensitive() {
        let block = parse(r#""Root" { "$BaseTexture" "brick/wall" }"#).expect("parses");
        assert_eq!(block.get("$basetexture"), Some("brick/wall"));
    }
}
