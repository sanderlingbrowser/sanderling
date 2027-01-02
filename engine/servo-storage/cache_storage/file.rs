/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The file with the caches of one [`StorageKey`](net_traits::service_workers::StorageKey).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use log::warn;
use net_traits::http_status::HttpStatus;
use net_traits::request::{CacheMode, CredentialsMode, Destination, RedirectMode, RequestMode};
use net_traits::response::{RedirectTaint, Response, ResponseBody, ResponseType};
use net_traits::service_workers::{
    WireBody, WireBytes, WireHeaders, WireKind, WireRequest, WireResponse,
};
use net_traits::{ReferrerPolicy, ResourceFetchTiming, ResourceTimingType};
use sanderling_store::Store;
use sanderling_store::redb::{ReadableTable, Table, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSharedMemory;
use servo_url::ServoUrl;
use storage_traits::cache_storage::{CacheError, CacheId, CacheQuery};
use uuid::Uuid;

use crate::cache_storage::{EXACT, MOST_IN_ANSWER};
use crate::shared::{StoreError, open_in_memory};

/// Numbers by name: [`NEXT`], [`SIZE`] and [`PADDING`].
const NUMBERS: TableDefinition<&str, u64> = TableDefinition::new("numbers");
/// The caches by id: a number that says which one is older, the name, and whether it is deleted,
/// so that it is only there for those who have it open.
const CACHES: TableDefinition<u64, (u64, &str, bool)> = TableDefinition::new("caches");
/// The ids of the caches that are not deleted.
const NAMES: TableDefinition<&str, u64> = TableDefinition::new("names");
/// By cache and number, in the order in which they were added: the size that counts, the padding that
/// it contains, and an [`Entry`].
const ENTRIES: TableDefinition<(u64, u64), (u64, u64, &[u8])> = TableDefinition::new("entries");
/// The numbers of entries by cache, address up to the `?`, and the rest of it.
const URLS: TableDefinition<(u64, &str, &str, u64), ()> = TableDefinition::new("urls");
/// By number of the entry and of the part.
const BODIES: TableDefinition<(u64, u32), &[u8]> = TableDefinition::new("bodies");

/// The number of the next entry or cache.
const NEXT: &str = "next";
/// How much counts for the quota.
const SIZE: &str = "size";
/// How much of that is made up.
const PADDING: &str = "padding";

/// The most memory for what was read, in bytes.
const CACHE_SIZE: usize = 4 << 20;
/// The size of the parts of bodies. redb gives each a number of pages that is a power of two, and
/// needs some bytes of it for itself.
const PART: usize = (256 << 10) - 512;
/// What an entry or cache without anything in it counts for.
const LEAST_SIZE: u64 = 128;

/// An address without its fragment, in two parts. `a?` and `a` are different.
fn split(url: &ServoUrl) -> (&str, &str) {
    let url = url.as_str();
    let url = url.split_once('#').map_or(url, |(url, _)| url);
    url.split_at(url.find('?').unwrap_or(url.len()))
}

/// Up to 4 MB. Otherwise a page could find out how large an answer of another site is that it may not
/// read, and with that often whether the user is signed in there. Chromium takes up to 14 MB, but
/// also lets a site have a large part of the disk.
fn random_padding() -> u64 {
    (Uuid::new_v4().as_u128() % (4 << 20)) as u64
}

/// What is stored of a request and its answer, except for the body. These are types of our own with
/// words and numbers for each kind, because what is in the files must mean the same after an update.
#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Entry {
    request: StoredRequest,
    response: StoredResponse,
    /// `None` if there is no body, which is not the same as an empty one.
    body: Option<u64>,
}

type Headers = Vec<(String, Vec<u8>)>;

