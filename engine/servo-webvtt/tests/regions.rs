//! Added for Sanderling: regions and style sheets in WebVTT files.

use std::cell::RefCell;

use servo_webvtt::cue::settings::WebVttCue;
use servo_webvtt::region::WebVttRegion;
use servo_webvtt::{IncrementalWebVTTParser, WebVttParserSink};

#[derive(Default)]
struct Sink {
    cues: RefCell<Vec<WebVttCue>>,
    regions: RefCell<Vec<WebVttRegion>>,
    styles: RefCell<Vec<String>>,
}

impl WebVttParserSink<()> for Sink {
    fn consume_cue(&self, _: &mut (), cue: WebVttCue) {
        self.cues.borrow_mut().push(cue);
    }

    fn consume_region(&self, _: &mut (), region: WebVttRegion) {
        self.regions.borrow_mut().push(region);
    }

    fn consume_style(&self, _: &mut (), style: &str) {
        self.styles.borrow_mut().push(style.to_owned());
    }
}

fn parse(input: &str) -> Sink {
    let mut parser = IncrementalWebVTTParser::new(Sink::default());
    parser.parse_sync(&mut (), input).unwrap();
    parser.sink
}

#[test]
fn finds_regions_and_styles() {
    let sink = parse(
        "WEBVTT - a title\r\n\r\nSTYLE\r\n::cue {\r\n  color: red;\r\n}\r\n\r\nREGION \nid:fred width:40%\n\
         lines:2 regionanchor:0%,100% viewportanchor:10%,90% scroll:up\n\nNOTE nothing\n\n\
         00:00.000 --> 00:05.000 region:fred align:left\nHi\n\n\
         00:01.000 --> 00:05.000 region:fred line:3\nThere\n\n\
         00:02.000 --> 00:05.000 region:fred vertical:rl\nTurned\n\n\
         STYLE\n::cue { color: blue }\n",
    );
    assert_eq!(*sink.styles.borrow(), ["::cue {\n  color: red;\n}"]);
    let region = WebVttRegion {
        identifier: "fred".into(),
        width: 40.,
        lines: 2,
        anchor: (0., 100.),
        viewport_anchor: (10., 90.),
        scrolls_up: true,
    };
    assert_eq!(*sink.regions.borrow(), [region]);
    let cues = sink.cues.borrow();
    assert_eq!(cues[0].region.as_deref(), Some("fred"));
    assert_eq!((&cues[1].region, &cues[2].region), (&None, &None));
    assert_eq!((cues.len(), cues[0].text.as_str()), (3, "Hi"));
}

#[test]
fn passes_over_wrong_settings() {
    let sink = parse("WEBVTT\n\nREGION\nid: width:400% lines:-2 lines:x viewportanchor:5% scroll:down");
    assert_eq!(*sink.regions.borrow(), [WebVttRegion::default()]);
    assert!(parse("WEBVTT\n\nREGIONS\nid:a\n\nSTYLE\n").styles.borrow().is_empty());
}
