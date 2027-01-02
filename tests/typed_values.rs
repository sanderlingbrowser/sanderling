//! Checks the objects for values of CSS (Typed OM) in the real browser: numbers with units,
//! transforms, `var()`, the maps of elements and rules, and that wrong values change nothing.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn scripts_read_and_write_values_of_css() {
    let pages = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages");
    let url = Url::from_file_path(pages.join("typed_values.html")).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("values ready"));
}