#[derive(Debug, Deserialize, Serialize)]
struct StoredRequest {
    url: String,
    headers: Headers,
    mode: u8,
    credentials: u8,
    cache: u8,
    redirect: u8,
    referrer: Option<String>,
    referrer_policy: String,
    integrity: String,
    keep_alive: bool,
    destination: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct StoredResponse {
    kind: u8,
    url_list: Vec<String>,
    status: u16,
    status_text: Vec<u8>,
    headers: Headers,
    /// What only the browser needs, for answers that the page may not read.
    hidden: Option<Hidden>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Hidden {
    location: Option<String>,
    redirect_taint: u8,
    had_credentials: bool,
    referrer_policy: String,
}

const MODES: [RequestMode; 4] = [
    RequestMode::Navigate,
    RequestMode::SameOrigin,
    RequestMode::NoCors,
    RequestMode::CorsMode,
];
const CREDENTIALS: [CredentialsMode; 3] = [
    CredentialsMode::Omit,
    CredentialsMode::CredentialsSameOrigin,
    CredentialsMode::Include,
];
const CACHE_MODES: [CacheMode; 6] = [
    CacheMode::Default,
    CacheMode::NoStore,
    CacheMode::Reload,
    CacheMode::NoCache,
    CacheMode::ForceCache,
    CacheMode::OnlyIfCached,
];
const REDIRECTS: [RedirectMode; 3] = [
    RedirectMode::Follow,
    RedirectMode::Error,
    RedirectMode::Manual,
];
const KINDS: [WireKind; 6] = [
    WireKind::Basic,
    WireKind::Cors,
    WireKind::Default,
    WireKind::Error,
    WireKind::Opaque,
    WireKind::OpaqueRedirect,
];
const TAINTS: [RedirectTaint; 3] = [
    RedirectTaint::SameOrigin,
    RedirectTaint::SameSite,
    RedirectTaint::CrossSite,
];

/// The number of a value in one of these lists, which may grow at the end only.
fn number_of<T: PartialEq>(all: &[T], value: &T) -> u8 {
    all.iter().position(|other| other == value).unwrap_or(0) as u8
}

fn parse_all(urls: &[String]) -> Vec<ServoUrl> {
    let urls = urls.iter();
    urls.filter_map(|url| ServoUrl::parse(url).ok()).collect()
}

/// Of all headers with this name, or `None` if there is none.
fn combined(headers: &Headers, name: &str) -> Option<Vec<u8>> {
    let mut values = headers
        .iter()
        .filter(|(other, _)| other.eq_ignore_ascii_case(name))
        .map(|(_, value)| &**value)
        .peekable();
    values.peek()?;
    Some(values.collect::<Vec<_>>().join(&b", "[..]))
}

impl Entry {
    fn new(request: &WireRequest, response: StoredResponse, body: &NewBody) -> Self {
        Self {
            request: StoredRequest {
                url: request.url.as_str().to_owned(),
                headers: request.headers.0.clone(),
                mode: number_of(&MODES, &request.mode),
                credentials: number_of(&CREDENTIALS, &request.credentials),
                cache: number_of(&CACHE_MODES, &request.cache),
                redirect: number_of(&REDIRECTS, &request.redirect),
                referrer: request.referrer.as_ref().map(|url| url.as_str().to_owned()),
                referrer_policy: request.referrer_policy.to_string(),
                integrity: request.integrity.clone(),
                keep_alive: request.keep_alive,
                destination: request.destination.as_str().to_owned(),
            },
            response,
            body: match body {
                NewBody::None => None,
                NewBody::Bytes(bytes) => Some(bytes.len() as u64),
                // It is not known yet.
                NewBody::Shared(_) => Some(0),
            },
        }
    }

    /// For an answer that the page has itself.
    pub(super) fn of_page(
        request: &WireRequest,
        response: WireResponse,
    ) -> Option<(Self, NewBody)> {
        let is_error = response.kind == WireKind::Error;
        if response.kind.is_opaque() || !is_error && !(200..=599).contains(&response.status) {
            return None;
        }
        let body = match response.body {
            WireBody::Bytes(bytes) if !is_error => NewBody::Bytes(bytes),
            _ => NewBody::None,
        };
        let urls = response.url_list.iter();
        let response = StoredResponse {
            kind: number_of(&KINDS, &response.kind),
            url_list: urls.map(|url| url.as_str().to_owned()).collect(),
            status: if is_error { 0 } else { response.status },
            status_text: response.status_text,
            headers: response.headers.0,
            hidden: None,
        };
        Some((Self::new(request, response, &body), body))
    }

    /// For an answer that the browser has kept, as [`net_traits::service_workers::held`] gives it.
    pub(super) fn of_opaque(request: &WireRequest, response: Response) -> Option<(Self, NewBody)> {
        let kind = match response.response_type {
            ResponseType::Opaque => WireKind::Opaque,
            ResponseType::OpaqueRedirect => WireKind::OpaqueRedirect,
            _ => return None,
        };
        let real = *response.internal_response?;
        let mut headers = WireHeaders::new(&real.headers).0;
        // These have done what they are for, and are secrets.
        headers.retain(|(name, _)| !matches!(&**name, "set-cookie" | "set-cookie2"));
        let mut urls: Vec<_> = real.url_list.iter().collect();
        if urls.is_empty() {
            urls.extend(real.url());
        }
        let stored = StoredResponse {
            kind: number_of(&KINDS, &kind),
            url_list: urls.iter().map(|url| url.as_str().to_owned()).collect(),
            status: real.status.raw_code(),
            status_text: real.status.message().to_vec(),
            headers,
            hidden: Some(Hidden {
                location: match &real.location_url {
                    Some(Ok(url)) => Some(url.as_str().to_owned()),
                    _ => None,
                },
                redirect_taint: number_of(&TAINTS, &real.redirect_taint),
                had_credentials: real.request_includes_credentials,
                referrer_policy: real.referrer_policy.to_string(),
            }),
        };
        // What comes with a redirect that leads nowhere is a page.
        let has_body = (kind == WireKind::Opaque || !real.headers.contains_key("location")) &&
            *real.body.lock() != ResponseBody::Empty;
        let body = if has_body {
            NewBody::Shared(Box::new(real))
        } else {
            NewBody::None
        };
        Some((Self::new(request, stored, &body), body))
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, StoreError> {
        postcard::from_bytes(bytes).map_err(|_| StoreError::Damaged("an entry of a cache"))
    }

    pub(super) fn kind(&self) -> WireKind {
        let kind = KINDS.get(self.response.kind as usize);
        // Never something that the page may read, if the file says it is something unknown.
        *kind.unwrap_or(&WireKind::Opaque)
    }

    pub(super) fn status(&self) -> u16 {
        self.response.status
    }

    pub(super) fn has_body(&self) -> bool {
        self.body.is_some()
    }

    pub(super) fn body_length(&self) -> u64 {
        self.body.unwrap_or(0)
    }

    /// The names of the headers that the answer depends on.
    fn varies_by(&self) -> impl Iterator<Item = String> {
        let headers = self.response.headers.iter();
        headers
            .filter(|(name, _)| name.eq_ignore_ascii_case("vary"))
            .flat_map(|(_, value)| {
                let names = String::from_utf8_lossy(value).into_owned();
                let names = names.split(',').map(|name| name.trim().to_owned());
                names.collect::<Vec<_>>()
            })
            .filter(|name| !name.is_empty())
    }

    pub(super) fn varies_by_everything(&self) -> bool {
        self.varies_by().any(|name| name == "*")
    }

    /// The rest of <https://w3c.github.io/ServiceWorker/#request-matches-cached-item-algorithm>,
    /// after the address and the method. What an answer varies by does not count if the page may not
    /// read it.
    fn matches_headers(&self, headers: &Headers) -> bool {
        self.kind().is_opaque() || self.varies_by().all(|name| {
            name != "*" &&
                combined(&self.request.headers, &name) == combined(headers, &name)
        })
    }

    /// `None` if it makes no sense.
    pub(super) fn request(self) -> Option<WireRequest> {
        let request = self.request;
        Some(WireRequest {
            method: "GET".to_owned(),
            url: ServoUrl::parse(&request.url).ok()?,
            headers: WireHeaders(request.headers),
            mode: MODES.get(request.mode as usize)?.clone(),
            credentials: *CREDENTIALS.get(request.credentials as usize)?,
            cache: *CACHE_MODES.get(request.cache as usize)?,
            redirect: *REDIRECTS.get(request.redirect as usize)?,
            referrer: match &request.referrer {
                Some(url) => Some(ServoUrl::parse(url).ok()?),
                None => None,
            },
            referrer_policy: ReferrerPolicy::from(&*request.referrer_policy),
            integrity: request.integrity,
            keep_alive: request.keep_alive,
            destination: request.destination.parse().unwrap_or(Destination::None),
            body: None,
        })
    }

    /// Only for answers that the page may read.
    pub(super) fn response(self, body: WireBody) -> WireResponse {
        WireResponse {
            kind: self.kind(),
            url_list: parse_all(&self.response.url_list),
            status: self.response.status,
            status_text: self.response.status_text,
            headers: WireHeaders(self.response.headers),
            body,
            held: None,
        }
    }

    /// The real answer and what the page gets of it, as it came from the network. `None` if what is
    /// stored makes no sense.
    pub(super) fn opaque_response(&self, body: Option<Vec<u8>>) -> Option<Response> {
        let stored = &self.response;
        let hidden = stored.hidden.as_ref()?;
        let url_list = parse_all(&stored.url_list);
        let timing = ResourceFetchTiming::new(ResourceTimingType::Resource);
        let mut real = Response::new(url_list.last()?.clone(), timing);
        real.url_list = url_list;
        if !(100..=599).contains(&stored.status) {
            return None;
        }
        real.status = HttpStatus::new_raw(stored.status, stored.status_text.clone());
        real.headers = WireHeaders(stored.headers.clone()).to_map();
        real.referrer_policy = ReferrerPolicy::from(&*hidden.referrer_policy);
        real.redirect_taint = *TAINTS.get(hidden.redirect_taint as usize)?;
        real.request_includes_credentials = hidden.had_credentials;
        real.location_url = match &hidden.location {
            Some(url) => Some(Ok(ServoUrl::parse(url).ok()?)),
            None => None,
        };
        if let Some(body) = body {
            *real.body.lock() = ResponseBody::Done(body);
        }
        Some(real.to_filtered(match self.kind() {
            WireKind::OpaqueRedirect => ResponseType::OpaqueRedirect,
            _ => ResponseType::Opaque,
        }))
    }
}

pub(super) enum NewBody {
    None,
    Bytes(WireBytes),
    /// The body of this answer. It is shared with whoever else needs it.
    Shared(Box<Response>),
}

impl NewBody {
    /// Calls `write` with each part. Returns the length, or `None` if it is not complete.
    fn write(
        &self,
        mut write: impl FnMut(&[u8]) -> Result<(), StoreError>,
    ) -> Result<Option<u64>, StoreError> {
        match self {
            Self::None => Ok(Some(0)),
            Self::Bytes(bytes) => {
                bytes.as_slice().chunks(PART).try_for_each(write)?;
                Ok(Some(bytes.len() as u64))
            },
            Self::Shared(response) => {
                // Part by part, so that a page that shows it does not have to wait.
                let mut length = 0;
                loop {
                    let part = match &*response.body.lock() {
                        ResponseBody::Done(bytes) => {
                            let rest = bytes.get(length..).unwrap_or(&[]);
                            rest[..rest.len().min(PART)].to_vec()
                        },
                        _ => return Ok(None),
                    };
                    if part.is_empty() {
                        break;
                    }
                    length += part.len();
                    write(&part)?;
                }
                let is_whole = !response.aborted.load(Ordering::Acquire);
                Ok(is_whole.then_some(length as u64))
            },
        }
    }

    fn length(&self) -> u64 {
        match self {
            Self::None => 0,
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::Shared(response) => match &*response.body.lock() {
                ResponseBody::Done(bytes) => bytes.len() as u64,
                _ => 0,
            },
        }
    }
}

pub(super) struct NewEntry {
    pub(super) url: ServoUrl,
    pub(super) entry: Entry,
    pub(super) body: NewBody,
}

pub(super) struct Found {
    /// This is the key of its body, and larger than that of all that were added before.
    pub(super) number: u64,
    pub(super) entry: Entry,
}

/// Why something was not stored.
#[derive(Debug)]
pub(super) enum PutError {
    Cache(CacheError),
    Store(StoreError),
}

impl<T: Into<StoreError>> From<T> for PutError {
    fn from(error: T) -> Self {
        Self::Store(error.into())
    }
}

impl From<PutError> for CacheError {
    fn from(error: PutError) -> Self {
        match error {
            PutError::Cache(error) => error,
            PutError::Store(error) => error.into(),
        }
    }
}

/// The tables that belong together when entries change.
struct Tables<'a> {
    numbers: Table<'a, &'static str, u64>,
    entries: Table<'a, (u64, u64), (u64, u64, &'static [u8])>,
    urls: Table<'a, (u64, &'static str, &'static str, u64), ()>,
    bodies: Table<'a, (u64, u32), &'static [u8]>,
}

fn number(
    numbers: &impl ReadableTable<&'static str, u64>,
    name: &str,
) -> Result<u64, StoreError> {
    Ok(numbers.get(name)?.map_or(0, |number| number.value()))
}

impl<'a> Tables<'a> {
    fn open(change: &'a WriteTransaction) -> Result<Self, StoreError> {
        Ok(Self {
            numbers: change.open_table(NUMBERS)?,
            entries: change.open_table(ENTRIES)?,
            urls: change.open_table(URLS)?,
            bodies: change.open_table(BODIES)?,
        })
    }

