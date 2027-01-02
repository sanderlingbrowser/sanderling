//! Checks that `replace` and `replaceAll` give the same whichever way they take: one for texts that are all ASCII, one for others and one for what has to
//! be filled in.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn all_ways_agree() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/replace.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("replace ready"));
}
