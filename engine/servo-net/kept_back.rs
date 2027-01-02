/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A page can load pictures, scripts, styles and films of other sites without being able to read them. Its
//! process gets the bytes, as it decodes them. What is none of these things
//! stays in the browser: pages, JSON, XML, documents and the like. Other browsers do the same, see
//! <https://github.com/annevk/orb> and
//! <https://chromium.googlesource.com/chromium/src/+/HEAD/services/network/cross_origin_read_blocking_explainer.md>.
//!
//! Many servers say the wrong type, so the start of the body has to look like it as well.

use std::collections::VecDeque;
use servo_arc::Arc;

use http::{HeaderMap, StatusCode};
use net_traits::fetch::headers::{determine_nosniff, extract_mime_type_as_mime};
use net_traits::request::{Destination, Request};
use net_traits::response::{Response, ResponseBody, ResponseType};
use net_traits::{NetworkError, is_only_held};
use parking_lot::Mutex;
use serde::de::IgnoredAny;

use crate::fetch::methods::{Data, DoneChannel};

/// How much of a body is looked at.
const LOOK: usize = 1024;
/// The same if it starts with a comment.
const LOOK_BEHIND_COMMENT: usize = 64 * 1024;

/// What a server says that a body is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Html,
    Xml,
    Json,
    Text,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Passes,
    StaysHere,
    /// The body decides.
    Look(Kind),
}

/// Takes out of a response what the page's process must not have. `early` gets the part of the body that had to be
/// read for this.
pub(crate) async fn keep_back(
    request: &Request,
    response: &mut Response,
    done_chan: &mut DoneChannel,
    early: &mut VecDeque<Data>,
) {
    if response.response_type != ResponseType::Opaque ||
        response.is_network_error() ||
        request.is_browsers_own ||
        // These never leave the browser.
        is_only_held(request, response) ||
        !matches!(request.current_url().scheme(), "http" | "https") ||
        !stays_here(response.actual_response(), done_chan, early).await
    {
        return;
    }
    early.clear();
    *done_chan = None;
    if request.destination == Destination::Object {
        // `<object>` only asks for the type. A frame then loads the page.
        response.actual_response_mut().body = Arc::new(Mutex::new(ResponseBody::Empty));
    } else {
        *response = Response::network_error(NetworkError::CrossOriginResponse);
    }
}

async fn stays_here(
    response: &Response,
    done_chan: &mut DoneChannel,
    early: &mut VecDeque<Data>,
) -> bool {
    let kind = match by_headers(response.status.try_code(), &response.headers) {
        Verdict::Passes => return false,
        Verdict::StaysHere => return true,
        Verdict::Look(kind) => kind,
    };
    let Some((_, receiver)) = done_chan else {
        return match &*response.body.lock() {
            ResponseBody::Done(body) => is_what_it_says(kind, body, true).unwrap_or(false),
            _ => false,
        };
    };
    let mut start = Vec::new();
    while let Some(data) = receiver.recv().await {
        let is_last = match &data {
            Data::Payload(bytes) => {
                let room = LOOK_BEHIND_COMMENT.saturating_sub(start.len());
                start.extend_from_slice(&bytes[..bytes.len().min(room)]);
                false
            },
            Data::ContentLength(_) => false,
            Data::Done | Data::Cancelled | Data::Error(_) => true,
        };
        early.push_back(data);
        if let Some(verdict) = is_what_it_says(kind, &start, is_last) {
            return verdict;
        }
    }
    false
}