    fn next(&mut self) -> Result<u64, StoreError> {
        let next = number(&self.numbers, NEXT)?;
        self.numbers.insert(NEXT, next + 1)?;
        Ok(next)
    }

    fn add_size(&mut self, size: u64, padding: u64) -> Result<u64, StoreError> {
        let size = number(&self.numbers, SIZE)?.saturating_add(size);
        let padding = number(&self.numbers, PADDING)?.saturating_add(padding);
        self.numbers.insert(SIZE, size)?;
        self.numbers.insert(PADDING, padding)?;
        Ok(size)
    }

    fn subtract_size(&mut self, size: u64, padding: u64) -> Result<(), StoreError> {
        let size = number(&self.numbers, SIZE)?.saturating_sub(size);
        let padding = number(&self.numbers, PADDING)?.saturating_sub(padding);
        self.numbers.insert(SIZE, size)?;
        self.numbers.insert(PADDING, padding)?;
        Ok(())
    }

    fn remove_body(&mut self, entry: u64) -> Result<(), StoreError> {
        let parts = (entry, 0)..=(entry, u32::MAX);
        self.bodies.retain_in(parts, |_, _| false)?;
        Ok(())
    }

    fn remove(&mut self, cache: u64, key: &UrlKey) -> Result<(), StoreError> {
        self.urls.remove((cache, &*key.base, &*key.search, key.number))?;
        let sizes = {
            let entry = self.entries.remove((cache, key.number))?;
            entry.map(|entry| (entry.value().0, entry.value().1))
        };
        if let Some((size, padding)) = sizes {
            self.subtract_size(size, padding)?;
        }
        self.remove_body(key.number)
    }

