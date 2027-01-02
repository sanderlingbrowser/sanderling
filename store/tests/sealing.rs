//! What happens to files when there is a key from now on, another one, or none for a while.

use std::path::Path;
use std::sync::Arc;

use sanderling_store::Store;
use sanderling_store::redb::{ReadableTableMetadata, TableDefinition};
use sanderling_vault::{start_locked, start_with};

const TABLE: TableDefinition<u64, &str> = TableDefinition::new("table");
const CACHE: usize = 1 << 20;
const SECRET: &str = "a rather long secret";

fn add(store: &Arc<Store>, number: u64) {
    let change = store.change().unwrap();
    let mut table = change.open_table(TABLE).unwrap();
    table.insert(number, SECRET).unwrap();
    drop(table);
    store.commit(change).unwrap();
}

fn count(store: &Store) -> u64 {
    let read = store.read().unwrap();
    read.open_table(TABLE)
        .map_or(0, |table| table.len().unwrap())
}

fn shows_secret(path: &Path) -> bool {
    let bytes = std::fs::read(path).unwrap();
    bytes
        .windows(SECRET.len())
        .any(|part| part == SECRET.as_bytes())
}

/// The key is one for the whole process, so this is one test.
#[test]
fn keys_that_come_and_go() {
    let name = format!("sanderling-sealing-{}", std::process::id());
    let folder = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("a.redb");
    let open = || Store::open(&path, CACHE).unwrap();

    // As earlier versions leave it.
    let store = open();
    (0..500).for_each(|number| add(&store, number));
    store.close();
    assert!(shows_secret(&path));
    let cache = folder.join("cache.redb");
    std::fs::copy(&path, &cache).unwrap();

    // An update that must not write sealed files yet.
    start_with([7; 32], false);
    let store = open();
    assert_eq!(count(&store), 500);
    store.close();
    assert!(shows_secret(&path));

    // One that may, after one that was cut short.
    start_with([7; 32], true);
    std::fs::write(folder.join("a.sealing"), "half of it").unwrap();
    let store = open();
    assert_eq!(count(&store), 500);
    add(&store, 500);
    store.close();
    assert!(!shows_secret(&path));
    let store = Store::open_cache(&cache, CACHE).unwrap();
    assert_eq!(count(&store), 0);
    add(&store, 1);
    store.close();
    let store = Store::open_cache(&cache, CACHE).unwrap();
    assert_eq!(count(&store), 1);
    store.close();
    assert!(!shows_secret(&cache));

    // Going back to the version that only reads them.
    start_with([7; 32], false);
    let store = open();
    assert_eq!(count(&store), 501);
    add(&store, 501);
    store.close();
    assert!(!shows_secret(&path));

    // The keyring is locked for a while. Everyone sees the same instead.
    start_locked();
    let before = std::fs::read(&path).unwrap();
    let store = open();
    assert_eq!(count(&store), 0);
    add(&store, 1);
    store.close();
    assert_eq!(count(&open()), 1);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    sanderling_store::were_deleted(&folder);
    assert_eq!(count(&open()), 0);
    // A new file does not get to the disk either.
    let new = folder.join("new.redb");
    add(&Store::open(&new, CACHE).unwrap(), 1);
    assert!(!new.exists());
    start_with([7; 32], true);
    let store = open();
    assert_eq!(count(&store), 502);
    store.close();

    // Files that nobody opens.
    sanderling_vault::start_with([7; 32], false);
    let deeper = folder.join("deeper");
    std::fs::create_dir(&deeper).unwrap();
    let unused = deeper.join("unused.redb");
    let store = Store::open(&unused, CACHE).unwrap();
    add(&store, 1);
    store.close();
    std::fs::write(deeper.join("b.damaged.redb"), "nonsense").unwrap();
    assert!(shows_secret(&unused));
    start_with([7; 32], true);
    sanderling_store::seal_all(&folder);
    assert!(!shows_secret(&unused));
    assert_eq!(count(&Store::open(&unused, CACHE).unwrap()), 1);
    assert_eq!(deeper.read_dir().unwrap().count(), 2);
    std::fs::remove_dir_all(deeper).unwrap();

    // The key is gone for good.
    start_with([8; 32], true);
    let store = open();
    assert_eq!(count(&store), 0);
    add(&store, 1);
    store.close();
    assert!(folder.join("a.damaged.redb").is_file());
    let store = open();
    assert_eq!(count(&store), 1);
    store.close();
    // No rests.
    let mut names: Vec<_> = folder
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["a.damaged.redb", "a.redb", "cache.redb"]);
    std::fs::remove_dir_all(folder).unwrap();
}