fn by_headers(status: Option<StatusCode>, headers: &HeaderMap) -> Verdict {
    let Some(mime_type) = extract_mime_type_as_mime(headers) else {
        return Verdict::Passes;
    };
    let essence = mime_type.essence_str();
    let kind = match essence {
        "image/svg+xml" => return Verdict::Passes,
        "text/html" | "application/xhtml+xml" => Kind::Html,
        "text/xml" | "application/xml" => Kind::Xml,
        "application/json" | "text/json" => Kind::Json,
        "text/plain" => Kind::Text,
        _ if is_document(essence) => return Verdict::StaysHere,
        _ if essence.ends_with("+json") => Kind::Json,
        // Lists of the parts of a film are XML too, and a film may be made of them.
        _ if essence.ends_with("+xml") && !essence.contains("dash") => Kind::Xml,
        _ => return Verdict::Passes,
    };
    // A part from the middle says nothing about the whole.
    let is_part = status == Some(StatusCode::PARTIAL_CONTENT) && kind != Kind::Text;
    if is_part || determine_nosniff(headers) {
        return Verdict::StaysHere;
    }
    Verdict::Look(kind)
}

/// Whether this is a type that no page can use as a part of itself.
fn is_document(essence: &str) -> bool {
    matches!(
        essence,
        "application/pdf" |
            "application/zip" |
            "application/x-zip-compressed" |
            "application/gzip" |
            "application/x-gzip" |
            "application/msword" |
            "application/msexcel" |
            "application/mspowerpoint" |
            "application/vnd.ms-excel" |
            "application/vnd.ms-powerpoint" |
            "application/vnd.ms-word" |
            "application/x-protobuf" |
            "application/x-protobuffer" |
            "application/protobuf" |
            "application/vnd.google.protobuf" |
            "text/csv" |
            "text/calendar" |
            "text/vcard"
    ) || essence.starts_with("application/vnd.openxmlformats-officedocument.") ||
        essence.starts_with("application/vnd.oasis.opendocument.")
}

/// Whether a body is what its type says, as far as its start shows that. None if more of it is needed.
fn is_what_it_says(kind: Kind, start: &[u8], is_all: bool) -> Option<bool> {
    match look(kind, start) {
        Ok(verdict) => Some(verdict),
        // A text alone is JSON too.
        Err(_) if is_all => {
            let start = skip_space(start);
            let is_text = kind == Kind::Json && start.starts_with(b"\"");
            Some(is_text && serde_json::from_slice::<IgnoredAny>(start).is_ok())
        },
        Err(limit) => (start.len() >= limit).then_some(false),
    }
}

/// The same. An error says how much of the body could still tell.
fn look(kind: Kind, start: &[u8]) -> Result<bool, usize> {
    // What sites put before JSON so that it is no script.
    const NO_SCRIPT: [&[u8]; 5] = [b")]}'", b"{}&&", b"for(;;);", b"for (;;);", b"while(1);"];
    let mut rest = skip_space(start);
    if NO_SCRIPT.iter().any(|mark| rest.starts_with(mark)) {
        return Ok(true);
    }
    let mut is_too_short = NO_SCRIPT.iter().any(|mark| mark.starts_with(rest));
    if kind != Kind::Json {
        // Scripts can have these comments too.
        while let Some(comment) = rest.strip_prefix(b"<!--") {
            let end = comment.windows(3).position(|bytes| bytes == b"-->");
            let behind = &comment[end.ok_or(LOOK_BEHIND_COMMENT)? + 3..];
            rest = skip_space(behind);
            // In a script, what follows on the same line belongs to the comment. Some scripts are a
            // page too that way. Chromium lets these pass as well.
            if rest.starts_with(b"<") && !rest.starts_with(b"<!--") {
                let line = behind.iter().position(|byte| matches!(byte, b'\n' | b'\r'));
                rest = skip_space(line.map_or(&[][..], |line| &behind[line..]));
                if rest.is_empty() {
                    return Ok(true);
                }
            }
        }
        if b"<!--".starts_with(rest) {
            is_too_short = true;
        } else if rest[0] == b'<' {
            // No script and no style starts like this.
            return Ok(true);
        }
    }
    if matches!(kind, Kind::Json | Kind::Text) {
        match looks_like_json(rest, kind == Kind::Json) {
            Some(true) => return Ok(true),
            Some(false) => {},
            None => is_too_short = true,
        }
    }
    if is_too_short { Err(LOOK) } else { Ok(false) }
}