    fn remove_all_of(&mut self, cache: u64) -> Result<(), StoreError> {
        let mut found = Vec::new();
        for entry in self.entries.range((cache, 0)..=(cache, u64::MAX))? {
            let (key, entry) = entry?;
            found.push((key.value().1, entry.value().0, entry.value().1));
        }
        let mut sizes = (0, 0);
        for (entry, size, padding) in found {
            self.remove_body(entry)?;
            sizes = (sizes.0 + size, sizes.1 + padding);
        }
        self.subtract_size(sizes.0, sizes.1)?;
        self.entries
            .retain_in((cache, 0)..=(cache, u64::MAX), |_, _| false)?;
        // The ids are smaller than the highest number, see `open_cache`.
        self.urls
            .retain_in((cache, "", "", 0)..(cache + 1, "", "", 0), |_, _| false)?;
        Ok(())
    }
}

struct UrlKey {
    base: String,
    search: String,
    number: u64,
}

/// The entries with the address of the request, the oldest first.
fn same_url(
    urls: &impl ReadableTable<(u64, &'static str, &'static str, u64), ()>,
    cache: u64,
    url: &ServoUrl,
    query: CacheQuery,
) -> Result<Vec<UrlKey>, StoreError> {
    let (base, search) = split(url);
    let first = if query.ignore_search { "" } else { search };
    let mut found = Vec::new();
    for key in urls.range((cache, base, first, 0)..)? {
        let (key, _) = key?;
        let (other_cache, other_base, other_search, number) = key.value();
        if other_cache != cache ||
            other_base != base ||
            !query.ignore_search && other_search != search
        {
            break;
        }
        found.push(UrlKey {
            base: other_base.to_owned(),
            search: other_search.to_owned(),
            number,
        });
    }
    found.sort_unstable_by_key(|key| key.number);
    Ok(found)
}

pub(super) struct CacheFile {
    store: Arc<Store>,
}

impl CacheFile {
    pub(super) fn open(folder: &Path) -> Result<Self, StoreError> {
        let store = match open_in_memory(folder) {
            Some(store) => store?,
            None => Store::open(&folder.join("caches.redb"), CACHE_SIZE)?,
        };
        let change = store.change()?;
        change.open_table(NUMBERS)?;
        change.open_table(CACHES)?;
        change.open_table(NAMES)?;
        change.open_table(ENTRIES)?;
        change.open_table(URLS)?;
        change.open_table(BODIES)?;
        store.commit(change)?;
        let file = Self { store };
        // The browser may have crashed while a page had a deleted one open.
        file.purge(|_| false)?;
        Ok(file)
    }

