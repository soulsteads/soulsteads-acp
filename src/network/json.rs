use std::{
    collections::BTreeMap,
    fmt::{self, Display, Write},
    ops::{Index, IndexMut},
};

type Object = BTreeMap<String, Value>;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Value {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Self>),
    Object(Object),
}

impl Value {
    pub(super) fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    pub(super) fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    pub(super) fn as_object(&self) -> Option<&Object> {
        match self {
            Self::Object(object) => Some(object),
            _ => None,
        }
    }

    pub(super) fn as_object_mut(&mut self) -> Option<&mut Object> {
        match self {
            Self::Object(object) => Some(object),
            _ => None,
        }
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(string) => Some(string),
            _ => None,
        }
    }

    pub(super) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub(super) fn as_array(&self) -> Option<&Vec<Self>> {
        match self {
            Self::Array(array) => Some(array),
            _ => None,
        }
    }

    pub(super) fn as_array_mut(&mut self) -> Option<&mut Vec<Self>> {
        match self {
            Self::Array(array) => Some(array),
            _ => None,
        }
    }

    pub(super) fn get(&self, key: &str) -> Option<&Self> {
        self.as_object()?.get(key)
    }

    pub(super) fn get_mut(&mut self, key: &str) -> Option<&mut Self> {
        self.as_object_mut()?.get_mut(key)
    }

    // These are the static object paths used for protocol-owned fields.
    pub(super) fn pointer(&self, path: &str) -> Option<&Self> {
        path.strip_prefix('/')?.split('/').try_fold(self, Self::get)
    }

    pub(super) fn pointer_mut(&mut self, path: &str) -> Option<&mut Self> {
        path.strip_prefix('/')?
            .split('/')
            .try_fold(self, Self::get_mut)
    }
}

impl From<serde_json::Value> for Value {
    fn from(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(b) => Self::Bool(b),
            serde_json::Value::Number(n) => Self::Number(n.to_string()),
            serde_json::Value::String(s) => Self::String(s),
            serde_json::Value::Array(items) => {
                Self::Array(items.into_iter().map(Self::from).collect())
            }
            serde_json::Value::Object(items) => Self::Object(
                items
                    .into_iter()
                    .map(|(key, item)| (key, Self::from(item)))
                    .collect(),
            ),
        }
    }
}

impl Index<&str> for Value {
    type Output = Self;

    fn index(&self, key: &str) -> &Self {
        self.get(key).unwrap_or(&Self::Null)
    }
}

impl IndexMut<&str> for Value {
    fn index_mut(&mut self, key: &str) -> &mut Self {
        if matches!(self, Self::Null) {
            *self = Self::Object(Object::new());
        }
        self.as_object_mut()
            .expect("mutable protocol field requires an object")
            .entry(key.to_owned())
            .or_insert(Self::Null)
    }
}

impl PartialEq<&str> for Value {
    fn eq(&self, value: &&str) -> bool {
        self.as_str() == Some(*value)
    }
}

impl PartialEq<i32> for Value {
    fn eq(&self, value: &i32) -> bool {
        matches!(self, Self::Number(token) if token.parse::<i32>().ok() == Some(*value))
    }
}

impl Display for Value {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => output.write_str("null"),
            Self::Bool(value) => Display::fmt(value, output),
            Self::Number(token) => output.write_str(token),
            Self::String(value) => Display::fmt(&serde_json::Value::String(value.clone()), output),
            Self::Array(items) => {
                output.write_char('[')?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        output.write_char(',')?;
                    }
                    Display::fmt(item, output)?;
                }
                output.write_char(']')
            }
            Self::Object(items) => {
                output.write_char('{')?;
                for (index, (key, item)) in items.iter().enumerate() {
                    if index > 0 {
                        output.write_char(',')?;
                    }
                    write!(output, "{}:{item}", serde_json::Value::String(key.clone()))?;
                }
                output.write_char('}')
            }
        }
    }
}

pub(super) fn parse(line: &str) -> serde_json::Result<Value> {
    let mut parser = JsonStructure {
        input: line,
        offset: 0,
    };
    let value = parser.value(0)?;
    if parser.next().is_some() {
        return Err(json_structure_error());
    }
    Ok(value)
}

// Preserve validated numeric lexemes at the transport boundary, while using
// ordinary serde_json for scalar validation and string encoding. The ACP SDK
// keeps its normal serde_json feature set for opaque typed metadata.
struct JsonStructure<'a> {
    input: &'a str,
    offset: usize,
}

