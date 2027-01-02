/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: machine code of the scripts of sites, for the next process that has pages of the site.
//!
//! A process that runs pages compiles the functions that run often, and ends some time after its
//! last page. Whoever comes back to the site then would wait for the same functions again. So the
//! process gives their code to the browser, which has it for the next one while it runs itself.
//!
//! This is code that a process runs without a look at it. A page that has taken over its process
//! can put anything here. It must only ever get to processes of the same site, which such a page
//! can harm anyway: [`crate::gateway`] says which site a process is of, and the process has no say
//! in that. The browser never looks into the code either.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use net_traits::sites::{Sites, site_of};
use parking_lot::Mutex;
use servo_url::Host;

use crate::code_files::{self, Day, Owner};

/// How much there is for one site at most. Processes give no more (`machine_code.rs` in script).
pub(crate) const MOST_FOR_A_SITE: usize = 16 << 20;

/// How much there is for all sites. Those that were used last stay.
const MOST: usize = 48 << 20;

static IS_ON: AtomicBool = AtomicBool::new(true);

static GIVEN: AtomicUsize = AtomicUsize::new(0);

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(Default::default);

#[derive(Default)]
struct Store {
    sites: HashMap<Place, Stored>,
    /// Those that had a process with stored code which crashed. That can be the fault of the code.
    distrusted: HashSet<Host>,
    /// How often something was asked for or put here.
    clock: u64,
}

/// Where the code of a process is, and what it gets.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Place {
    pub(crate) site: Host,
    /// For processes that must leave nothing on the disk, such as those with a frame in a page of
    /// another site. Their code is apart, as the site's own tabs hand on what they get here.
    pub(crate) is_fleeting: bool,
}

struct Stored {
    code: Arc<Vec<u8>>,
    /// See [`Day`].
    began: Day,
    last: u64,
}

impl Store {
    fn put(&mut self, place: Place, code: &[u8], began: Day) {
        if code.is_empty() || code.len() > MOST_FOR_A_SITE || self.distrusted.contains(&place.site) || !began.is_current() {
            return;
        }
        self.clock += 1;
        let stored = Stored {
            // A copy: whoever gave the memory can still write to it.
            code: Arc::new(code.to_vec()),
            began,
            last: self.clock,
        };
        self.sites.insert(place, stored);
        while self.size() > MOST {
            let oldest = self.sites.iter().min_by_key(|(_, stored)| stored.last);
            let Some(place) = oldest.map(|(place, _)| place.clone()) else {
                return;
            };
            self.sites.remove(&place);
        }
    }

    fn size(&self) -> usize {
        self.sites.values().map(|stored| stored.code.len()).sum()
    }

    fn get(&mut self, place: &Place) -> Option<(Arc<Vec<u8>>, Day)> {
        self.clock += 1;
        self.sites.retain(|_, stored| stored.began.is_current());
        let stored = self.sites.get_mut(place)?;
        stored.last = self.clock;
        Some((stored.code.clone(), stored.began))
    }

    fn distrust(&mut self, site: Host) {
        self.sites.retain(|place, _| place.site != site);
        self.distrusted.insert(site);
    }
}

/// `epoch` is that from when the process began. What the user has deleted since then would come back
/// with its code.
pub(crate) fn put(place: Place, code: &[u8], began: Day, epoch: u64) {
    // Under the lock, see `code_files::next_epoch`.
    let mut store = STORE.lock();
    if IS_ON.load(Ordering::Relaxed) && epoch == code_files::epoch() {
        store.put(place, code, began);
    }
}

pub(crate) fn get(place: &Place) -> Option<(Arc<Vec<u8>>, Day)> {
    let code = STORE.lock().get(place)?;
    GIVEN.fetch_add(1, Ordering::Relaxed);
    Some(code)
}

/// How many processes got code. For tests.
pub fn processes_with_stored_machine_code() -> usize {
    GIVEN.load(Ordering::Relaxed)
}

/// To be called when a process of this site that got stored code has crashed.
pub(crate) fn distrust(site: Host) {
    code_files::distrust(&Owner::Site(site.to_string()));
    STORE.lock().distrust(site);
}

/// The site says that it wants nothing of it kept, with `Clear-Site-Data`. Nothing is taken from its processes until the next start, as some have
/// the code still. Other sites notice nothing, unlike with [`forget_machine_code_of`], so that none can take theirs away.
pub fn forget_machine_code_at_request_of(origin: &str) {
    if let Some(site) = site_of(origin).and_then(|site| Host::parse(&site).ok()) {
        distrust(site);
    }
}

