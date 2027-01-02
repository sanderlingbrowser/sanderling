//! Recognizes a web map by the addresses of what a page has loaded.
//!
//! Nearly all web maps cut the world into the same squares: at zoom `z` there are 2^z columns from
//! west to east and 2^z rows from north to south, in the Web Mercator projection. So the numbers in
//! the address of a square say which piece of the Earth it shows. Nothing is asked from any server.

use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;

/// One square of a web map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Tile {
    pub zoom: u32,
    pub column: u32,
    pub row: u32,
}

impl Tile {
    fn new(zoom: u32, column: u32, row: u32) -> Option<Self> {
        // Further out a map shows countries, and there is nothing to walk on.
        let real = (3..=22).contains(&zoom) && column < 1 << zoom && row < 1 << zoom;
        real.then_some(Self { zoom, column, row })
    }
}

/// A piece of the Earth, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Bounds {
    /// Of all squares from the column and row of `first` to those of `last`.
    pub fn of(first: Tile, last: Tile) -> Self {
        let side = (1u64 << first.zoom) as f64;
        let longitude = |column: u32| column as f64 / side * 360. - 180.;
        let latitude = |row: u32| {
            (PI * (1. - 2. * row as f64 / side))
                .sinh()
                .atan()
                .to_degrees()
        };
        Self {
            west: longitude(first.column),
            north: latitude(first.row),
            east: longitude(last.column + 1),
            south: latitude(last.row + 1),
        }
    }
}

/// A map that a page shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// The address of its squares, with `{z}` and so on for the numbers.
    pub pattern: String,
    /// North-west and south-east corner of what the page has loaded at the finest zoom.
    pub first: Tile,
    pub last: Tile,
    pub tiles: usize,
}

impl Found {
    pub fn bounds(&self) -> Bounds {
        Bounds::of(self.first, self.last)
    }
}

