/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: a limit for values that hold values of their own kind.

use std::cell::Cell;

use serde::de::Error;
use serde::{Deserialize, Deserializer};

/// More than any page needs, and little enough for every thread.
pub const MOST_LEVELS: usize = 250;

thread_local!(static LEVEL: Cell<usize> = const { Cell::new(0) });

struct Level;

impl Drop for Level {
    fn drop(&mut self) {
        LEVEL.set(LEVEL.get() - 1);
    }
}

/// For `#[serde(deserialize_with = "servo_base::nesting::read")]` on the field with the inner values.
pub fn read<'de, D: Deserializer<'de>, T: Deserialize<'de>>(from: D) -> Result<T, D::Error> {
    LEVEL.set(LEVEL.get() + 1);
    let _level = Level;
    if LEVEL.get() > MOST_LEVELS {
        return Err(D::Error::custom("too many values within values"));
    }
    T::deserialize(from)
}

#[cfg(test)]
mod tests {
    use serde::de::Visitor;
    use serde::forward_to_deserialize_any;

    use super::*;

    #[derive(Deserialize)]
    struct Nested(#[serde(deserialize_with = "read")] Option<Box<Nested>>);

    /// Reads as so many values, one within the other.
    struct Levels(usize);

    impl<'de> Deserializer<'de> for Levels {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            match self.0 {
                0 => visitor.visit_none(),
                levels => visitor.visit_some(Levels(levels - 1)),
            }
        }

        fn deserialize_newtype_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            visitor: V,
        ) -> Result<V::Value, Self::Error> {
            visitor.visit_newtype_struct(self)
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option unit
            unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
        }
    }

    #[test]
    fn values_within_values_have_a_limit() {
        let is_read = |levels| Nested::deserialize(Levels(levels)).is_ok();
        assert!(Nested::deserialize(Levels(3)).unwrap().0.unwrap().0.unwrap().0.is_some());
        assert!(is_read(MOST_LEVELS - 1));
        assert!(!is_read(MOST_LEVELS));
        assert!(!is_read(1_000_000));
        // An error leaves nothing behind.
        assert!(is_read(MOST_LEVELS - 1));
    }
}
