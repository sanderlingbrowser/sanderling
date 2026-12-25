/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: files with many icons, of which `<use href="icons.svg#name">` shows one.
//!
//! A page's document fetches such a file once, when an inline `<svg>` first refers to it. The
//! elements with an id are then kept as text, which `inline_svg.rs` puts into the drawings.

use std::cell::RefCell;

use bytes::Bytes;
use js::context::{JSContext, NoGC};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{Destination, RequestId};
use net_traits::{FetchMetadata, NetworkError, ResourceFetchTiming};
use resvg::usvg::roxmltree;
use rustc_hash::{FxHashMap, FxHashSet};
use servo_url::ServoUrl;

use super::inline_svg::{escape, is_plain_name};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::document::Document;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::NodeTraits;
use crate::dom::performance::performanceresourcetiming::InitiatorType;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::fetch::fetch::{
    RequestWithGlobalScope, create_a_potential_cors_request_with_claim,
};
use crate::fetch::network_listener::{
    FetchResponseListener, ResourceTimingListener, submit_timing,
};

/// Larger files are not read, and neither are more elements after this much text.
const MAX_SIZE: usize = 32 * 1024 * 1024;

const MAX_DEPTH: usize = 100;

const XLINK: &str = "http://www.w3.org/1999/xlink";

#[derive(Default)]
struct Sprite {
    /// The elements with an id, and the ids that each of them refers to.
    elements: FxHashMap<String, (String, Vec<String>)>,
}

enum SpriteFile {
    /// It is on its way, and these drawings wait for it.
    Loading(Vec<Trusted<SVGSVGElement>>),
    /// If it could not be loaded, nothing is in it.
    Loaded(Sprite),
}

/// The files that the drawings of a document refer to, in the order in which they did.
#[derive(Default)]
pub(crate) struct SpriteFiles(RefCell<Vec<(ServoUrl, SpriteFile)>>);

impl Document {
    /// Adds the element that `url` refers to and all that it needs to `elements`, unless they are
    /// in there already, and returns its id there. If its file is not there yet, `svg` is told
    /// when it is.
    pub(crate) fn sprite_element(
        &self,
        svg: Option<&SVGSVGElement>,
        mut url: ServoUrl,
        elements: &mut Vec<(String, String)>,
    ) -> Option<String> {
        let id = url.fragment()?.to_owned();
        let id = percent_encoding::percent_decode_str(&id)
            .decode_utf8_lossy()
            .into_owned();
        url.as_mut_url().set_fragment(None);
        if url.origin() != self.window().origin().immutable().clone() {
            return None;
        }

        let mut files = self.sprite_files().0.borrow_mut();
        let Some(index) = files.iter().position(|(other, _)| *other == url) else {
            let waiting = svg.map(Trusted::new).into_iter().collect();
            files.push((url.clone(), SpriteFile::Loading(waiting)));
            drop(files);
            self.fetch_sprite(url);
            return None;
        };
        let sprite = match &mut files[index].1 {
            SpriteFile::Loading(waiting) => {
                if let Some(svg) = svg {
                    waiting.push(Trusted::new(svg));
                }
                return None;
            },
            SpriteFile::Loaded(sprite) => sprite,
        };

        // No id in the page has a colon and a number in front.
        let name = |id: &str| format!("{index}:{id}");
        if !sprite.elements.contains_key(&id) {
            return None;
        }
        let mut wanted = vec![id.clone()];
        while let Some(id) = wanted.pop() {
            let name = name(&id);
            if elements.iter().any(|(other, _)| *other == name) {
                continue;
            }
            if let Some((xml, others)) = sprite.elements.get(&id) {
                elements.push((name, xml.replace(PREFIX, &format!("{index}:"))));
                wanted.extend(others.iter().cloned());
            }
        }
        Some(name(&id))
    }

    fn fetch_sprite(&self, url: ServoUrl) {
        let global = self.owner_global();
        let Ok(claimed_url) = UrlWithBlobClaim::for_url(url.clone()) else {
            return;
        };
        let request = create_a_potential_cors_request_with_claim(
            Some(self.webview_id()),
            claimed_url,
            Destination::Image,
            None,
            Some(true),
            global.get_referrer(),
        )
        .with_global_scope(&global);
        self.fetch_background(
            request,
            SpriteListener {
                document: Trusted::new(self),
                url,
                data: Vec::new(),
                is_successful: false,
            },
        );
    }

    /// Lets the drawings that wait for a file be drawn again.
    fn finish_sprite(&self, no_gc: &NoGC, url: &ServoUrl, sprite: Sprite) {
        let mut files = self.sprite_files().0.borrow_mut();
        let Some((_, file)) = files.iter_mut().find(|(other, _)| other == url) else {
            return;
        };
        let old = std::mem::replace(file, SpriteFile::Loaded(sprite));
        drop(files);
        if let SpriteFile::Loading(waiting) = old {
            for svg in waiting {
                svg.root().write_down_again(no_gc);
            }
        }
    }
}