/// The maps among what a page has loaded, the one with the most squares first.
pub fn maps<'a>(addresses: impl IntoIterator<Item = &'a str>) -> Vec<Found> {
    let mut kinds: HashMap<String, HashSet<Tile>> = HashMap::new();
    for address in addresses {
        if let Some((pattern, tile)) = tile(address) {
            kinds.entry(pattern).or_default().insert(tile);
        }
    }
    let mut found: Vec<Found> = kinds
        .into_iter()
        .filter_map(|(pattern, tiles)| {
            // Dates in addresses can look like a square, but never like squares side by side.
            let whole = |tile: &Tile| {
                let beside = |right, down| {
                    tiles.contains(&Tile {
                        zoom: tile.zoom,
                        column: tile.column + right,
                        row: tile.row + down,
                    })
                };
                beside(1, 0) && beside(0, 1) && beside(1, 1)
            };
            let zoom = tiles
                .iter()
                .filter(|tile| whole(tile))
                .map(|tile| tile.zoom)
                .max()?;
            let level: Vec<&Tile> = tiles.iter().filter(|tile| tile.zoom == zoom).collect();
            let corner = |pick: fn(u32, u32) -> u32| {
                level
                    .iter()
                    .map(|tile| (tile.column, tile.row))
                    .reduce(|a, b| (pick(a.0, b.0), pick(a.1, b.1)))
                    .and_then(|(column, row)| Tile::new(zoom, column, row))
            };
            Some(Found {
                pattern,
                first: corner(u32::min)?,
                last: corner(u32::max)?,
                tiles: level.len(),
            })
        })
        .collect();
    found.sort_by(|a, b| {
        b.tiles
            .cmp(&a.tiles)
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    found
}

/// Which square an address is, and the address without its numbers.
pub fn tile(address: &str) -> Option<(String, Tile)> {
    if address.len() > 4096 || !address.starts_with("http") {
        return None;
    }
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    from_query(path, query)
        .or_else(|| from_path(path))
        .or_else(|| from_letters(path))
}

/// `?x=655&y=1583&z=12`, and the names that the standard WMTS has for them.
fn from_query(path: &str, query: &str) -> Option<(String, Tile)> {
    let (mut zoom, mut column, mut row) = (None, None, None);
    let mut rest = Vec::new();
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let slot = match name.to_ascii_lowercase().as_str() {
            "z" | "zoom" | "tilematrix" => &mut zoom,
            "x" | "tilecol" => &mut column,
            "y" | "tilerow" => &mut row,
            _ => {
                rest.push(pair);
                continue;
            }
        };
        // A zoom can be written as `EPSG:3857:12` there.
        *slot = value.rsplit([':', '_']).next().and_then(number);
    }
    let tile = Tile::new(zoom?, column?, row?)?;
    Some((
        format!("{path}?z={{z}}&x={{x}}&y={{y}}&{}", rest.join("&")),
        tile,
    ))
}

/// `/12/655/1583.png`, and `/tile/12/1583/655` as ArcGIS has it.
fn from_path(path: &str) -> Option<(String, Tile)> {
    let parts: Vec<&str> = path.split('/').collect();
    let at = (3..parts.len().checked_sub(2)?).rev().find(|&at| {
        number(parts[at]).is_some()
            && number(parts[at + 1]).is_some()
            && number(until_end(parts[at + 2]).0).is_some()
    })?;
    let (last, ending) = until_end(parts[at + 2]);
    let (zoom, a, b) = (number(parts[at])?, number(parts[at + 1])?, number(last)?);
    let turned = parts[at - 1] == "tile" && path.contains("/MapServer/");
    let (column, row) = if turned { (b, a) } else { (a, b) };
    let tile = Tile::new(zoom, column, row)?;
    let numbers = if turned { "{z}/{y}/{x}" } else { "{z}/{x}/{y}" };
    let mut pattern = format!(
        "{}/{numbers}{ending}",
        without_number(&parts[..at].join("/"))
    );
    for part in &parts[at + 3..] {
        pattern.push('/');
        pattern.push_str(part);
    }
    Some((pattern, tile))
}

/// `a021230.jpeg`, as Bing has it: each digit picks a quarter of the square before.
fn from_letters(path: &str) -> Option<(String, Tile)> {
    let (folder, name) = path.rsplit_once('/')?;
    let (name, ending) = name.split_once('.')?;
    let start = name.find(|c: char| c.is_ascii_digit())?;
    let digits = &name[start..];
    // Fewer digits are more likely a number.
    if start > 1 || digits.len() < 8 || !digits.bytes().all(|digit| (b'0'..=b'3').contains(&digit))
    {
        return None;
    }
    let (mut column, mut row) = (0u32, 0u32);
    for digit in digits.bytes().take(23) {
        column = column << 1 | (digit - b'0') as u32 & 1;
        row = row << 1 | (digit - b'0') as u32 >> 1;
    }
    let tile = Tile::new(digits.len() as u32, column, row)?;
    Some((
        format!(
            "{}/{}{{q}}.{ending}",
            without_number(folder),
            &name[..start]
        ),
        tile,
    ))
}

fn number(text: &str) -> Option<u32> {
    let plain = !text.is_empty() && text.len() <= 8 && text.bytes().all(|c| c.is_ascii_digit());
    plain.then(|| text.parse().ok()).flatten()
}

/// `1583@2x.png` is 1583 and `@2x.png`.
fn until_end(text: &str) -> (&str, &str) {
    text.split_at(
        text.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len()),
    )
}

