/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: files with subtitles that are wrong in all ways. Reads them, and looks
//! whether anything is nested too deep, and whether a style is about something other than subtitles.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use servo_webvtt::cue::text::{
    DEEPEST, WebVTTNodeObject, WebVTTNodeObjectIterable, webvtt_cue_text_parsing_rules,
};
use servo_webvtt::cue::settings::WebVttCue;
use servo_webvtt::cue_styles::rewrite;
use servo_webvtt::region::WebVttRegion;
use servo_webvtt::{IncrementalWebVTTParser, WebVttParserSink};

/// What files are made of. Chance puts it together.
const PARTS: &[&str] = &[
    "WEBVTT", "\n", "\n\n", "\r\n", "\r", " ", "\t", "\0", "\u{feff}", "STYLE", "REGION", "NOTE",
    "00:00.000 --> 00:01.000", "99999999999:59:59.999", "-->", "00:61.1", "id:a", "region:a",
    "width:101%", "lines:99999999999", "regionanchor:0%,100%", "scroll:up", "line:-1", "line:50%,end",
    "position:1e9%", "size:", "align:left", "vertical:rl", "<b>", "</b>", "<i.a.b>", "<v Ann>",
    "</v>", "<ruby>", "<rt>", "</rt>", "</ruby>", "<lang de>", "</lang>", "<00:00.500>", "<", ">", "&",
    "&amp;", "&#x110000;", "&#0;", "&notit;", "::cue", "::cue(", "::cue-region", ")", "(", "{", "}",
    "[", "]", "\"", "'", "\\", "/*", "*/", "/", "*", ",", ":", ";", ".root", "+", "~", "> b", "b", "v",
    "color: red", "url(a)", "@media all", "\u{1f600}", "\u{202e}", "ä",
];

struct Chance(u64);

impl Chance {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn text(&mut self, from: &str) -> String {
        let mut text = from.to_owned();
        for _ in 0..self.below(60) {
            let part = PARTS[self.below(PARTS.len())];
            // Some faults need many of the same.
            let times = if self.below(50) == 0 { self.below(300) } else { 1 };
            text.push_str(&part.repeat(times));
        }
        text
    }
}

#[derive(Default)]
struct Sink {
    cues: RefCell<Vec<String>>,
    texts: RefCell<Vec<String>>,
    others: RefCell<Vec<String>>,
}

impl WebVttParserSink<()> for Sink {
    fn consume_cue(&self, _: &mut (), cue: WebVttCue) {
        self.texts.borrow_mut().push(cue.text.clone());
        self.cues.borrow_mut().push(format!("{cue:?}"));
    }

    fn consume_region(&self, _: &mut (), region: WebVttRegion) {
        self.others.borrow_mut().push(format!("{region:?}"));
    }

    fn consume_style(&self, _: &mut (), style: &str) {
        check_style(style);
        self.others.borrow_mut().push(style.to_owned());
    }
}

fn check_text(text: &str) {
    fn depth(node: &WebVTTNodeObject) -> usize {
        (node.children().iter()).map(|child| 1 + depth(child)).max().unwrap_or(0)
    }
    let result = webvtt_cue_text_parsing_rules(text, None);
    let steps = WebVTTNodeObjectIterable::into_iter(result.clone()).count();
    assert!(steps <= 2 * text.len() + 2, "{steps} steps: {text:?}");
    let deepest = depth(&result);
    assert!(deepest <= DEEPEST + 1, "{deepest} deep: {text:?}");
}

/// Every selector begins with the class of cues or regions, and goes on inside of them.
fn check_style(style: &str) {
    let sheet = rewrite(style);
    assert!(!sheet.contains("/*") && !sheet.contains('\\'), "{style:?}: {sheet:?}");
    let (mut selector, mut quote, mut brackets, mut is_in_body) = (String::new(), None, 0, false);
    let check = |selector: &str| {
        let text = selector.trim();
        let inside = (text.strip_prefix(".cue-region")).or_else(|| text.strip_prefix(".cue-text"));
        let inside = inside.unwrap_or_else(|| panic!("{style:?}: {sheet:?}"));
        assert!(inside.is_empty() || inside.starts_with(' '), "{style:?}: {sheet:?}");
        assert!(!inside.trim().starts_with(['+', '~', '>', '|', '&']), "{style:?}: {sheet:?}");
    };
    for letter in sheet.chars() {
        if let Some(open) = quote {
            assert!(letter != '\n', "{style:?}: {sheet:?}");
            quote = Some(open).filter(|open| *open != letter);
            continue;
        }
        match letter {
            '"' | '\'' => quote = Some(letter),
            '{' => {
                assert!(!is_in_body, "{style:?}: {sheet:?}");
                check(&std::mem::take(&mut selector));
                is_in_body = true;
            },
            '}' => is_in_body = false,
            '[' if !is_in_body => brackets += 1,
            ']' if !is_in_body => brackets -= 1,
            ',' if !is_in_body && brackets == 0 => check(&std::mem::take(&mut selector)),
            letter if !is_in_body => selector.push(letter),
            _ => {},
        }
    }
}

fn try_for(time: Duration, seed: u64) {
    let mut chance = Chance(seed);
    let start = Instant::now();
    while start.elapsed() < time {
        for _ in 0..100 {
            check_style(&chance.text("::cue"));
            check_text(&chance.text("<b>"));
            let file = chance.text("WEBVTT\n\n");
            let mut whole = IncrementalWebVTTParser::new(Sink::default());
            let result = whole.parse_sync(&mut (), &file);
            for text in whole.sink.texts.borrow().iter() {
                check_text(text);
            }
            drop(result);
        }
    }
}

#[test]
fn a_short_while() {
    try_for(Duration::from_secs(2), 0x9e37_79b9_7f4a_7c15);
}

#[test]
#[ignore = "as long as FUZZ_SECONDS says"]
fn a_long_while() {
    let seconds = std::env::var("FUZZ_SECONDS").ok().and_then(|text| text.parse().ok()).unwrap_or(60);
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let seed = time.as_nanos() as u64 | 1;
    println!("seed {seed}");
    try_for(Duration::from_secs(seconds), seed);
}
