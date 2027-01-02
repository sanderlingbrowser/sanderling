//! Notices that a page shows a map, and keeps what is needed to walk in it: the addresses of its
//! pieces, as the page has asked for them. Nothing is asked from anyone before the user wants to
//! walk, and then only for pieces that the page has already shown.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::{fs, process};

use servo::{Downloader, WebViewId};
use sha2::{Digest, Sha256};
use url::Url;

#[path = "../walk/src/find.rs"]
pub mod find;

use find::{Found, Tile};

/// Further out, a map shows whole countries.
const WIDEST: u32 = 11;
/// Of one page, the newest.
const MOST_SQUARES: usize = 3000;
/// How many zooms are taken to fill what the finest does not show.
const ZOOMS: u32 = 4;
/// Squares on each side of the newest one.
const AROUND: u32 = 8;
/// Nobody has more of these pages open.
const MOST_OPEN: usize = 8;
const LARGEST_SQUARE: usize = 4 << 20;
const LARGEST_SCAN: usize = 96 << 20;
const LARGEST_HEIGHT: usize = 1 << 20;

/// Whether anybody gets to see this. Without it no map is noticed, no walker shows in the address bar,
/// and the page for walking does not open. Off until the release that is about 3D.
pub const IS_ON: bool = false;

/// Open elevation data, which everybody may use: the Terrain Tiles on AWS.
const ELEVATION: &str = "https://s3.amazonaws.com/elevation-tiles-prod/terrarium";

/// Pictures of old building materials, made by an image model. They are too large to come with the
/// browser, so the first walk in an old map fetches them. It is our own copy.
const MATERIALS: &str = "https://github.com/sanderlingbrowser/sanderling/releases/download/models-1/walk-materials-1.bin";
const MATERIALS_SIZE: usize = 1_392_279;
const MATERIALS_SHA256: &str =
    "9d05d065c901be88fb1d9b65fb41c6185e826fb9609c7448ef928c9d7baf6fae";

#[derive(Default)]
struct Page {
    url: Option<Url>,
    squares: Vec<(Tile, Url)>,
    scan: Option<Url>,
    is_map: bool,
}

impl Page {
    fn is_at(&self, shown: &Url) -> bool {
        self.url.as_ref().is_some_and(|url| url.origin() == shown.origin())
    }
}

/// A map that the user wants to walk in.
pub struct Opened {
    page: Url,
    pub kind: Kind,
}

pub enum Kind {
    Squares { found: Found, squares: Vec<(Tile, Url)> },
    /// One picture of a whole sheet, which says where it lies.
    Scan(Url),
}

#[derive(Default)]
pub struct Maps {
    pages: Mutex<HashMap<WebViewId, Page>>,
    opened: Mutex<Vec<(u64, Arc<Opened>)>>,
    downloader: Mutex<Option<Downloader>>,
    /// Where files of this browser are kept.
    folder: OnceLock<PathBuf>,
}

/// Whether an address can be a picture of a piece of a map.
fn is_picture(url: &Url) -> bool {
    let address = url.as_str().to_ascii_lowercase();
    // Lines and letters that the page draws by itself, and heights.
    const OTHERS: [&str; 16] = [
        ".pbf", ".mvt", ".json", ".glb", ".b3dm", ".terrain", ".js", "f=pbf", "vector",
        "terrarium", "terrain-rgb", "terrain_rgb", "elevation", "mapterhorn", "/dem", "raster-dem",
    ];
    !OTHERS.iter().any(|other| address.contains(other))
}

fn is_scan(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    path.ends_with(".tif") || path.ends_with(".tiff")
}

fn latest(squares: &[(Tile, Url)]) -> Option<(Found, Vec<(Tile, Url)>)> {
    let found = find::maps(squares.iter().map(|(_, url)| url.as_str()))
        .into_iter()
        .find(|found| found.first.zoom >= WIDEST)?;
    let zoom = found.first.zoom;
    // Who has wandered far over the map wants to walk where they are now.
    let mut found = found;
    let (_, now) = (squares.iter().rev())
        .filter_map(|(_, url)| find::tile(url.as_str()))
        .find(|(pattern, tile)| *pattern == found.pattern && tile.zoom == zoom)?;
    found.first.column = found.first.column.max(now.column.saturating_sub(AROUND));
    found.first.row = found.first.row.max(now.row.saturating_sub(AROUND));
    found.last.column = found.last.column.min(now.column + AROUND);
    found.last.row = found.last.row.min(now.row + AROUND);
    let mut of_this: Vec<_> = (squares.iter())
        .filter(|(tile, url)| {
            (zoom.saturating_sub(ZOOMS) + 1..=zoom).contains(&tile.zoom)
                && find::tile(url.as_str()).is_some_and(|(pattern, _)| pattern == found.pattern)
        })
        .cloned()
        .collect();
    of_this.sort_by_key(|(tile, _)| (tile.zoom, tile.row, tile.column));
    of_this.dedup_by_key(|(tile, _)| *tile);
    Some((found, of_this))
}

