//! Checks `if()`, colors that lack a part, polygons with round corners and `mask-border`.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn values_follow_their_conditions() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/conditional_values.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("values ready"));
}
