//! Checks the widths of tables with `table-layout: fixed` in parents that are as wide as their
//! content against those of Chrome. The calendar of HubSpot's booking pages was one column wide.
//! And heights in percent in cells: a page of Tampermonkey stayed empty without them.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn fixed_tables_are_as_wide_as_in_chrome() {
    check("fixed_tables.html");
}

#[test]
fn heights_in_percent_follow_the_cell() {
    check("table_heights.html");
}

#[track_caller]
fn check(page: &str) {
    let pages = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages");
    let page = pages.join(page);
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("tables ready"));
}