impl JsonStructure<'_> {
    fn next(&mut self) -> Option<u8> {
        let bytes = self.input.as_bytes();
        while bytes.get(self.offset).is_some_and(json_space) {
            self.offset += 1;
        }
        bytes.get(self.offset).copied()
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.next() != Some(byte) {
            return false;
        }
        self.offset += 1;
        true
    }

    fn value(&mut self, depth: usize) -> serde_json::Result<Value> {
        if depth >= 128 {
            return Err(json_structure_error());
        }
        match self.next() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => self.string().map(Value::String),
            Some(_) => self.scalar(),
            None => Err(json_structure_error()),
        }
    }

    fn object(&mut self, depth: usize) -> serde_json::Result<Value> {
        self.offset += 1;
        let mut object = Object::new();
        if !self.take(b'}') {
            loop {
                let key = self.string()?;
                if !self.take(b':') {
                    return Err(json_structure_error());
                }
                object.insert(key, self.value(depth)?);
                if !self.take(b',') {
                    if !self.take(b'}') {
                        return Err(json_structure_error());
                    }
                    break;
                }
            }
        }
        Ok(Value::Object(object))
    }

    fn array(&mut self, depth: usize) -> serde_json::Result<Value> {
        self.offset += 1;
        let mut array = Vec::new();
        if !self.take(b']') {
            loop {
                array.push(self.value(depth)?);
                if !self.take(b',') {
                    if !self.take(b']') {
                        return Err(json_structure_error());
                    }
                    break;
                }
            }
        }
        Ok(Value::Array(array))
    }

    fn string(&mut self) -> serde_json::Result<String> {
        if !self.take(b'"') {
            return Err(json_structure_error());
        }
        let start = self.offset - 1;
        let bytes = self.input.as_bytes();
        while let Some(byte) = bytes.get(self.offset) {
            self.offset += 1;
            match byte {
                b'\\' => self.offset += 1,
                b'"' => return serde_json::from_str(&self.input[start..self.offset]),
                _ => {}
            }
        }
        Err(json_structure_error())
    }

    fn scalar(&mut self) -> serde_json::Result<Value> {
        let start = self.offset;
        while self
            .input
            .as_bytes()
            .get(self.offset)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'+' | b'.'))
        {
            self.offset += 1;
        }
        let token = &self.input[start..self.offset];
        match token {
            "null" => Ok(Value::Null),
            "false" => Ok(Value::Bool(false)),
            "true" => Ok(Value::Bool(true)),
            _ if token.starts_with(|ch: char| ch == '-' || ch.is_ascii_digit()) => {
                serde_json::from_str::<serde::de::IgnoredAny>(token)?;
                Ok(Value::Number(token.to_owned()))
            }
            _ => Err(json_structure_error()),
        }
    }
}

fn json_space(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\r' | b'\t')
}

fn json_structure_error() -> serde_json::Error {
    serde::de::Error::custom("invalid ACP JSON structure")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_numbers_and_keys_keep_their_json_meaning() {
        let input = r#"{"integer":18446744073709551617,"decimal":0.12345678901234567890123456789,"nested":[{"$serde_json::private::Number":"unchanged"},{"$serde_json::private::RawValue":"opaque"}]}"#;
        let parsed = parse(input).unwrap();
        assert_eq!(parsed["integer"].to_string(), "18446744073709551617");
        assert_eq!(
            parsed["decimal"].to_string(),
            "0.12345678901234567890123456789"
        );
        assert_eq!(
            parsed["nested"].as_array().unwrap()[0]["$serde_json::private::Number"],
            "unchanged"
        );
        assert_eq!(
            parsed["nested"].as_array().unwrap()[1]["$serde_json::private::RawValue"],
            "opaque"
        );
        assert_eq!(parse(&parsed.to_string()).unwrap(), parsed);

        assert_eq!(parse("1e9999").unwrap().to_string(), "1e9999");
        for invalid in [
            "",
            "-",
            "1e",
            "1e+",
            "01",
            "1.e2",
            "[1,]",
            "{\"a\":null,}",
            "1 + 2",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        let nested = format!("{}0{}", "[".repeat(128), "]".repeat(128));
        assert!(parse(&nested).is_err());
    }
}
