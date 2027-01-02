//! Walking in a map that a page shows: a page of the browser's own at `sanderling://walk`. It draws
//! with `walk/`, which is Rust as well, compiled for web pages. So all that is made of a stranger's
//! map stays in the locked-in process of a page.
//!
//! `walk.wasm.gz` and `walk.js` are made by `walk/page/build.sh`.

use std::borrow::Cow;
use std::io::Read;

use flate2::read::GzDecoder;
use sanderling::maps::find::Tile;
use sanderling::maps::{Kind, Maps};
use serde_json::json;
use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "walk";
pub const PAGE: &str = include_str!("page.html");

/// Nothing but its own files. The pieces of the map come through the browser.
pub const POLICY: &str = "default-src 'none'; \
    script-src sanderling://walk/page.js sanderling://walk/walk.js 'wasm-unsafe-eval'; \
    style-src sanderling://walk/page.css; connect-src sanderling://walk; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// The page for the map that is kept under this number.
pub fn address(number: u64) -> Url {
    Url::parse(&format!("{SCHEME}://{HOST}/?map={number}")).expect("is an address")
}

/// What the page asks for, and its type. Waits for the network.
pub fn file(maps: &Maps, url: &Url) -> Option<(Cow<'static, [u8]>, &'static str)> {
    const JS: &str = "text/javascript; charset=utf-8";
    const ANY: &str = "application/octet-stream";
    let own = |bytes: &'static [u8], mime| Some((Cow::Borrowed(bytes), mime));
    match url.path() {
        "/page.css" => return own(include_bytes!("page.css"), "text/css; charset=utf-8"),
        "/page.js" => return own(include_bytes!("page.js"), JS),
        "/walk.js" => return own(include_bytes!("walk.js"), JS),
        "/walk_bg.wasm" => return Some((program()?.into(), "application/wasm")),
        _ => {}
    }
    let asked = |name: &str| {
        let (_, value) = url.query_pairs().find(|(key, _)| key == name)?;
        value.parse::<u64>().ok()
    };
    let opened = maps.opened(asked("map")?)?;
    match url.path() {
        "/_map" => {
            let answer = match &opened.kind {
                Kind::Scan(_) => json!({ "site": opened.site(), "scan": true }),
                Kind::Squares { found, squares } => json!({
                    "site": opened.site(),
                    "first": [found.first.zoom, found.first.column, found.first.row],
                    "last": [found.last.zoom, found.last.column, found.last.row],
                    "squares": squares.iter().map(|(tile, _)| [tile.zoom, tile.column, tile.row])
                        .collect::<Vec<_>>(),
                }),
            };
            Some((answer.to_string().into_bytes().into(), "application/json"))
        }
        "/_piece" => Some((maps.piece(&opened, asked("n")? as usize)?.into(), ANY)),
        "/_materials" => Some((maps.materials()?.into(), ANY)),
        "/_height" => {
            let number = |name| u32::try_from(asked(name)?).ok();
            let tile = Tile { zoom: number("z")?, column: number("x")?, row: number("y")? };
            Some((maps.height(tile)?.into(), ANY))
        }
        _ => None,
    }
}

fn program() -> Option<Vec<u8>> {
    let mut program = Vec::new();
    GzDecoder::new(&include_bytes!("walk.wasm.gz")[..]).read_to_end(&mut program).ok()?;
    Some(program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_own_files_are_there() {
        let maps = Maps::default();
        let file = |path: &str| file(&maps, &Url::parse(&format!("sanderling://walk/{path}")).unwrap());
        assert!(file("walk_bg.wasm").unwrap().0.starts_with(b"\0asm"));
        assert!(file("walk.js").is_some() && file("page.js").is_some() && file("page.css").is_some());
        assert!(file("_map?map=5").is_none() && file("_height?z=3&x=1&y=1").is_none());
    }
}