/// Squares of one map often come from `a.`, `b.` and `c.`, or `t0.` to `t3.`.
fn without_number(address: &str) -> String {
    let Some((scheme, rest)) = address.split_once("://") else {
        return address.to_owned();
    };
    let Some((first, others)) = rest.split_once('.') else {
        return address.to_owned();
    };
    let name = first.trim_end_matches(|c: char| c.is_ascii_digit());
    let one_of_many = first.len() == 1 && first.as_bytes()[0].is_ascii_lowercase()
        || name.len() < first.len() && name.len() <= 4;
    if one_of_many {
        format!("{scheme}://{{s}}.{others}")
    } else {
        address.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE: [(u32, u32); 4] = [(655, 1583), (656, 1583), (655, 1584), (656, 1584)];

    fn from(make: impl Fn(u32, u32) -> String) -> Vec<Found> {
        let addresses: Vec<String> = SQUARE.iter().map(|&(x, y)| make(x, y)).collect();
        maps(addresses.iter().map(String::as_str))
    }

    fn is_san_francisco(found: &[Found]) {
        assert_eq!(found.len(), 1, "{found:?}");
        let bounds = found[0].bounds();
        assert!(bounds.west < -122.42 && bounds.east > -122.40, "{bounds:?}");
        assert!(bounds.south < 37.77 && bounds.north > 37.78, "{bounds:?}");
        assert_eq!((found[0].first.zoom, found[0].tiles), (12, 4));
    }

    #[test]
    fn the_usual_ways_to_write_a_square() {
        let hosts = ["a", "b", "c"];
        is_san_francisco(&from(|x, y| {
            format!(
                "https://{}.tile.example.org/12/{x}/{y}.png",
                hosts[(x + y) as usize % 3]
            )
        }));
        is_san_francisco(&from(|x, y| {
            format!("https://api.example.com/v4/style/12/{x}/{y}@2x.webp?key=abc")
        }));
        is_san_francisco(&from(|x, y| {
            format!("https://example.com/rest/services/Topo/MapServer/tile/12/{y}/{x}")
        }));
        is_san_francisco(&from(|x, y| {
            format!("https://mt1.example.com/vt?lyrs=m&x={x}&y={y}&z=12")
        }));
        is_san_francisco(&from(|x, y| {
            format!("https://example.com/wmts?TILEMATRIX=EPSG:3857:12&TILEROW={y}&TILECOL={x}")
        }));
        is_san_francisco(&from(|x, y| {
            let quarters: String = (0..12)
                .rev()
                .map(|bit| char::from(b'0' + ((x >> bit & 1) + (y >> bit & 1) * 2) as u8))
                .collect();
            format!("https://t{}.example.net/tiles/a{quarters}.jpeg?g=1", x % 4)
        }));
    }

    #[test]
    fn what_only_looks_like_a_map() {
        let none = |list: &[&str]| assert_eq!(maps(list.iter().copied()), []);
        // Dates, pages, and squares that are not beside each other.
        none(&[
            "https://example.com/2027/01/01.jpg",
            "https://example.com/2027/01/02.jpg",
        ]);
        none(&[
            "https://example.com/12/24/1.jpg",
            "https://example.com/12/25/2.jpg",
        ]);
        none(&[
            "https://example.com/12/655/1583.png",
            "https://example.com/12/9/1583.png",
        ]);
        // No such column at this zoom.
        none(&[
            "https://example.com/3/9/1.png",
            "https://example.com/3/10/1.png",
        ]);
        none(&[
            "",
            "data:image/png;base64,AAAA",
            "https://",
            "https://a/1/2",
            "http:/12/1/1/1",
        ]);
    }

    #[test]
    fn the_finest_zoom_counts() {
        let mut list: Vec<String> = SQUARE
            .iter()
            .map(|(x, y)| format!("https://example.com/12/{x}/{y}.png"))
            .collect();
        for (x, y) in [(20, 49), (21, 49), (20, 50), (21, 50), (22, 50)] {
            list.push(format!("https://example.com/7/{x}/{y}.png"));
        }
        let found = maps(list.iter().map(String::as_str));
        assert_eq!((found.len(), found[0].first.zoom), (1, 12));
        assert_eq!(found[0].pattern, "https://example.com/{z}/{x}/{y}.png");
    }
}