struct SpriteListener {
    document: Trusted<Document>,
    url: ServoUrl,
    data: Vec<u8>,
    is_successful: bool,
}

impl FetchResponseListener for SpriteListener {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {}

    fn process_response(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        metadata: Result<FetchMetadata, NetworkError>,
    ) {
        self.is_successful =
            metadata.is_ok_and(|metadata| metadata.metadata().status.is_success());
    }

    fn process_response_chunk(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        chunk: Bytes,
    ) {
        if self.data.len() + chunk.len() > MAX_SIZE {
            self.is_successful = false;
        }
        if self.is_successful {
            self.data.extend_from_slice(&chunk);
        }
    }

    fn process_response_eof(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        response: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    ) {
        let sprite = if self.is_successful && response.is_ok() {
            read(&String::from_utf8_lossy(&self.data)).unwrap_or_default()
        } else {
            Sprite::default()
        };
        self.document.root().finish_sprite(cx.no_gc(), &self.url, sprite);
        submit_timing(cx, global, &self, &response, &timing);
    }

    fn process_csp_violations(
        &mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        violations: Vec<Violation>,
    ) {
        global.report_csp_violations(cx, violations, None, None);
    }
}

impl ResourceTimingListener for SpriteListener {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl) {
        (InitiatorType::LocalName("use".into()), self.url.clone())
    }
}

/// Stands for what comes before the ids of a file, until they are used in a drawing. XML cannot
/// have this character.
const PREFIX: char = '\u{1}';

fn read(text: &str) -> Option<Sprite> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(text, options).ok()?;
    let mut sprite = Sprite::default();
    let mut size = 0;
    for node in document.descendants() {
        let Some(id) = node.attribute("id").filter(|_| node.is_element()) else {
            continue;
        };
        if sprite.elements.contains_key(id) {
            continue;
        }
        let mut xml = String::new();
        let mut wanted = FxHashSet::default();
        write(node, &mut xml, &mut wanted, 0);
        size += xml.len();
        if size > MAX_SIZE {
            break;
        }
        sprite
            .elements
            .insert(id.to_owned(), (xml, wanted.into_iter().collect()));
    }
    Some(sprite)
}

fn write(
    node: roxmltree::Node<'_, '_>,
    xml: &mut String,
    wanted: &mut FxHashSet<String>,
    depth: usize,
) {
    if node.is_text() {
        escape(xml, node.text().unwrap_or_default());
        return;
    }
    let name = node.tag_name().name();
    if !node.is_element() ||
        !is_plain_name(name) ||
        depth > MAX_DEPTH ||
        matches!(name, "script" | "foreignObject")
    {
        return;
    }
    xml.push('<');
    xml.push_str(name);
    for attribute in node.attributes() {
        let is_link = attribute.name() == "href" &&
            matches!(attribute.namespace(), None | Some(XLINK));
        let name = match attribute.namespace() {
            _ if is_link => "xlink:href",
            None if is_plain_name(attribute.name()) => attribute.name(),
            _ => continue,
        };
        if name.starts_with("on") {
            continue;
        }
        let value = attribute.value();
        let value = match name {
            "id" => format!("{PREFIX}{value}"),
            "xlink:href" => match value.trim().strip_prefix('#') {
                Some(id) => {
                    wanted.insert(id.to_owned());
                    format!("#{PREFIX}{id}")
                },
                None => value.to_owned(),
            },
            _ => prefix_urls(value, wanted),
        };
        xml.push(' ');
        xml.push_str(name);
        xml.push_str("=\"");
        // `escape` leaves out what XML does not allow, and so the prefix.
        for (index, part) in value.split(PREFIX).enumerate() {
            if index > 0 {
                xml.push(PREFIX);
            }
            escape(xml, part);
        }
        xml.push('"');
    }
    xml.push('>');
    for child in node.children() {
        write(child, xml, wanted, depth + 1);
    }
    xml.push_str("</");
    xml.push_str(name);
    xml.push('>');
}

/// Puts the prefix into every `url(#id)`.
fn prefix_urls(value: &str, wanted: &mut FxHashSet<String>) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((before, after)) = rest.split_once("url(") {
        result.push_str(before);
        let (url, next) = after.split_once(')').unwrap_or((after, ""));
        match url.trim_matches([' ', '"', '\'']).strip_prefix('#') {
            Some(id) => {
                wanted.insert(id.to_owned());
                result.push_str(&format!("url(#{PREFIX}{id})"));
            },
            None => result.push_str(&format!("url({url})")),
        }
        rest = next;
    }
    result.push_str(rest);
    result
}