pub(crate) fn is_distrusted(site: &Host) -> bool {
    STORE.lock().distrusted.contains(site)
}

/// Forgets the code of all sites: it says which ones were visited.
pub fn forget_machine_code() {
    code_files::next_epoch();
    STORE.lock().sites.clear();
    code_files::forget_all();
}

/// Forgets the code of these. What is only in memory goes for all sites.
pub fn forget_machine_code_of(sites: &Sites) {
    code_files::next_epoch();
    STORE.lock().sites.clear();
    match sites {
        Sites::All => code_files::forget_all(),
        Sites::Named(names) => names.iter().for_each(|name| code_files::forget(&Owner::Site(name.clone()))),
        Sites::Extension(id) => code_files::forget(&Owner::Extension(id.clone())),
        // All of a site have their code in one place.
        Sites::Origins(origins) => {
            let sites = origins.iter().filter_map(|origin| site_of(origin));
            sites.for_each(|site| code_files::forget(&Owner::Site(site)));
        },
    }
}

/// No process gets any code from another one any more.
pub fn turn_off_stored_machine_code() {
    IS_ON.store(false, Ordering::Relaxed);
    forget_machine_code();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(name: &str) -> Place {
        Place { site: Host::Domain(name.to_owned()), is_fleeting: false }
    }

    fn has(store: &mut Store, place: &Place) -> Option<Vec<u8>> {
        store.get(place).map(|(code, _)| code.to_vec())
    }

    #[test]
    fn a_site_has_what_was_put_there_last() {
        let mut store = Store::default();
        store.put(site("a.com"), &[1], Day::today());
        store.put(site("a.com"), &[2, 3], Day::today());
        store.put(site("b.com"), &[4], Day::today());
        store.put(site("b.com"), &[], Day::today());
        assert_eq!(has(&mut store, &site("a.com")).unwrap(), [2, 3]);
        assert_eq!(has(&mut store, &site("b.com")).unwrap(), [4]);
        assert!(store.get(&site("c.com")).is_none());
    }

    #[test]
    fn a_process_from_before_brings_nothing_back() {
        // Not `next_epoch`: other tests run at the same time.
        let a = site("epoch.com");
        put(a.clone(), &[1], Day::today(), code_files::epoch() + 1);
        assert!(get(&a).is_none());
    }

    #[test]
    fn there_is_room_for_the_sites_that_were_used_last() {
        let mut store = Store::default();
        let large = vec![7; MOST_FOR_A_SITE];
        let sites: Vec<_> = (0..=MOST / MOST_FOR_A_SITE)
            .map(|n| site(&format!("{n}.com")))
            .collect();
        for each in &sites {
            store.put(each.clone(), &large, Day::today());
            assert!(store.get(&sites[0]).is_some());
        }
        assert!(store.get(&sites[1]).is_none());
        assert!(sites[2..].iter().all(|each| store.get(each).is_some()));
        store.put(site("too-large.com"), &vec![7; MOST_FOR_A_SITE + 1], Day::today());
        assert!(store.get(&site("too-large.com")).is_none());
    }

    #[test]
    fn nothing_is_kept_for_a_site_whose_process_crashed() {
        let mut store = Store::default();
        store.put(site("a.com"), &[1], Day::today());
        let fleeting = Place { is_fleeting: true, ..site("a.com") };
        store.put(fleeting.clone(), &[1], Day::today());
        store.distrust(site("a.com").site);
        assert!(store.get(&fleeting).is_none());
        store.put(site("a.com"), &[1], Day::today());
        assert!(store.get(&site("a.com")).is_none());
    }

    #[test]
    fn code_of_fleeting_processes_is_apart() {
        let mut store = Store::default();
        let fleeting = Place { is_fleeting: true, ..site("a.com") };
        store.put(fleeting.clone(), &[1], Day::today());
        assert!(store.get(&site("a.com")).is_none());
        store.put(site("a.com"), &[2], Day::today());
        assert_eq!(has(&mut store, &fleeting).unwrap(), [1]);
    }

    #[test]
    fn code_ends_with_its_line() {
        let mut store = Store::default();
        store.put(site("a.com"), &[1], Day::ago(13));
        assert_eq!(store.get(&site("a.com")).unwrap().1, Day::ago(13));
        store.put(site("b.com"), &[1], Day::ago(14));
        assert!(store.get(&site("b.com")).is_none());
        store.sites.get_mut(&site("a.com")).unwrap().began = Day::ago(14);
        assert!(store.get(&site("a.com")).is_none() && store.sites.is_empty());
    }
}