    pub(super) fn close(self) {
        self.store.close();
    }

    pub(super) fn padding(&self) -> Result<u64, StoreError> {
        number(&self.store.read()?.open_table(NUMBERS)?, PADDING)
    }

    #[cfg(test)]
    pub(super) fn size(&self) -> Result<u64, StoreError> {
        number(&self.store.read()?.open_table(NUMBERS)?, SIZE)
    }

    pub(super) fn find_cache(&self, name: &str) -> Result<Option<CacheId>, StoreError> {
        let names = self.store.read()?.open_table(NAMES)?;
        Ok(names.get(name)?.map(|id| CacheId(id.value())))
    }

    /// Those that are not deleted, the oldest first.
    pub(super) fn caches(&self) -> Result<Vec<(CacheId, String)>, StoreError> {
        let mut found = Vec::new();
        for cache in self.store.read()?.open_table(CACHES)?.iter()? {
            let (id, cache) = cache?;
            let (order, name, is_deleted) = cache.value();
            if !is_deleted {
                found.push((order, CacheId(id.value()), name.to_owned()));
            }
        }
        found.sort_unstable_by_key(|(order, ..)| *order);
        Ok(found.into_iter().map(|(_, id, name)| (id, name)).collect())
    }

    pub(super) fn open_cache(&self, name: &str, quota: u64) -> Result<CacheId, PutError> {
        if let Some(cache) = self.find_cache(name)? {
            return Ok(cache);
        }
        let change = self.store.change()?;
        // Not one after the other: a page can have one from before the user deleted everything.
        let id = Uuid::new_v4().as_u64_pair().0 >> 1;
        {
            let mut tables = Tables::open(&change)?;
            let order = tables.next()?;
            if tables.add_size(LEAST_SIZE + name.len() as u64, 0)? > quota {
                return Err(PutError::Cache(CacheError::QuotaExceeded));
            }
            change
                .open_table(CACHES)?
                .insert(id, (order, name, false))?;
            change.open_table(NAMES)?.insert(name, id)?;
        }
        self.store.commit(change)?;
        Ok(CacheId(id))
    }

