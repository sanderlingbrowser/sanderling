# Passkeys where the system has no window for them

Windows asks for passkeys itself (`passkeys/`). On Linux and on the Mac, this crate does: it makes and uses them, and says what the browser's window has to show (`src/passkey_window.rs`). All of it is Rust, and none of it is code of others.

| File | What it does |
| --- | --- |
| `flow.rs` | Which question comes when |
| `own.rs` | Passkeys on this computer |
| `ctap.rs`, `hid.rs`, `u2f.rs` | Security keys on USB: CTAP 2.0 to 2.2, with PIN or finger, and older keys as a second step |
| `phone.rs` | Phones and tablets near by, with a QR code (the "hybrid" way of CTAP 2.2) |
| `linux.rs`, `macos.rs` | The devices: hidraw and BlueZ, or IOKit, CoreBluetooth and Touch ID |
| `asking.rs`, `person.rs`, `step.rs` | Between the thread that asks and the window |

The browser checks before all of this that the page belongs to the site (`engine/servo/passkeys.rs`), and that it has asked after a click.

## On this computer

They are in `profile/passkeys.json` in Sanderling's data folder, and do not leave it: nothing copies them to other devices. The vault encrypts the file with a key from the keyring or the keychain. Without one, sites hear that this computer cannot keep passkeys, and only other devices are offered. Private windows neither see nor keep any.

Before one is used, a Mac looks at a finger or asks for the password. Linux has no such service that every desktop has, so there is a PIN for all of them. Eight wrong ones in a row, counted on disk, and they no longer work.

What that protects, and what not: pages never get at a passkey, and someone at the unlocked computer needs the PIN. A program that runs as the same user can read what the browser can, also the key in the keyring. Passkeys in a security key or a phone are safe from that too.

## Security keys

Linux lets the person at the screen use them if systemd knows them, which it does by itself since version 244. If not, the window says so. In a Flatpak, the browser needs `--device=all` for them, and `--system-talk-name=org.bluez` for phones. Without these, the window says so.

## Phones

The code on the screen has a secret in it. The phone connects to a server of Google or Apple, and says over Bluetooth, encrypted with that secret, where. So it has to be near, and a code that someone sends around is useless. Both then encrypt everything for each other. The server sees that a phone and a browser talk, but not about which site. No phone is remembered, so there is a code each time.

## Tests

`cargo test -p sanderling-authenticator` goes through whole rounds with keys and phones that are played. `tests/passkey_window.rs` tries the window in the real program. The phone side of `webauthn-authenticator-rs` has worked with `phone.rs` too (2027-01-01), and the sums for PINs are compared with those of `python-fido2`. Not tried yet: a real key, a real phone, and a real Mac.

The protocols: [CTAP](https://fidoalliance.org/specs/fido-v2.2-ps-20250714/fido-client-to-authenticator-protocol-v2.2-ps-20250714.html), [WebAuthn](https://www.w3.org/TR/webauthn-3/), [U2F](https://fidoalliance.org/specs/fido-u2f-v1.2-ps-20170411/).

## iCloud Keychain

Browsers reach it only with a permission from Apple (`com.apple.developer.web-browser.public-key-credential`), which was asked for on 2027-01-01. Without that permission in the signature, macOS would end the app at its start, so nothing here uses it yet.
