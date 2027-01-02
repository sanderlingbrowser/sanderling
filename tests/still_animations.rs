//! Checks that animations go on, on a page where nothing else moves and where some frames look like
//! the ones before.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn animations_end_on_a_still_page() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/still_animations.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("animations ended"));
}