    /// It stays until [`Self::purge`]. Returns whether there was one.
    pub(super) fn delete_cache(&self, name: &str) -> Result<bool, StoreError> {
        let Some(CacheId(id)) = self.find_cache(name)? else {
            return Ok(false);
        };
        let change = self.store.change()?;
        {
            change.open_table(NAMES)?.remove(name)?;
            let mut caches = change.open_table(CACHES)?;
            let order = caches.get(id)?.map(|cache| cache.value().0);
            if let Some(order) = order {
                caches.insert(id, (order, name, true))?;
            }
        }
        self.store.commit(change)?;
        Ok(true)
    }

    /// Removes the caches that are deleted, except for those that somebody has open.
    pub(super) fn purge(&self, is_open: impl Fn(CacheId) -> bool) -> Result<(), StoreError> {
        let mut found = Vec::new();
        for cache in self.store.read()?.open_table(CACHES)?.iter()? {
            let (id, cache) = cache?;
            let (_, name, is_deleted) = cache.value();
            if is_deleted && !is_open(CacheId(id.value())) {
                found.push((id.value(), name.len() as u64));
            }
        }
        if found.is_empty() {
            return Ok(());
        }
        let change = self.store.change()?;
        {
            let mut tables = Tables::open(&change)?;
            let mut caches = change.open_table(CACHES)?;
            for (id, name_length) in found {
                tables.remove_all_of(id)?;
                tables.subtract_size(LEAST_SIZE + name_length, 0)?;
                caches.remove(id)?;
            }
        }
        Ok(self.store.commit(change)?)
    }

