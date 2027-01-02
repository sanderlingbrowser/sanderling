//! Takes stories out of pages with the code of the reader, and opens the reader without a story.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;

use sanderling::bench;

const EXTRACT: &str = include_str!("../src/reader/extract.js");

const LONG: &str = "Each wave that pulls back uncovers small crabs and worms for a second or two, before they \
    dig themselves in again, and a sanderling has exactly that long to run in and get out.";

/// A story with much around it, as pages have it.
fn news() -> String {
    format!(
        r##"<!DOCTYPE html><html lang="en"><title>The Birds | The Shoreline</title>
        <meta property="og:site_name" content="The Shoreline"><meta name="author" content="By Dana Reed">
        <nav><a href="/">Home</a> <a href="/birds">Birds</a></nav><div class="ad">MEGA SALE</div>
        <main><article><h1>The Birds</h1><div class="share-buttons"><a href="#a">Share</a></div>
        <figure><img src="/no.svg" width="1600" height="1000" alt="Birds"><figcaption>At the edge</figcaption></figure>
        <p>First. {LONG}</p><p>Second <em>with</em> <a href="/place">a link</a> and <a href="javascript:alert(1)">no link</a>. {LONG}</p>
        <div class="ad">Is your sunscreen lying to you?</div><h2>Built for running</h2>
        <blockquote><p>Said somebody.</p></blockquote><ul><li>One<li>Two</ul><p hidden>Secret. {LONG}</p>
        <div class="newsletter"><p>Join a million readers.</p></div><p>Third<br><br>Fourth. {LONG}</p>
        <table><tr><th>When<th>What<tr><td>Winter<td>Pale</table>
        <iframe src="about:blank"></iframe><script>var story = "<p>script</p>"</script><p>Last. {LONG}</p>
        <div class="comments"><p>First!! {LONG}</p></div></article>
        <div class="sidebar"><ul><li><a href="/1">Ten crabs</a><li><a href="/2">Is sand over?</a></ul></div></main>"##
    )
}

/// A page whose picture and author stand between its title and the box with the text.
fn apart() -> String {
    format!(
        r##"<!DOCTYPE html><html lang="en"><title>The Birds</title><meta name="author" content="Dana Reed">
        <article><h1>The Birds</h1><a href="/"><img src="/face.png" width="60" height="60"></a>
        <img src="/bird.png" width="600" height="400"><div><p>By Dana Reed, January 1, 2027</p>
        <p>Dana Reed is a birder. {LONG}</p><p>Second. {LONG}</p><p>Third. {LONG}</p></div></article>"##
    )
}

/// Runs once the page is there. Its title is what the test looks at.
fn told(page: &str, answer: &str) -> String {
    format!(
        "{page}<script>{{ const story = JSON.parse(({EXTRACT})()); \
         const plain = (spans) => spans.map((span) => span.text).join(''); \
         document.title = {answer}; }}</script>"
    )
}

const ALL: &str = "[story.title, story.author, story.site, ...story.blocks.map((block) => block.type + ':' \
    + (block.spans ? plain(block.spans).split(' ')[0].replace(/\\W/g, '') : ''))].join(' ')";
const LINKS: &str = "story.blocks[2].spans.map((span) => (span.i ? 'i' : '') \
    + (span.href ? new URL(span.href).pathname : '')).join('|')";

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|length| length > 2) {
                    line.clear();
                }
                let path = first.split(' ').nth(1).unwrap_or_default();
                let body = match path {
                    "/all" => told(&news(), ALL),
                    "/apart" => told(&apart(), ALL),
                    "/links" => told(&news(), LINKS),
                    "/none" => format!(
                        "<title>-</title><p>Nothing to read.</p>\
                         <script>document.title = 'found ' + ({EXTRACT})()</script>"
                    ),
                    "/page?a=1&b=%26" => "<title>the page itself</title>".to_owned(),
                    _ => String::new(),
                };
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    address
}

fn title(address: &str) -> String {
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, address).unwrap();
    result.title.unwrap_or_default()
}

#[test]
fn only_the_story() {
    let server = serve();
    assert_eq!(
        title(&format!("{server}/all")),
        "The Birds Dana Reed The Shoreline picture: text:First text:Second heading:Built quote: list: \
         text:Third text:Fourth table: text:Last"
    );
    assert_eq!(
        title(&format!("{server}/apart")),
        "The Birds Dana Reed 127.0.0.1 picture: text:Dana text:Second text:Third"
    );
    assert_eq!(title(&format!("{server}/none")), "found null");
}

#[test]
fn links_that_lead_to_the_web() {
    let server = serve();
    assert_eq!(title(&format!("{server}/links")), "|i||/place|");
}

/// As after a restart, when no story is in memory.
#[test]
fn without_a_story_the_page_opens() {
    let server = serve();
    let reader = format!("sanderling://reader/?{server}/page?a=1&b=%26");
    assert_eq!(title(&reader), "the page itself");
}
