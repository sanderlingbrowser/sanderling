//! A set of hashes that is quick to ask and small: 8 bytes for each, and hardly more.

/// Maximum number of high bits used to find a bucket.
const BITS: u32 = 15;

/// Hashes in order, and where those begin that start with the same bits. To look for one takes two
/// reads from memory, where a binary search takes 17.
#[derive(Default)]
pub struct Hashes {
    sorted: Box<[u64]>,
    starts: Box<[u32]>,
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

fn start_of(hash: u64, buckets: usize) -> usize {
    // Nonempty indices always have at least two buckets, both here and in range().
    (hash >> (64 - buckets.trailing_zeros())) as usize
}

/// For each start of a hash, how many hashes come before.
fn starts(sorted: impl ExactSizeIterator<Item = u64>) -> Box<[u32]> {
    if sorted.len() == 0 {
        return Box::default();
    }
    // Some lists have only a handful of entries. Keep the original upper bound
    // for large lists and use at most one entry per bucket on average below it.
    let buckets = sorted.len().clamp(2, 1 << BITS).next_power_of_two();
    let mut starts = vec![0; buckets + 1];
    for hash in sorted {
        starts[start_of(hash, buckets) + 1] += 1;
    }
    let mut sum = 0;
    for count in &mut starts {
        sum += *count;
        *count = sum;
    }
    starts.into()
}

fn range(starts: &[u32], hash: u64) -> std::ops::Range<usize> {
    if starts.is_empty() {
        return 0..0;
    }
    let start = start_of(hash, starts.len() - 1);
    starts[start] as usize..starts[start + 1] as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_with_the_number_of_entries() {
        for n in [0usize, 1, 2, 3, 31, 32, 33, 5000, 32767, 32768, 32769, 65536] {
            let mut hashes: Vec<_> = (0..n as u64)
                .map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15))
                .collect();
            let set = Hashes::new(hashes.clone());
            hashes.sort_unstable();
            assert!(set.starts.len() <= (1 << BITS) + 1);
            if n == 0 {
                assert!(set.starts.is_empty());
            } else if n <= 32 {
                assert!(set.starts.len() <= 33);
            }
            for hash in hashes.iter().copied().chain([0, u64::MAX, 1 << 63]) {
                for probe in [hash, hash ^ 1] {
                    assert_eq!(set.contains(probe), hashes.binary_search(&probe).is_ok());
                }
            }
        }
    }

    #[test]
    fn preserves_collisions_and_duplicates() {
        let table = Table::new(vec![(0, 1), (1, 2), (0, 3), (u64::MAX, 4)]);
        assert_eq!(table.get(0).copied().collect::<Vec<_>>(), [1, 3]);
        assert_eq!(table.get(1).copied().collect::<Vec<_>>(), [2]);
        assert_eq!(table.get(u64::MAX).copied().collect::<Vec<_>>(), [4]);
        assert_eq!(Table::<u8>::new(Vec::new()).get(0).count(), 0);
    }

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
