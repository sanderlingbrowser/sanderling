//! Checks what `Store` adds to redb.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use sanderling_store::redb::{ReadableTable, ReadableTableMetadata, TableDefinition};
use sanderling_store::{Store, earlier};

const TABLE: TableDefinition<u64, &str> = TableDefinition::new("table");
const CACHE: usize = 1 << 20;
const FILE: &str = "SANDERLING_TEST_FILE";

/// tests/sealed.rs runs these tests too, with files that are encrypted.
fn seals() -> bool {
    module_path!().starts_with("sealed")
}

fn prepare() {
    if seals() {
        sanderling_vault::start_with([7; 32], true);
    }
}

fn folder(name: &str) -> PathBuf {
    prepare();
    let name = format!("sanderling-store-{}-{name}-{}", seals(), std::process::id());
    let folder = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn add(store: &Arc<Store>, number: u64) {
    let change = store.change().unwrap();
    change
        .open_table(TABLE)
        .unwrap()
        .insert(number, "text")
        .unwrap();
    store.commit(change).unwrap();
}

fn count(store: &Store) -> u64 {
    let read = store.read().unwrap();
    read.open_table(TABLE).unwrap().len().unwrap()
}

#[test]
fn one_file_for_all() {
    let folder = folder("one");
    let path = folder.join("a.redb");
    let one = Store::open(&path, CACHE).unwrap();
    let other = Store::open(&path, CACHE).unwrap();
    add(&one, 1);
    assert_eq!(count(&other), 1);
    // A change that nobody commits is undone.
    drop(other.change().unwrap());
    drop((one, other));
    let again = Store::open(&path, CACHE).unwrap();
    assert_eq!(count(&again), 1);
    // The file can be deleted while someone still has it, also on Windows.
    let last = again.clone();
    again.close();
    std::fs::remove_file(&path).unwrap();
    assert!(last.read().is_err());
    add(&Store::open(&path, CACHE).unwrap(), 2);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The process ends without closing anything, as after a crash.
#[test]
fn survives_a_crash() {
    prepare();
    if let Ok(path) = std::env::var(FILE) {
        let store = Store::open(path.as_ref(), CACHE).unwrap();
        for number in 0..100 {
            add(&store, number);
        }
        std::thread::sleep(Duration::from_secs(2));
        std::mem::forget(store.change().unwrap());
        std::process::abort();
    }
    let folder = folder("crash");
    let path = folder.join("a.redb");
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            if seals() {
                "store::survives_a_crash"
            } else {
                "survives_a_crash"
            },
            "--exact",
        ])
        .env(FILE, &path)
        .status()
        .unwrap();
    assert!(!status.success());
    assert_eq!(count(&Store::open(&path, CACHE).unwrap()), 100);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_damaged_file_is_put_aside() {
    let folder = folder("damaged");
    let path = folder.join("a.redb");
    std::fs::write(&path, "not a database, but long enough ".repeat(500)).unwrap();
    let store = Store::open(&path, CACHE).unwrap();
    add(&store, 1);
    assert!(folder.join("a.damaged.redb").is_file());
    store.close();
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn old_files_are_carried_over_once() {
    let folder = folder("earlier");
    let old = folder.join("old.sqlite");
    let store = Store::in_memory().unwrap();
    let is_due = || earlier::is_due(&store, "old", &old).unwrap();
    assert!(!is_due());
    std::fs::write(&old, "one").unwrap();
    assert!(is_due());
    let change = store.change().unwrap();
    earlier::note(&change, "old", &old, false).unwrap();
    store.commit(change).unwrap();
    assert!(!is_due());
    if seals() {
        // Then nothing can go back to a version that needs it.
        assert!(!old.is_file());
        return;
    }
    // The version before has run again.
    std::fs::write(&old, "one and two").unwrap();
    assert!(is_due());
    assert!(old.is_file());
    earlier::delete(&old);
    assert!(!is_due());
    std::fs::remove_dir_all(&folder).unwrap();
}

const DATA: TableDefinition<u64, &[u8]> = TableDefinition::new("data");

#[test]
fn files_do_not_stay_large() {
    let folder = folder("large");
    let path = folder.join("a.redb");
    let store = Store::open(&path, CACHE).unwrap();
    let value = [7; 30_000];
    let add = |start: u64| {
        let change = store.change().unwrap();
        for number in start..start + 1000 {
            let mut table = change.open_table(DATA).unwrap();
            table.insert(number, &value[..]).unwrap();
        }
        store.commit(change).unwrap();
    };
    let is_compact = |count: u64| {
        let size = path.metadata().unwrap().len();
        assert!(size < count * 45_000, "{size} bytes for {count} values");
    };
    (0..3).for_each(|i| add(i * 1000));
    store.compact();
    is_compact(3000);
    (3..5).for_each(|i| add(i * 1000));
    drop(store);
    is_compact(5000);
    let store = Store::open(&path, CACHE).unwrap();
    let read = store.read().unwrap();
    let table = read.open_table(DATA).unwrap();
    assert_eq!(table.len().unwrap(), 5000);
    assert!(table.get(4999).unwrap().unwrap().value() == value);
    drop((table, read));
    store.close();

    std::fs::remove_dir_all(folder).unwrap();
}

/// Whoever opens a file while it is being closed waits, and finds everything in it.
#[test]
fn files_close_and_open_at_the_same_time() {
    let folder = folder("closing");
    std::thread::scope(|scope| {
        for number in 0..4 {
            let path = folder.join(format!("{}.redb", number % 2));
            scope.spawn(move || {
                let mut done = 0;
                while done < 40 {
                    let store = Store::open(&path, CACHE).unwrap();
                    // The other thread may have closed it since.
                    if let Ok(change) = store.change() {
                        {
                            let mut table = change.open_table(DATA).unwrap();
                            table.insert(number * 1000 + done, &[7; 500][..]).unwrap();
                        }
                        store.commit(change).unwrap();
                        done += 1;
                    }
                    store.close();
                }
            });
        }
    });
    for number in 0..2 {
        let store = Store::open(&folder.join(format!("{number}.redb")), CACHE).unwrap();
        let count = store.read().unwrap().open_table(DATA).unwrap().len();
        assert_eq!(count.unwrap(), 80);
        store.close();
    }
    std::fs::remove_dir_all(folder).unwrap();
}
