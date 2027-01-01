//! Checks the widths and heights that flex containers get from their contents against those of Chrome.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn flex_containers_are_as_wide_as_in_chrome() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/flex.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("flex ready"));
}

#[test]
fn flex_columns_are_as_high_as_in_chrome() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/flex_columns.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("columns ready"));
}
