//! Checks that elements follow the variables of the root element when these change and change back.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn elements_follow_the_variables() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/variables.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("variables ready"));
}
