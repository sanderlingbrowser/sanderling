//! Checks registered custom properties: `@property` without a block, `CSS.registerProperty()`,
//! numbers made of lengths, and effects whose iterations build on each other.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn registered_properties_have_types_and_initial_values() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/registered_properties.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("properties ready"));
}
