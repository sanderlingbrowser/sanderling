//! Asks Windows itself, but only what shows no window.
#![cfg(windows)]

use sanderling_passkeys::{Asking, Kind, Need, Refusal, Request, has_own_device, is_available};

#[test]
fn windows_knows_passkeys() {
    if !is_available() {
        // Windows Server has no `webauthn.dll` in some versions.
        return;
    }
    has_own_device();
    let asking = Asking::new().unwrap();
    // Otherwise Windows would ask the person.
    asking.cancel();
    let request = Request {
        site: "example.com".to_owned(),
        challenge: vec![1; 32],
        timeout: 15_000,
        verification: Need::Preferred,
        kind: Kind::Use {
            allowed: Vec::new(),
            app_id: None,
        },
    };
    let answer = asking.ask(0, &request, "https://example.com", false);
    assert_eq!(answer.unwrap_err(), Refusal::NotAllowed);
}