/// Whether this is an object with a name in it, which is no script, or a list. None if it ends too early.
fn looks_like_json(mut rest: &[u8], is_strict: bool) -> Option<bool> {
    if is_strict {
        if rest.starts_with(b"\"") {
            return None;
        }
        while let Some(list) = rest.strip_prefix(b"[") {
            rest = skip_space(list);
            match rest.first() {
                None => return None,
                Some(b'[' | b'{') => {},
                Some(byte) => return Some(matches!(byte, b'"' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n')),
            }
        }
    }
    let Some(object) = rest.strip_prefix(b"{") else {
        return Some(false);
    };
    let object = skip_space(object);
    let Some(name) = object.strip_prefix(b"\"") else {
        return if object.is_empty() { None } else { Some(false) };
    };
    let mut is_escaped = false;
    let end = name.iter().position(|byte| {
        let is_end = *byte == b'"' && !is_escaped;
        is_escaped = *byte == b'\\' && !is_escaped;
        is_end
    })?;
    let behind = skip_space(&name[end + 1..]);
    behind.first().map(|byte| *byte == b':')
}

fn skip_space(mut bytes: &[u8]) -> &[u8] {
    for mark in [&b"\xEF\xBB\xBF"[..], b"\xFF\xFE", b"\xFE\xFF"] {
        bytes = bytes.strip_prefix(mark).unwrap_or(bytes);
    }
    // Zeros are the other halves of letters of two bytes.
    let space = |byte: &u8| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0C' | 0);
    let first = bytes.iter().position(space).unwrap_or(bytes.len());
    &bytes[first..]
}

#[cfg(test)]
mod tests {
    use http::header::CONTENT_TYPE;

    use super::*;

    fn headers(mime_type: &str, is_nosniff: bool) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, mime_type.parse().unwrap());
        if is_nosniff {
            headers.insert("x-content-type-options", "nosniff".parse().unwrap());
        }
        headers
    }

    #[test]
    fn types_decide_first() {
        let ok = Some(StatusCode::OK);
        let verdict = |mime_type| by_headers(ok, &headers(mime_type, false));
        for passes in [
            "image/png",
            "image/svg+xml",
            "text/css",
            "text/javascript",
            "application/javascript; charset=utf-8",
            "video/mp4",
            "audio/mpeg",
            "application/octet-stream",
            "application/dash+xml",
            "application/vnd.apple.mpegurl",
            "text/vtt",
            "font/woff2",
        ] {
            assert_eq!(verdict(passes), Verdict::Passes, "{passes}");
            assert_eq!(by_headers(ok, &headers(passes, true)), Verdict::Passes, "{passes}");
        }
        assert_eq!(by_headers(ok, &HeaderMap::new()), Verdict::Passes);
        for (looked_at, kind) in [
            ("text/html; charset=utf-8", Kind::Html),
            ("application/rss+xml", Kind::Xml),
            ("application/vnd.api+json", Kind::Json),
            ("TEXT/PLAIN", Kind::Text),
        ] {
            assert_eq!(verdict(looked_at), Verdict::Look(kind), "{looked_at}");
            assert_eq!(by_headers(ok, &headers(looked_at, true)), Verdict::StaysHere);
        }
        assert_eq!(verdict("application/pdf"), Verdict::StaysHere);
        assert_eq!(verdict("text/csv"), Verdict::StaysHere);
        let part = Some(StatusCode::PARTIAL_CONTENT);
        assert_eq!(by_headers(part, &headers("text/html", false)), Verdict::StaysHere);
        assert_eq!(by_headers(part, &headers("video/mp4", false)), Verdict::Passes);
        assert_eq!(by_headers(part, &headers("text/plain", false)), Verdict::Look(Kind::Text));
    }

    #[test]
    fn pages_and_data_stay() {
        for (kind, body) in [
            (Kind::Html, &b"<!DOCTYPE html><title>Mail</title>"[..]),
            (Kind::Html, b"\xEF\xBB\xBF \n<!-- a --> <!-- b -->\n<p>Mail"),
            (Kind::Html, b"<!-- a --><!DOCTYPE html><title>Mail</title>"),
            (Kind::Html, b"<!-- a --><html>Mail\n"),
            (Kind::Html, b"<!-- a --><html>\n<title>Mail</title>"),
            (Kind::Html, b"\xFF\xFE<\0h\0t\0m\0l\0"),
            (Kind::Html, b")]}'\n[1]"),
            (Kind::Xml, b"<?xml version=\"1.0\"?><feed/>"),
            (Kind::Text, b"<p>Mail"),
            (Kind::Text, b" { \"name\" : 1 }"),
            (Kind::Json, b"{\"a\\\"b\": 1}"),
            (Kind::Json, b"{\"a\":"),
            (Kind::Json, b"[{\"a\": 1}]"),
            (Kind::Json, b"[ [ \"a\" ] ]"),
            (Kind::Json, b"[-1]"),
            (Kind::Json, b"for (;;);{}"),
        ] {
            let text = String::from_utf8_lossy(body);
            assert_eq!(is_what_it_says(kind, body, false), Some(true), "{kind:?} {text}");
            assert_eq!(is_what_it_says(kind, body, true), Some(true), "{kind:?} {text}");
        }
        assert_eq!(is_what_it_says(Kind::Json, b"\"token\"", true), Some(true));
    }

    #[test]
    fn scripts_with_the_wrong_type_pass() {
        for (kind, body) in [
            (Kind::Html, &b"globalThis.ran = true;"[..]),
            (Kind::Html, b"<!-- a\nran = 1;\n//-->"),
            (Kind::Html, b"<!-- a\n// -->\nran = 1;"),
            (Kind::Html, b"<!-- a --> <script>\n//<![CDATA[\nran = 1;\n//]]>--></script>"),
            (Kind::Html, b"<!--/*--><html><script><!--//*/\n\nran = 1;\n//--></script></html>"),
            (Kind::Text, b"{ let a = 1; }"),
            (Kind::Text, b"[1, 2].forEach(run);"),
            (Kind::Text, b"body { color: red }"),
            (Kind::Json, b"callback({\"a\": 1});"),
            (Kind::Json, b"/**/callback([1]);"),
            (Kind::Json, b"{}"),
            (Kind::Json, b"[]"),
            (Kind::Json, b"\"use strict\"; run();"),
            (Kind::Html, b""),
            (Kind::Html, b"GIF89a"),
        ] {
            let text = String::from_utf8_lossy(body);
            assert_eq!(is_what_it_says(kind, body, true), Some(false), "{kind:?} {text}");
        }
    }

    #[test]
    fn short_starts_wait_for_more() {
        for (kind, start) in [
            (Kind::Html, &b""[..]),
            (Kind::Html, b" \n"),
            (Kind::Html, b"<!"),
            (Kind::Html, b"<!-- a"),
            (Kind::Text, b"{"),
            (Kind::Text, b"{\"na"),
            (Kind::Json, b"[ "),
            (Kind::Json, b"[{"),
            (Kind::Json, b")]"),
            (Kind::Json, b"\"tok"),
        ] {
            let text = String::from_utf8_lossy(start);
            assert_eq!(is_what_it_says(kind, start, false), None, "{kind:?} {text}");
        }
        // But not for ever.
        assert_eq!(is_what_it_says(Kind::Html, &[b' '; LOOK], false), Some(false));
        let mut comment = b"<!--".to_vec();
        comment.resize(LOOK, b'a');
        assert_eq!(is_what_it_says(Kind::Html, &comment, false), None);
        comment.extend_from_slice(b"--><html>");
        assert_eq!(is_what_it_says(Kind::Html, &comment, false), Some(true));
        comment[4..].fill(b'a');
        comment.resize(LOOK_BEHIND_COMMENT, b'a');
        assert_eq!(is_what_it_says(Kind::Html, &comment, false), Some(false));
    }
}
