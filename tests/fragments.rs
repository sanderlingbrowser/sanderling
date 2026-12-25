//! Checks that markup set by scripts gives the same nodes whichever parser reads it.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn both_parsers_agree() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/fragments.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("fragments ready"));
}
