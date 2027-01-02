/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::iter::Filter;
use std::str::Split;

use base64::Engine;
use net_traits::response::{Response, ResponseBody, ResponseType};
use sha2::{Digest, Sha256, Sha384, Sha512};

type StaticCharVec = &'static [char];
/// A "space character" according to:
///
/// <https://html.spec.whatwg.org/multipage/#space-character>
static HTML_SPACE_CHARACTERS: StaticCharVec =
    &['\u{0020}', '\u{0009}', '\u{000a}', '\u{000c}', '\u{000d}'];

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
/// The algorithm used. The order is specified <https://w3c.github.io/webappsec-subresource-integrity>
pub enum Algorithm {
    Sha256 = 1,
    Sha384 = 2,
    Sha512 = 3,
}

impl TryFrom<&str> for Algorithm {
    /// Any error means that it is unsuported.
    type Error = ();

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "sha256" => Ok(Algorithm::Sha256),
            "sha384" => Ok(Algorithm::Sha384),
            "sha512" => Ok(Algorithm::Sha512),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SriEntry<'a> {
    pub algorithm: Algorithm,
    pub val: &'a str,
    // TODO : Current version of spec does not define any option.
    // Can be refactored into appropriate datastructure when future
    // spec has more details.
    pub opt: Option<&'a str>,
}

impl<'a> SriEntry<'a> {
    pub fn new(algorithm: Algorithm, val: &'a str, opt: Option<&'a str>) -> SriEntry<'a> {
        SriEntry {
            algorithm,
            val,
            opt,
        }
    }
}

/// Sanderling: exact ASCII byte validation matching `^[A-Za-z0-9+/_-]+={0,2}$` so SRI parsing
/// never compiles a `regex::Regex` at runtime.
fn is_valid_base64_value(value: &str) -> bool {
    let bytes = value.as_bytes();
    let pad = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return false;
    }
    let body = &bytes[..bytes.len() - pad];
    !body.is_empty() &&
        body.iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'_' | b'-'))
}

fn parse_token<'a>(token: &'a str) -> Option<SriEntry<'a>> {
    // Step 2.1. Let expression-and-options be the result of splitting item on U+003F (?).
    let mut expression_and_option = token.split('?');

    // Step 2.2. Let algorithm-expression be expression-and-options[0].
    let algorithm_expression = expression_and_option.next()?;

    // Step 2.4. Let algorithm-and-value be the result of splitting algorithm-expression on U+002D (-).
    // Sanderling: only at the first, as a value in the form for addresses can have more of them.
    let mut algorithm_and_value = algorithm_expression.splitn(2, '-');

    // Step 2.5. Let algorithm be algorithm-and-value[0].
    let algorithm = algorithm_and_value.next()?;

    // Step 2.6. If algorithm is not a valid SRI hash algorithm token, then continue.
    let algorithm = algorithm.try_into().ok()?;

    // Step 2.3. Let base64-value be the empty string.
    // Step 2.7. If algorithm-and-value[1] exists, set base64-value to algorithm-and-value[1].
    let digest = algorithm_and_value
        .next()
        // check if digest follows the base64 grammar defined by CSP spec
        .filter(|value| is_valid_base64_value(value))?;

    let opt = expression_and_option.next();
    Some(SriEntry::new(algorithm, digest, opt))
}

/// <https://w3c.github.io/webappsec-subresource-integrity/#parse-metadata>
pub fn parsed_metadata<'a>(integrity_metadata: &'a str) -> Vec<SriEntry<'a>> {
    // https://w3c.github.io/webappsec-csp/#grammardef-base64-value

    // Step 1. Let result be the empty set.
    let mut result = vec![];

    // Step 2. For each item returned by splitting metadata on spaces:
    let tokens = split_html_space_chars(integrity_metadata);
    for token in tokens {
        // Step 2.8. Let metadata be the ordered map «["alg" → algorithm, "val" → base64-value]».
        // Step 2.9. Append metadata to result.
        let Some(sri) = parse_token(token) else {
            continue;
        };
        result.push(sri);
    }

    result
}

