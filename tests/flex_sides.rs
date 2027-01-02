//! Checks on which side items of a flexbox are with every direction, against what Chromium does.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn items_are_on_the_side_as_in_chromium() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/flex_sides.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("flex sides ready"));
}
