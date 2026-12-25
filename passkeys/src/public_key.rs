//! Finds the public key in what a device says about a new passkey, for sites that do not read it
//! themselves.

/// The number of its algorithm (COSE), and the key as SubjectPublicKeyInfo, if this knows how to
/// write that.
pub fn public_key(authenticator_data: &[u8]) -> Option<(i32, Option<Vec<u8>>)> {
    /// The hash of the site, the flags and the counter.
    const START: usize = 37;
    const HAS_CREDENTIAL: u8 = 0x40;
    /// The number of the model.
    const MODEL: usize = 16;

    if authenticator_data.get(START - 5)? & HAS_CREDENTIAL == 0 {
        return None;
    }
    let rest = authenticator_data.get(START + MODEL..)?;
    let (length, rest) = rest.split_first_chunk()?;
    let mut reader = Reader(rest.get(usize::from(u16::from_be_bytes(*length))..)?);

    let (mut kind, mut algorithm, mut curve) = (None, None, None);
    // `x` and `y`, or `n` and `e` for RSA.
    let (mut first, mut second) = (None, None);
    let Value::Map(count) = reader.value()? else {
        return None;
    };
    for _ in 0..count {
        let Value::Number(name) = reader.value()? else {
            return None;
        };
        match (name, reader.value()?) {
            (1, Value::Number(value)) => kind = Some(value),
            (3, Value::Number(value)) => algorithm = Some(value),
            (-1, Value::Number(value)) => curve = Some(value),
            (-1, Value::Bytes(value)) | (-2, Value::Bytes(value)) if kind == Some(3) => {
                if name == -1 {
                    first = Some(value);
                } else {
                    second = Some(value);
                }
            }
            (-2, Value::Bytes(value)) => first = Some(value),
            (-3, Value::Bytes(value)) => second = Some(value),
            _ => {}
        }
    }
    let key = match (kind?, curve, first, second) {
        // P-256
        (2, Some(1), Some(x), Some(y)) if x.len() == 32 && y.len() == 32 => {
            const START: &[u8] = &[
                0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, 0x06,
                0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04,
            ];
            Some([START, x, y].concat())
        }
        // Ed25519
        (1, Some(6), Some(x), _) if x.len() == 32 => {
            const START: &[u8] = &[
                0x30, 0x2A, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, 0x03, 0x21, 0x00,
            ];
            Some([START, x].concat())
        }
        (3, _, Some(n), Some(e)) => {
            const RSA: &[u8] = &[
                0x30, 0x0D, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01, 0x05,
                0x00,
            ];
            let numbers = der(0x30, &[integer(n), integer(e)].concat());
            let bits = der(0x03, &[&[0], &*numbers].concat());
            Some(der(0x30, &[RSA, &*bits].concat()))
        }
        _ => None,
    };
    Some((algorithm?.try_into().ok()?, key))
}

fn der(tag: u8, contents: &[u8]) -> Vec<u8> {
    let length = contents.len().to_be_bytes();
    let length = &length[length.iter().take_while(|byte| **byte == 0).count()..];
    let mut all = vec![tag];
    if contents.len() >= 0x80 {
        all.push(0x80 | length.len() as u8);
        all.extend(length);
    } else {
        all.push(contents.len() as u8);
    }
    all.extend(contents);
    all
}

/// A positive one.
fn integer(bytes: &[u8]) -> Vec<u8> {
    let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
    let bytes = &bytes[zeros..];
    if bytes.first().is_none_or(|first| first & 0x80 != 0) {
        der(0x02, &[&[0], bytes].concat())
    } else {
        der(0x02, bytes)
    }
}

/// As much of CBOR as keys need.
struct Reader<'a>(&'a [u8]);

enum Value<'a> {
    Number(i64),
    Bytes(&'a [u8]),
    /// How many names with values follow.
    Map(u64),
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn value(&mut self) -> Option<Value<'a>> {
        let first = self.take(1)?[0];
        let number = match first & 0x1F {
            small @ 0..=23 => u64::from(small),
            size @ 24..=27 => self
                .take(1 << (size - 24))?
                .iter()
                .fold(0, |number, byte| number << 8 | u64::from(*byte)),
            _ => return None,
        };
        Some(match first >> 5 {
            0 => Value::Number(number.try_into().ok()?),
            1 => Value::Number(-1 - i64::try_from(number).ok()?),
            2 => Value::Bytes(self.take(number.try_into().ok()?)?),
            5 => Value::Map(number),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(key: &[u8]) -> Vec<u8> {
        let mut data = vec![0; 37];
        data[32] = 0x45;
        data.extend([0; 16]);
        data.extend([0, 3, 1, 2, 3]);
        data.extend(key);
        data
    }

    #[test]
    fn keys() {
        let mut p256 = vec![0xA5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 32];
        p256.extend([7; 32]);
        p256.extend([0x22, 0x58, 32]);
        p256.extend([8; 32]);
        let (algorithm, key) = public_key(&data(&p256)).unwrap();
        let key = key.unwrap();
        assert_eq!((algorithm, key.len(), key[26]), (-7, 91, 4));
        assert_eq!(key[27..59], [7; 32]);

        // A key of 1024 bits, whose first is set.
        let mut rsa = vec![0xA4, 1, 3, 3, 0x39, 1, 0, 0x20, 0x58, 128];
        rsa.extend([0xFF; 128]);
        rsa.extend([0x21, 0x43, 1, 0, 1]);
        let (algorithm, key) = public_key(&data(&rsa)).unwrap();
        let key = key.unwrap();
        // As OpenSSL writes them.
        assert_eq!((algorithm, key.len()), (-257, 162));
        assert_eq!(key[..4], [0x30, 0x81, 0x9F, 0x30]);
        assert_eq!(key[157..], [0x02, 0x03, 1, 0, 1]);

        // Nothing here may end the page.
        for end in 0..p256.len() {
            assert!(public_key(&data(&p256[..end])).is_none());
        }
        assert!(public_key(&[]).is_none());
        assert!(public_key(&data(&[0xBB, 255, 255, 255, 255, 255, 255, 255, 255])).is_none());
    }
}