/// <https://w3c.github.io/webappsec-subresource-integrity/#get-the-strongest-metadata>
pub fn get_strongest_metadata<'a>(integrity_metadata_list: Vec<SriEntry<'a>>) -> Vec<SriEntry<'a>> {
    let mut result: Vec<SriEntry> = vec![integrity_metadata_list[0].clone()];
    let mut current_algorithm = result[0].algorithm;

    for integrity_metadata in integrity_metadata_list.into_iter().skip(1) {
        let prioritized_hash = if integrity_metadata.algorithm < current_algorithm {
            Some(current_algorithm)
        } else if integrity_metadata.algorithm > current_algorithm {
            Some(integrity_metadata.algorithm)
        } else {
            None
        };

        if prioritized_hash.is_none() {
            result.push(integrity_metadata);
        } else if let Some(algorithm) = prioritized_hash &&
            algorithm != current_algorithm
        {
            result = vec![integrity_metadata];
            current_algorithm = algorithm;
        }
    }

    result
}

/// <https://w3c.github.io/webappsec-subresource-integrity/#apply-algorithm-to-response>
fn apply_algorithm_to_response(body: &[u8], algorithm: Algorithm) -> String {
    match algorithm {
        Algorithm::Sha256 => {
            let mut hasher = Sha256::default();
            hasher.update(body);
            base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
        },
        Algorithm::Sha384 => {
            let mut hasher = Sha384::default();
            hasher.update(body);
            base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
        },
        Algorithm::Sha512 => {
            let mut hasher = Sha512::default();
            hasher.update(body);
            base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
        },
    }
}

/// <https://w3c.github.io/webappsec-subresource-integrity/#is-response-eligible>
fn is_eligible_for_integrity_validation(response: &Response) -> bool {
    matches!(
        response.response_type,
        ResponseType::Basic | ResponseType::Default | ResponseType::Cors
    )
}

/// <https://w3c.github.io/webappsec-subresource-integrity/#does-response-match-metadatalist>
pub fn is_response_integrity_valid(integrity_metadata: &str, response: &Response) -> bool {
    let parsed_metadata_list: Vec<SriEntry> = parsed_metadata(integrity_metadata);

    // Step 2 & 4
    if parsed_metadata_list.is_empty() {
        return true;
    }

    // Step 3
    if !is_eligible_for_integrity_validation(response) {
        return false;
    }

    // Step 5
    let metadata: Vec<SriEntry> = get_strongest_metadata(parsed_metadata_list);
    for item in metadata {
        let body = response.body.lock();
        // The digest can only be computed once the whole body is in. A response whose body is
        // still arriving (e.g. a `blob:` response reached before it has finished) cannot be
        // confirmed, so it fails integrity rather than crashing the process.
        let ResponseBody::Done(ref vec) = *body else {
            return false;
        };
        let digest = item.val;

        let hashed = apply_algorithm_to_response(vec, item.algorithm);

        if is_same_digest(&hashed, digest) {
            return true;
        }
    }

    false
}

/// Sanderling: whether `digest` is `hashed`. Pages may write it in the form of base64 for addresses,
/// with `-` and `_`, and leave out the `=` at the end.
fn is_same_digest(hashed: &str, digest: &str) -> bool {
    let plain = |byte| match byte {
        b'-' => b'+',
        b'_' => b'/',
        byte => byte,
    };
    let hashed = hashed.trim_end_matches('=').bytes();
    hashed.eq(digest.trim_end_matches('=').bytes().map(plain))
}

pub fn split_html_space_chars(s: &str) -> Filter<Split<'_, StaticCharVec>, fn(&&str) -> bool> {
    fn not_empty(&split: &&str) -> bool {
        !split.is_empty()
    }
    s.split(HTML_SPACE_CHARACTERS)
        .filter(not_empty as fn(&&str) -> bool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_can_be_written_in_two_ways() {
        let hashed = "a+b/c+A=";
        for digest in ["a+b/c+A=", "a-b_c-A=", "a+b/c+A", "a-b_c-A"] {
            assert!(is_same_digest(hashed, digest), "{digest}");
            let token = format!("sha256-{digest}?option");
            assert_eq!(parse_token(&token).unwrap().val, digest);
        }
        for digest in ["a", "a+b/c", "a+b/c+B=", "A+b/c+A=", ""] {
            assert!(!is_same_digest(hashed, digest), "{digest}");
        }
    }
}