    /// <https://w3c.github.io/ServiceWorker/#query-cache-algorithm>
    ///
    /// All entries, if there is no request. The oldest comes first.
    pub(super) fn find(
        &self,
        CacheId(cache): CacheId,
        request: Option<&WireRequest>,
        query: CacheQuery,
        is_one_enough: bool,
    ) -> Result<Vec<Found>, StoreError> {
        let read = self.store.read()?;
        if read.open_table(CACHES)?.get(cache)?.is_none() {
            return Err(StoreError::NotFound);
        }
        let entries = read.open_table(ENTRIES)?;
        let mut found = Vec::new();
        let mut add = |number: u64, bytes: &[u8]| match Entry::from_bytes(bytes) {
            Ok(entry) => {
                let is_match = request
                    .is_none_or(|request| query.ignore_vary || entry.matches_headers(&request.headers.0));
                if is_match {
                    found.push(Found { number, entry });
                }
                is_match && is_one_enough
            },
            // The others may be fine.
            Err(error) => {
                warn!("Left out {error}");
                false
            },
        };
        let Some(request) = request else {
            for entry in entries.range((cache, 0)..=(cache, u64::MAX))? {
                let (key, entry) = entry?;
                if add(key.value().1, entry.value().2) {
                    break;
                }
            }
            return Ok(found);
        };
        if !query.ignore_method && request.method != "GET" {
            return Ok(found);
        }
        for key in same_url(&read.open_table(URLS)?, cache, &request.url, query)? {
            if let Some(entry) = entries.get((cache, key.number))? &&
                add(key.number, entry.value().2)
            {
                break;
            }
        }
        Ok(found)
    }

    /// Returns whether there were any.
    pub(super) fn delete(
        &self,
        CacheId(cache): CacheId,
        request: &WireRequest,
        query: CacheQuery,
    ) -> Result<bool, StoreError> {
        let found = self.find(CacheId(cache), Some(request), query, false)?;
        if found.is_empty() {
            return Ok(false);
        }
        let change = self.store.change()?;
        {
            let mut tables = Tables::open(&change)?;
            for key in matching(&tables, cache, &request.url, &request.headers.0, query)? {
                tables.remove(cache, &key)?;
            }
        }
        self.store.commit(change)?;
        Ok(true)
    }

    /// <https://w3c.github.io/ServiceWorker/#batch-cache-operations-algorithm>
    ///
    /// Stores all of them or none.
    pub(super) fn put(
        &self,
        CacheId(cache): CacheId,
        new: Vec<NewEntry>,
        quota: u64,
    ) -> Result<(), PutError> {
        let change = self.store.change()?;
        if change.open_table(CACHES)?.get(cache)?.is_none() {
            return Err(PutError::Store(StoreError::NotFound));
        }
        {
            let mut tables = Tables::open(&change)?;
            let first_new = number(&tables.numbers, NEXT)?;
            for new in new {
                // What the request would find is replaced.
                let headers = &new.entry.request.headers;
                for key in matching(&tables, cache, &new.url, headers, EXACT)? {
                    if key.number >= first_new {
                        return Err(PutError::Cache(CacheError::Duplicate));
                    }
                    tables.remove(cache, &key)?;
                }
                add(&mut tables, cache, new, quota)?;
            }
        }
        Ok(self.store.commit(change)?)
    }

