//! Keys from before there were passkeys (U2F). They only do as a second step after a password.

use std::thread;
use std::time::Duration;

use sanderling_passkeys::Known;

use crate::cbor::{Value, map};
use crate::crypto::{self, Key};
use crate::ctap::{Made, Trouble, cose};

const REGISTER: u8 = 1;
const SIGN: u8 = 2;
/// Signs, or only says whether it knows the key.
const WITH_TOUCH: u8 = 3;
const ONLY_LOOK: u8 = 7;

const GOOD: u16 = 0x9000;
const NEEDS_TOUCH: u16 = 0x6985;
const BETWEEN_TRIES: Duration = Duration::from_millis(200);

/// A way to such a key.
pub trait Channel {
    fn say(&mut self, message: &[u8]) -> Result<Vec<u8>, Trouble>;
    /// Fails once nobody wants the answer any more. Called while the person has not touched it.
    fn wait_for_touch(&mut self) -> Result<(), Trouble>;
}

fn ask(
    channel: &mut dyn Channel,
    command: u8,
    how: u8,
    content: &[u8],
) -> Result<(u16, Vec<u8>), Trouble> {
    let length = (content.len() as u16).to_be_bytes();
    let head = [0, command, how, 0, 0, length[0], length[1]];
    let mut answer = channel.say(&[&head, content, &[0, 0]].concat())?;
    let status = answer.split_off(answer.len().checked_sub(2).ok_or(Trouble::Strange)?);
    Ok((u16::from_be_bytes([status[0], status[1]]), answer))
}

/// Asks again and again until the person touches the key, as it does not wait by itself.
fn ask_with_touch(
    channel: &mut dyn Channel,
    command: u8,
    content: &[u8],
) -> Result<Vec<u8>, Trouble> {
    loop {
        match ask(channel, command, WITH_TOUCH, content)? {
            (GOOD, answer) => return Ok(answer),
            (NEEDS_TOUCH, _) => channel.wait_for_touch()?,
            _ => return Err(Trouble::Strange),
        }
        thread::sleep(BETWEEN_TRIES);
    }
}

/// Waits for a touch.
pub fn select(channel: &mut dyn Channel) -> Result<(), Trouble> {
    ask_with_touch(channel, REGISTER, &[0; 64]).map(|_| ())
}

pub fn make(channel: &mut dyn Channel, site: &str, hash: &Key) -> Result<Made, Trouble> {
    let site = crypto::sha256(&[site.as_bytes()]);
    let answer = ask_with_touch(channel, REGISTER, &[&hash[..], &site].concat())?;
    read_made(&site, &answer).ok_or(Trouble::Strange)
}

fn read_made(site: &Key, answer: &[u8]) -> Option<Made> {
    let (point, rest) = answer.strip_prefix(&[5])?.split_at_checked(65)?;
    if point[0] != 4 {
        return None;
    }
    let (length, rest) = rest.split_first()?;
    let (id, rest) = rest.split_at_checked(usize::from(*length))?;
    // The certificate says itself how long it is.
    let [0x30, 0x82, high, low, ..] = rest else {
        return None;
    };
    let end = 4 + usize::from(u16::from_be_bytes([*high, *low]));
    let (certificate, signature) = rest.split_at_checked(end)?;
    let data = [
        &site[..],
        &[0x41, 0, 0, 0, 0],
        &[0; 16],
        &[0, *length],
        id,
        &cose(point, -7).write(),
    ]
    .concat();
    let statement = map([
        ("sig", Some(signature.into())),
        ("x5c", Some(Value::List(vec![certificate.into()]))),
    ]);
    Some(Made::new(data, "fido-u2f", statement))
}

/// The first of these that it has.
pub fn find<'a>(
    channel: &mut dyn Channel,
    site: &str,
    known: &'a [Known],
) -> Result<Option<&'a [u8]>, Trouble> {
    for known in known.iter().filter(|known| known.id.len() <= 255) {
        let content = question(site, &[0; 32], &known.id);
        if ask(channel, SIGN, ONLY_LOOK, &content)?.0 == NEEDS_TOUCH {
            return Ok(Some(&known.id));
        }
    }
    Ok(None)
}

fn question(site: &str, hash: &Key, id: &[u8]) -> Vec<u8> {
    let site = crypto::sha256(&[site.as_bytes()]);
    [&hash[..], &site, &[id.len() as u8], id].concat()
}

/// What the device says, and its signature.
pub fn get(
    channel: &mut dyn Channel,
    site: &str,
    hash: &Key,
    id: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), Trouble> {
    let answer = ask_with_touch(channel, SIGN, &question(site, hash, id))?;
    let (state, signature) = answer.split_at_checked(5).ok_or(Trouble::Strange)?;
    let site = crypto::sha256(&[site.as_bytes()]);
    // Only whether it was touched.
    let data = [&site[..], &[state[0] & 1], &state[1..]].concat();
    Ok((data, signature.to_vec()))
}
