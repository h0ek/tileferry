use std::io;
use std::iter::Peekable;
use std::str::Chars;

pub type Object = Vec<(String, Value)>;

pub enum Value {
    Text(String),
    Object(Object),
}

impl Value {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            Self::Object(_) => None,
        }
    }

    pub fn object(&self) -> Option<&Object> {
        match self {
            Self::Object(value) => Some(value),
            Self::Text(_) => None,
        }
    }
}

pub fn get<'a>(object: &'a Object, key: &str) -> Option<&'a Value> {
    object
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
}

pub fn parse(input: &str) -> io::Result<Object> {
    let mut chars = input.trim_start_matches('\u{feff}').chars().peekable();
    object(&mut chars, 0)
}

fn object(chars: &mut Peekable<Chars<'_>>, depth: usize) -> io::Result<Object> {
    if depth > 32 {
        return Err(invalid("Too many nested KeyValues objects"));
    }
    let mut entries = Vec::new();
    loop {
        match next(chars)? {
            Some(Token::Text(key)) => {
                let value = match next(chars)? {
                    Some(Token::Text(value)) => Value::Text(value),
                    Some(Token::Open) => Value::Object(object(chars, depth + 1)?),
                    _ => return Err(invalid("Missing KeyValues value")),
                };
                entries.push((key, value));
            }
            Some(Token::Close) if depth > 0 => return Ok(entries),
            None if depth == 0 => return Ok(entries),
            _ => return Err(invalid("Unexpected KeyValues object boundary")),
        }
    }
}

enum Token {
    Text(String),
    Open,
    Close,
}

fn next(chars: &mut Peekable<Chars<'_>>) -> io::Result<Option<Token>> {
    loop {
        let Some(ch) = chars.next() else {
            return Ok(None);
        };
        match ch {
            '{' => return Ok(Some(Token::Open)),
            '}' => return Ok(Some(Token::Close)),
            '"' => return quoted(chars).map(|value| Some(Token::Text(value))),
            '/' if chars.next_if_eq(&'/').is_some() => {
                for ch in chars.by_ref() {
                    if ch == '\n' {
                        break;
                    }
                }
            }
            ch if ch.is_whitespace() => {}
            ch => {
                let mut value = String::from(ch);
                while let Some(ch) =
                    chars.next_if(|ch| !ch.is_whitespace() && !matches!(ch, '{' | '}' | '"'))
                {
                    value.push(ch);
                }
                return Ok(Some(Token::Text(value)));
            }
        }
    }
}

fn quoted(chars: &mut Peekable<Chars<'_>>) -> io::Result<String> {
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Ok(value),
            '\\' => match chars.next() {
                Some(ch @ ('"' | '\\')) => value.push(ch),
                Some(ch) => {
                    value.push('\\');
                    value.push(ch);
                }
                None => break,
            },
            ch => value.push(ch),
        }
    }
    Err(invalid("Unterminated KeyValues string"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