impl Maps {
    fn downloader(&self) -> Option<Downloader> {
        lock(&self.downloader).clone()
    }

    /// Without a folder nothing is kept.
    pub fn set_up(&self, downloader: Downloader, folder: Option<PathBuf>) {
        *lock(&self.downloader) = Some(downloader);
        if let Some(folder) = folder {
            let _ = self.folder.set(folder);
        }
    }

    pub fn page_opened(&self, webview: WebViewId, url: &Url) {
        let page = Page { url: Some(url.clone()), ..Page::default() };
        lock(&self.pages).insert(webview, page);
    }

    pub fn page_closed(&self, webview: WebViewId) {
        lock(&self.pages).remove(&webview);
    }

    /// Hears of each request of a page. Returns whether the page has just turned out to have a map.
    pub fn note(&self, webview: WebViewId, url: &Url) -> bool {
        let scan = is_scan(url);
        let tile = match scan {
            true => None,
            false => find::tile(url.as_str()).filter(|_| is_picture(url)),
        };
        if !scan && tile.is_none() {
            return false;
        }
        let mut pages = lock(&self.pages);
        let Some(page) = pages.get_mut(&webview) else {
            return false;
        };
        if let Some((_, tile)) = tile {
            if page.squares.len() >= MOST_SQUARES {
                page.squares.drain(..MOST_SQUARES / 3);
            }
            page.squares.push((tile, url.clone()));
        } else {
            page.scan = Some(url.clone());
        }
        if page.is_map {
            return false;
        }
        // Four squares are the fewest that say anything. Looking takes longer the more there are,
        // and this is on a thread of the network.
        let count = page.squares.len();
        page.is_map = scan
            || count >= 4 && count.is_power_of_two() && latest(&page.squares).is_some();
        page.is_map
    }

    /// `shown` is the address that the tab really shows: a page that was only asked for, and has not
    /// come, is none that showed a map.
    pub fn has_map(&self, webview: WebViewId, shown: &Url) -> bool {
        lock(&self.pages).get(&webview).is_some_and(|page| page.is_map && page.is_at(shown))
    }

    /// Keeps the map of a page for walking in it, under a number that nobody can guess.
    pub fn open(&self, webview: WebViewId, shown: &Url) -> Option<u64> {
        let pages = lock(&self.pages);
        let page = pages.get(&webview).filter(|page| page.is_at(shown))?;
        let kind = match &page.scan {
            Some(scan) => Kind::Scan(scan.clone()),
            None => {
                let (found, squares) = latest(&page.squares)?;
                Kind::Squares { found, squares }
            }
        };
        let opened = Opened { page: page.url.clone()?, kind };
        drop(pages);
        let mut number = [0; 8];
        getrandom::fill(&mut number).ok()?;
        // As JavaScript can count.
        let number = u64::from_le_bytes(number) >> 11;
        let mut all = lock(&self.opened);
        if all.len() == MOST_OPEN {
            all.remove(0);
        }
        all.push((number, Arc::new(opened)));
        Some(number)
    }

    pub fn opened(&self, number: u64) -> Option<Arc<Opened>> {
        let all = lock(&self.opened);
        all.iter().find(|(known, _)| *known == number).map(|(_, opened)| opened.clone())
    }

    /// Waits for a piece of the map: a square by its place in the list, or the whole scan.
    pub fn piece(&self, opened: &Opened, n: usize) -> Option<Vec<u8>> {
        let (url, limit) = match &opened.kind {
            Kind::Squares { squares, .. } => (&squares.get(n)?.1, LARGEST_SQUARE),
            Kind::Scan(url) => (url, LARGEST_SCAN),
        };
        self.downloader()?.get_again(url.clone(), &opened.page, limit)
    }

    /// Waits for the pictures of materials. Everything works without them too, only plainer.
    pub fn materials(&self) -> Option<Vec<u8>> {
        let is_right = |content: &[u8]| {
            let hash = Sha256::digest(content);
            content.len() == MATERIALS_SIZE
                && hash.iter().map(|byte| format!("{byte:02x}")).eq(MATERIALS_SHA256
                    .as_bytes()
                    .chunks(2)
                    .map(|pair| String::from_utf8_lossy(pair).into_owned()))
        };
        let path = self.folder.get().map(|folder| folder.join("walk-materials-1.bin"));
        if let Some(content) = path.as_ref().and_then(|path| fs::read(path).ok())
            && is_right(&content)
        {
            return Some(content);
        }
        let content = self.downloader()?.get_or_give_up(Url::parse(MATERIALS).ok()?, MATERIALS_SIZE)?;
        if !is_right(&content) {
            return None;
        }
        if let Some(path) = path {
            // Two copies of the browser can do this at the same time.
            let new = path.with_extension(format!("{}.new", process::id()));
            if fs::write(&new, &content).and_then(|()| fs::rename(&new, &path)).is_err() {
                let _ = fs::remove_file(&new);
            }
        }
        Some(content)
    }

