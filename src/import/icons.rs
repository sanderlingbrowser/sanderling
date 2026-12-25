//! The icons of bookmarks, from the other browser's database.

use std::path::Path;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rusqlite::{Connection, OpenFlags};
use url::Url;

/// Larger ones are not worth keeping.
const LARGEST: usize = 32 * 1024;

pub struct Icons(Connection);

impl Icons {
    pub fn open(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let mut address = Url::from_file_path(path).ok()?;
        // The other browser keeps the file locked while it runs. This reads it without waiting,
        // and without leaving anything behind. At worst an icon is missing or a read fails.
        address.set_query(Some("immutable=1"));
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        Connection::open_with_flags(address.as_str(), flags)
            .ok()
            .map(Self)
    }

    /// The icon of a page closest to 32 pixels, as a PNG in base64.
    pub fn of(&mut self, page: &str) -> Option<String> {
        let mut query = self
            .0
            .prepare_cached(
                "SELECT image_data FROM icon_mapping \
                 JOIN favicon_bitmaps ON favicon_bitmaps.icon_id = icon_mapping.icon_id \
                 WHERE page_url = ?1 AND length(image_data) BETWEEN 1 AND ?2 \
                 ORDER BY abs(width - 32) LIMIT 1",
            )
            .ok()?;
        let image: Vec<u8> = query
            .query_row((page, LARGEST as i64), |row| row.get(0))
            .ok()?;
        let is_png = image.starts_with(b"\x89PNG");
        is_png.then(|| BASE64_STANDARD.encode(image))
    }
}
