//! The part of CBOR that security keys and phones use. What they send is not to be trusted.

/// How deep lists and maps may be in each other. Nothing here needs more than five.
const DEEPEST: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Number(i64),
    Bytes(Vec<u8>),
    Text(String),
    List(Vec<Value>),
    /// In the order in which it is written. Keys want the shorter names first.
    Map(Vec<(Value, Value)>),
    Bool(bool),
    /// Null, fractions and tags, which nothing here looks at.
    Other,
}

use Value::*;

impl From<i64> for Value {
    fn from(number: i64) -> Self {
        Number(number)
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Text(text.to_owned())
    }
}

impl From<&[u8]> for Value {
    fn from(bytes: &[u8]) -> Self {
        Bytes(bytes.to_vec())
    }
}

impl From<bool> for Value {
    fn from(is_on: bool) -> Self {
        Bool(is_on)
    }
}

/// A map, without the entries that are none.
pub fn map<K: Into<Value>, const N: usize>(entries: [(K, Option<Value>); N]) -> Value {
    let entries = entries.into_iter();
    Map(entries
        .filter_map(|(name, value)| Some((name.into(), value?)))
        .collect())
}

impl Value {
    pub fn write(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        match self {
            Number(number) if *number >= 0 => head(out, 0, *number as u64),
            Number(number) => head(out, 1, !*number as u64),
            Bytes(bytes) => {
                head(out, 2, bytes.len() as u64);
                out.extend(bytes);
            }
            Text(text) => {
                head(out, 3, text.len() as u64);
                out.extend(text.as_bytes());
            }
            List(values) => {
                head(out, 4, values.len() as u64);
                values.iter().for_each(|value| value.write_to(out));
            }
            Map(entries) => {
                head(out, 5, entries.len() as u64);
                for (name, value) in entries {
                    name.write_to(out);
                    value.write_to(out);
                }
            }
            Bool(is_on) => out.push(0xF4 | u8::from(*is_on)),
            Other => out.push(0xF6),
        }
    }

    /// Reads one value. There may be more behind it.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        Reader(bytes).value(0)
    }

    pub fn get(&self, name: impl Into<Value>) -> Option<&Value> {
        let name = name.into();
        match self {
            Map(entries) => entries
                .iter()
                .find(|(other, _)| *other == name)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<i64> {
        match self {
            Number(number) => Some(*number),
            _ => None,
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn is_on(&self) -> Option<bool> {
        match self {
            Bool(is_on) => Some(*is_on),
            _ => None,
        }
    }

    /// Nothing if it is no list.
    pub fn list(&self) -> &[Value] {
        match self {
            List(values) => values,
            _ => &[],
        }
    }
}

fn head(out: &mut Vec<u8>, kind: u8, number: u64) {
    let kind = kind << 5;
    match number {
        0..=23 => out.push(kind | number as u8),
        24..=0xFF => out.extend([kind | 24, number as u8]),
        0x100..=0xFFFF => {
            out.push(kind | 25);
            out.extend((number as u16).to_be_bytes());
        }
        0x1_0000..=0xFFFF_FFFF => {
            out.push(kind | 26);
            out.extend((number as u32).to_be_bytes());
        }
        _ => {
            out.push(kind | 27);
            out.extend(number.to_be_bytes());
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: u64) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count.try_into().ok()?)?;
        self.0 = rest;
        Some(taken)
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > DEEPEST {
            return None;
        }
        let first = self.take(1)?[0];
        let number = match first & 0x1F {
            small @ 0..=23 => u64::from(small),
            size @ 24..=27 => self
                .take(1 << (size - 24))?
                .iter()
                .fold(0, |number, byte| number << 8 | u64::from(*byte)),
            // Those of unknown length must not be here.
            _ => return None,
        };
        Some(match first >> 5 {
            0 => Number(number.try_into().ok()?),
            1 => Number(-1 - i64::try_from(number).ok()?),
            2 => Bytes(self.take(number)?.to_vec()),
            3 => Text(String::from_utf8_lossy(self.take(number)?).into_owned()),
            // Each entry takes a byte at least, so this ends with the bytes.
            4 => List(
                (0..number)
                    .map(|_| self.value(depth + 1))
                    .collect::<Option<_>>()?,
            ),
            5 => Map((0..number)
                .map(|_| Some((self.value(depth + 1)?, self.value(depth + 1)?)))
                .collect::<Option<_>>()?),
            6 => self.value(depth + 1)?,
            _ => match first {
                0xF4 => Bool(false),
                0xF5 => Bool(true),
                _ => Other,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let value = Map(vec![
            (Number(1), Bytes(vec![7; 300])),
            (Number(-3), List(vec![Text("ä".into()), Bool(true)])),
            (Number(0x1_0000), Number(-70_000)),
            (Text("big".into()), Number(1 << 40)),
        ]);
        let bytes = value.write();
        assert_eq!(bytes[..6], [0xA4, 1, 0x59, 1, 0x2C, 7]);
        assert_eq!(Value::read(&bytes), Some(value.clone()));
        for end in 0..bytes.len() {
            assert_eq!(Value::read(&bytes[..end]), None);
        }
        assert_eq!(value.get(-3).unwrap().list()[0].text(), Some("ä"));
        assert_eq!(value.get("none"), None);
        assert_eq!(
            map([(1, Some(Bool(false))), (2, None)]).write(),
            [0xA1, 1, 0xF4]
        );
    }

    #[test]
    fn nonsense() {
        // Deep, endless and huge ones.
        assert_eq!(Value::read(&[0x81; 100_000]), None);
        assert_eq!(Value::read(&[0xC1; 100_000]), None);
        assert_eq!(Value::read(&[0x9F, 1, 0xFF]), None);
        for kind in [0x5B, 0x7B, 0x9B, 0xBB] {
            assert_eq!(Value::read(&[&[kind][..], &[0xFF; 8]].concat()), None);
        }
    }
}
