//! Checks the states of form fields (valid, required, checked and others) however they are made.

use std::path::Path;

use sanderling::bench;
use url::Url;

#[test]
fn fields_have_the_same_states_however_they_are_made() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/field_states.html");
    let url = Url::from_file_path(page).unwrap();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, url.as_str()).unwrap();
    assert_eq!(result.title.as_deref(), Some("fields ready"));
}