    /// Calls `add` with each part of the body.
    fn read_body(
        &self,
        number: u64,
        entry: &Entry,
        mut add: impl FnMut(&[u8]),
    ) -> Result<(), StoreError> {
        let bodies = self.store.read()?.open_table(BODIES)?;
        let mut length = 0;
        for part in bodies.range((number, 0)..=(number, u32::MAX))? {
            let (_, part) = part?;
            length += part.value().len() as u64;
            if length > entry.body_length() {
                break;
            }
            add(part.value());
        }
        if length != entry.body_length() {
            return Err(StoreError::Damaged("a body in a cache"));
        }
        Ok(())
    }

    pub(super) fn body(&self, number: u64, entry: &Entry) -> Result<Option<Vec<u8>>, StoreError> {
        if !entry.has_body() {
            return Ok(None);
        }
        // The length may be wrong in a file that is damaged.
        let mut body = Vec::with_capacity(entry.body_length().min(64 << 20) as usize);
        self.read_body(number, entry, |part| body.extend_from_slice(part))?;
        Ok(Some(body))
    }

    /// The same in memory that can go to another process as it is.
    pub(super) fn shared_body(
        &self,
        number: u64,
        entry: &Entry,
    ) -> Result<GenericSharedMemory, StoreError> {
        if entry.body_length() > MOST_IN_ANSWER {
            return Err(StoreError::Damaged("the length of a body in a cache"));
        }
        let mut result = Ok(());
        let memory = GenericSharedMemory::filled(entry.body_length() as usize, |memory| {
            let mut rest = memory;
            result = self.read_body(number, entry, |part| {
                // It fits, because `read_body` has added it up.
                if let Some((start, end)) = std::mem::take(&mut rest).split_at_mut_checked(part.len())
                {
                    start.copy_from_slice(part);
                    rest = end;
                }
            });
        });
        result.map(|()| memory)
    }
}

/// The entries that a request with these headers finds, and those that nobody can read any more.
fn matching(
    tables: &Tables<'_>,
    cache: u64,
    url: &ServoUrl,
    headers: &Headers,
    query: CacheQuery,
) -> Result<Vec<UrlKey>, StoreError> {
    let mut found = Vec::new();
    for key in same_url(&tables.urls, cache, url, query)? {
        let is_match = match tables.entries.get((cache, key.number))? {
            Some(entry) => Entry::from_bytes(entry.value().2)
                .map_or(true, |entry| query.ignore_vary || entry.matches_headers(headers)),
            None => true,
        };
        if is_match {
            found.push(key);
        }
    }
    Ok(found)
}

fn add(
    tables: &mut Tables<'_>,
    cache: u64,
    new: NewEntry,
    quota: u64,
) -> Result<(), PutError> {
    let NewEntry {
        url,
        mut entry,
        body,
    } = new;
    let length = body.length();
    if length > MOST_IN_ANSWER || number(&tables.numbers, SIZE)?.saturating_add(length) > quota {
        return Err(PutError::Cache(CacheError::QuotaExceeded));
    }
    let number = tables.next()?;
    let mut part = 0;
    let written = body.write(|bytes| {
        tables.bodies.insert((number, part), bytes)?;
        part += 1;
        Ok(())
    })?;
    // The answer was cancelled just now, or has changed.
    if written != Some(length) {
        return Err(PutError::Cache(CacheError::Failed));
    }
    if entry.has_body() {
        entry.body = Some(length);
    }
    let padding = if entry.kind().is_opaque() {
        random_padding()
    } else {
        0
    };
    let bytes = postcard::to_stdvec(&entry).map_err(|_| StoreError::Damaged("a new entry"))?;
    let (base, search) = split(&url);
    let size = LEAST_SIZE + (bytes.len() + base.len() + search.len()) as u64 + length + padding;
    tables
        .entries
        .insert((cache, number), (size, padding, &*bytes))?;
    tables.urls.insert((cache, base, search, number), ())?;
    if tables.add_size(size, padding)? > quota {
        return Err(PutError::Cache(CacheError::QuotaExceeded));
    }
    Ok(())
}