    /// Waits for a square of elevation data. Its server learns from that which place it is.
    pub fn height(&self, tile: Tile) -> Option<Vec<u8>> {
        let Tile { zoom, column, row } = tile;
        let url = Url::parse(&format!("{ELEVATION}/{zoom}/{column}/{row}.png")).ok()?;
        self.downloader()?.get_or_give_up(url, LARGEST_HEIGHT)
    }
}

impl Opened {
    /// The site that showed it.
    pub fn site(&self) -> &str {
        self.page.host_str().unwrap_or_default()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn shown() -> Url {
        url("https://maps.example/")
    }

    fn page(addresses: &[String]) -> (Maps, WebViewId, Vec<bool>) {
        let maps = Maps::default();
        let webview = servo_base::id::TEST_WEBVIEW_ID;
        maps.page_opened(webview, &url("https://maps.example/oslo"));
        let noted = addresses.iter().map(|address| maps.note(webview, &url(address))).collect();
        (maps, webview, noted)
    }

    fn squares(server: &str, zoom: u32, end: &str) -> Vec<String> {
        (0..3)
            .flat_map(|x| (0..2).map(move |y| (x, y)))
            .map(|(x, y)| format!("https://{server}/{zoom}/{}/{}{end}", 655 + x, 1583 + y))
            .collect()
    }

    #[test]
    fn a_map_of_squares() {
        let mut addresses = vec!["https://maps.example/logo.png".to_owned()];
        addresses.extend(squares("tiles.example", 12, ".png"));
        let (maps, webview, noted) = page(&addresses);
        assert!(!noted[0]);
        assert_eq!(noted.iter().filter(|is_new| **is_new).count(), 1);
        assert!(maps.has_map(webview, &shown()));
        let number = maps.open(webview, &shown()).unwrap();
        let opened = maps.opened(number).unwrap();
        assert_eq!(opened.site(), "maps.example");
        let Kind::Squares { found, squares } = &opened.kind else { panic!() };
        assert_eq!((found.first.column, found.last.column), (655, 657));
        assert_eq!(squares.len(), 6);
        assert!(maps.opened(number + 1).is_none());
        // The next page of the tab has none.
        maps.page_opened(webview, &url("https://maps.example/about"));
        assert!(!maps.has_map(webview, &shown()) && maps.open(webview, &shown()).is_none());
        // What is open stays.
        assert!(maps.opened(number).is_some());
    }

    #[test]
    fn what_is_no_picture_of_a_map() {
        for (server, zoom, end) in [
            ("vector.example", 12, ".pbf"),
            ("s3.amazonaws.com/elevation-tiles-prod/terrarium", 12, ".png"),
            ("world.example", 4, ".png"),
        ] {
            let (maps, webview, _) = page(&squares(server, zoom, end));
            assert!(!maps.has_map(webview, &shown()), "{server}");
        }
    }

    #[test]
    fn a_scanned_sheet() {
        let (maps, webview, noted) = page(&["https://scans.example/CA_1899_geo.tif".to_owned()]);
        assert_eq!(noted, [true]);
        let opened = maps.opened(maps.open(webview, &shown()).unwrap()).unwrap();
        assert!(matches!(opened.kind, Kind::Scan(_)));
    }

    #[test]
    fn a_page_that_has_not_come() {
        let (maps, webview, _) = page(&squares("tiles.example", 12, ".png"));
        // The tab is sent elsewhere, but goes on showing the old page, which loads more.
        maps.page_opened(webview, &url("https://bank.example/"));
        for address in squares("tiles.example", 12, ".png") {
            maps.note(webview, &url(&address));
        }
        assert!(!maps.has_map(webview, &shown()) && maps.open(webview, &shown()).is_none());
    }

    #[test]
    fn many_squares_are_looked_at_seldom() {
        // None touches another, so there is never a map.
        let apart: Vec<_> = (0..20_000)
            .map(|n| format!("https://tiles.example/14/{}/{}.png", n % 140 * 3, n / 140 * 3))
            .collect();
        let start = std::time::Instant::now();
        let (maps, webview, _) = page(&apart);
        assert!(!maps.has_map(webview, &shown()));
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
