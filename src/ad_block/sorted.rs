//! A set of hashes that is quick to ask and small: 8 bytes for each, and hardly more.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// How many bits of a hash lead to its place.
const BITS: u32 = 15;

/// Hashes in order, and where those begin that start with the same bits. To look for one takes two
/// reads from memory, where a binary search takes 17.
#[derive(Default)]
pub struct Hashes {
    sorted: Box<[u64]>,
    starts: Box<[u32]>,
}

// The bucket offsets are derived from the keys. Rebuild them rather than trusting file offsets.
impl Serialize for Hashes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.sorted.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Hashes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let sorted = Box::<[u64]>::deserialize(deserializer)?;
        if !sorted.windows(2).all(|pair| pair[0] < pair[1]) {
            return Err(serde::de::Error::custom("unsorted filter domains"));
        }
        Ok(Self { starts: starts(sorted.iter().copied()), sorted })
    }
}

impl Hashes {
    pub fn new(mut hashes: Vec<u64>) -> Self {
        hashes.sort_unstable();
        hashes.dedup();
        Self {
            starts: starts(hashes.iter().copied()),
            sorted: hashes.into(),
        }
    }

    pub fn contains(&self, hash: u64) -> bool {
        self.sorted[range(&self.starts, hash)].contains(&hash)
    }
}

/// The same with a value for each. A hash can be there more than once.
pub struct Table<T> {
    sorted: Box<[(u64, T)]>,
    starts: Box<[u32]>,
}

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self {
            sorted: Box::default(),
            starts: Box::default(),
        }
    }
}

impl<T> Table<T> {
    pub fn new(mut entries: Vec<(u64, T)>) -> Self {
        entries.sort_by_key(|(hash, _)| *hash);
        Self {
            starts: starts(entries.iter().map(|(hash, _)| *hash)),
            sorted: entries.into(),
        }
    }

    pub fn get(&self, hash: u64) -> impl Iterator<Item = &T> {
        self.sorted[range(&self.starts, hash)]
            .iter()
            .filter(move |(other, _)| *other == hash)
            .map(|(_, value)| value)
    }
}

fn start_of(hash: u64) -> usize {
    (hash >> (64 - BITS)) as usize
}

/// For each start of a hash, how many hashes come before.
fn starts(sorted: impl Iterator<Item = u64>) -> Box<[u32]> {
    let mut starts = vec![0; (1 << BITS) + 1];
    for hash in sorted {
        starts[start_of(hash) + 1] += 1;
    }
    let mut sum = 0;
    for count in &mut starts {
        sum += *count;
        *count = sum;
    }
    starts.into()
}

fn range(starts: &[u32], hash: u64) -> std::ops::Range<usize> {
    // Empty for a set that was never filled.
    let start = start_of(hash);
    match starts.get(start..start + 2) {
        Some(ends) => ends[0] as usize..ends[1] as usize,
        None => 0..0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_all() {
        assert!(!Hashes::default().contains(0));
        let hashes: Vec<u64> = (0..5000_u64)
            .map(|number| number.wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .chain([u64::MAX])
            .collect();
        let set = Hashes::new(hashes.clone());
        assert!(hashes.iter().all(|hash| set.contains(*hash)));
        assert!(!hashes.iter().any(|hash| set.contains(hash ^ 2)));
        let table = Table::new(vec![(7, 'a'), (u64::MAX, 'b'), (7, 'c')]);
        assert_eq!(table.get(7).collect::<String>(), "ac");
        assert_eq!(table.get(u64::MAX).collect::<String>(), "b");
        assert_eq!(table.get(8).count(), 0);
    }
}
