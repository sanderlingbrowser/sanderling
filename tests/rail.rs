//! Checks that a page like Google's search results leaves room for the bar at its left, which takes
//! container queries, with the settings that the browser really has.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn columns_leave_room_for_the_bar() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/rail.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("rail ready"));
}
