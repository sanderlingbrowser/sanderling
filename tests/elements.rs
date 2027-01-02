//! Looks into a page and changes it as the element inspector does. All in one test, because a
//! process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use servo::{
    JSValue, LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, StringRequest, UserContentManager, WebView, WebViewBuilder,
    WebViewDelegate, WorldDocumentId, WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

#[path = "../src/inspect/mod.rs"]
#[allow(dead_code)]
mod inspect;

use inspect::{Answer, Client, Inspector};

const TIMEOUT: Duration = Duration::from_secs(30);

const PAGE: &str = r#"<!DOCTYPE html><title>page</title>
<style>
  body { margin: 0; color: rgb(1, 2, 3); }
  #box { width: 100px; height: 40px; padding: 5px; border: 2px solid; margin: 3px; }
  .big { width: 120px !important; color: red; }
  .big { colour: red; margin-left: 9px; }
  @media (min-width: 10px) { div.big { height: 50px; } }
  .big::before { content: "x"; }
</style>
<div id="box" class="big" style="height: 60px">text</div>
<ul id="list"><li>one<li>two<li><b>three</b></ul>
<div id="host"></div>
<iframe id="frame" src="/frame" style="border: 0; width: 100px; height: 60px; display: block"></iframe>
<script>
  document.getElementById("host").attachShadow({ mode: "closed" }).innerHTML =
    "<style>p { color: blue }</style><p>in the shadow</p>";
  document.getElementById("box").addEventListener("click", () => {});
  document.body.addEventListener("keydown", () => {}, true);
</script>"#;
const FRAME: &str = "<!DOCTYPE html><body style='margin:0'><p id=inner style='margin:0;height:50px'>in the frame</p>";

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let Some(first) = lines.next().transpose()? else {
        return Ok(());
    };
    while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
    let body = if first.contains("/frame") { FRAME } else { PAGE };
    let length = body.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {length}\r\n\r\n{body}"
    )
}

struct Page {
    inspector: Rc<Inspector>,
}

impl WebViewDelegate for Page {
    fn handle_world_message(&self, page: WebView, message: WorldMessage, request: StringRequest) {
        self.inspector.handle(&page, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.inspector.document_closed(document);
    }
}

struct Browser {
    servo: Servo,
    view: WebView,
    inspector: Rc<Inspector>,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn try_call(&self, method: &str, params: Value) -> Answer {
        let answer = Rc::new(RefCell::new(None));
        let place = answer.clone();
        self.inspector
            .call(self.view.id(), method, params, move |it| {
                place.replace(Some(it));
            });
        self.wait_until(method, || answer.borrow().is_some());
        answer.take().unwrap()
    }

    fn call(&self, method: &str) -> Value {
        self.try_call(method, json!({})).unwrap_or_else(|failure| panic!("{method}: {failure:?}"))
    }


    /// What a script of the page itself sees.
    fn page(&self, script: &str) -> Value {
        let answer = Rc::new(RefCell::new(None));
        let place = answer.clone();
        self.view.evaluate_javascript(format!("String({script})"), move |it| {
            place.replace(Some(it));
        });
        self.wait_until(script, || answer.borrow().is_some());
        match answer.take().unwrap() {
            Ok(JSValue::String(text)) => text.into(),
            other => panic!("{script}: {other:?}"),
        }
    }

    fn find(&self, selector: &str) -> u64 {
        let root = self.try_call("DOM.getDocument", json!({ "depth": 0 })).unwrap();
        let params = json!({ "nodeId": root["root"]["nodeId"], "selector": selector });
        let found = self.try_call("DOM.querySelector", params).unwrap();
        found["nodeId"].as_u64().unwrap_or_else(|| panic!("no {selector}"))
    }

    fn on(&self, method: &str, node: u64) -> Value {
        self.try_call(method, json!({ "nodeId": node }))
            .unwrap_or_else(|failure| panic!("{method}: {failure:?}"))
    }

    fn event(&self, client: &Client, method: &str) -> Value {
        let found = RefCell::new(None);
        self.wait_until(method, || {
            let events = client.take_events();
            let event = events.into_iter().find(|event| event.method == method);
            event.map(|event| found.replace(Some(event.params))).is_some()
        });
        found.take().unwrap()
    }
}

fn selectors(styles: &Value) -> Vec<&str> {
    let rules = styles["matchedCSSRules"].as_array().unwrap();
    rules.iter().map(|it| it["rule"]["selectorList"]["text"].as_str().unwrap()).collect()
}

fn property<'a>(style: &'a Value, name: &str) -> &'a Value {
    let list = style["cssProperties"].as_array().unwrap();
    list.iter().find(|it| it["name"] == name).unwrap_or_else(|| panic!("no {name} in {style}"))
}

#[test]
fn elements_can_be_looked_at_and_changed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            thread::spawn(move || answer(stream.unwrap()));
        }
    });
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            dom_adoptedstylesheet_enabled: true,
            network_http_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 400)).unwrap());
    let content = Rc::new(UserContentManager::new(&servo));
    let inspector = Rc::new(Inspector::new(content.clone()));
    let view = WebViewBuilder::new(&servo, context)
        .delegate(Rc::new(Page { inspector: inspector.clone() }))
        .user_content_manager(content)
        .url(site)
        .build();
    let browser = Browser { servo, view, inspector };
    browser.wait_until("the page", || browser.view.load_status() == LoadStatus::Complete);
    let client = browser.inspector.watch(&browser.view);

    // The tree.
    let root = browser.try_call("DOM.getDocument", json!({ "depth": 3 })).unwrap()["root"].take();
    let html = &root["children"][1];
    assert_eq!((&root["nodeType"], &html["localName"]), (&json!(9), &json!("html")));
    browser.wait_until("the frame", || browser.inspector.frames(browser.view.id()).len() == 2);
    let node = browser.find("#box");
    let described = browser.on("DOM.describeNode", node)["node"].take();
    assert_eq!(described["attributes"], json!(["id", "box", "class", "big", "style", "height: 60px"]));
    let path = browser.on("DOM.getNodePath", node)["path"].take();
    assert_eq!(path.as_array().unwrap().len(), 3);
    // Also what the page itself could not find.
    let host = browser.find("#host");
    let host = browser.try_call("DOM.describeNode", json!({ "nodeId": host, "depth": 2 })).unwrap();
    assert_eq!(host["node"]["shadowRoots"][0]["children"][1]["localName"], "p");

    let search = |query: &str| {
        let search = browser.try_call("DOM.performSearch", json!({ "query": query })).unwrap();
        search["resultCount"].as_u64().unwrap()
    };
    assert_eq!((search("ul li"), search("three"), search("nowhere to be found")), (3, 1, 0));

    // Places, also in a frame.
    let at = |x, y| browser.try_call("DOM.getNodeForLocation", json!({ "x": x, "y": y })).unwrap();
    assert_eq!(at(20, 20)["nodeId"].as_u64(), Some(node));
    let frame = browser.find("#frame");
    let top: f64 = {
        let model = browser.on("DOM.getBoxModel", frame);
        model["model"]["content"][1].as_f64().unwrap()
    };
    let inside = at(10, top as i64 + 10)["inside"].take();
    let inner = browser.try_call("DOM.getNodeForLocation", inside).unwrap()["nodeId"].as_u64().unwrap();
    let inner = browser.on("DOM.describeNode", inner)["node"].take();
    assert_eq!(inner["attributes"][1], "inner");

    // The box.
    let model = browser.on("DOM.getBoxModel", node)["model"].take();
    assert_eq!((&model["width"], &model["height"]), (&json!(134), &json!(74)), "{model}");
    assert_eq!(model["margin"][0], 0);

    // Its rules, the strongest first.
    let styles = browser.on("CSS.getMatchedStylesForNode", node);
    assert_eq!(selectors(&styles), [".big", "#box", "div.big", ".big"]);
    assert_eq!(styles["pseudoElements"][0]["pseudoType"], "before");
    // What is important comes first.
    let rule = |index: usize| &styles["matchedCSSRules"][index]["rule"];
    assert_eq!(property(&rule(1)["style"], "width")["overridden"], true);
    assert_eq!(property(&rule(0)["style"], "width")["overridden"], false);
    assert_eq!(property(&rule(1)["style"], "height")["overridden"], true);
    assert_eq!(rule(2)["around"], json!(["@media (min-width: 10px)"]));
    let body = &styles["inherited"][0];
    assert_eq!(body["nodeName"], "body");
    let inherited = &body["matchedCSSRules"][0]["rule"]["style"];
    assert_eq!(property(inherited, "color")["overridden"], true);
    assert_eq!(property(inherited, "margin")["isNotInherited"], true);

    // Changing them.
    let set = |style: &Value, text: &str| {
        let edits = json!([{ "styleSheetId": style["styleSheetId"], "text": text }]);
        browser.try_call("CSS.setStyleTexts", json!({ "nodeId": node, "edits": edits })).unwrap()
    };
    let height = "document.getElementById('box').offsetHeight";
    set(&styles["inlineStyle"], "/* height: 60px; */");
    assert_eq!(browser.page(height), "54");
    let styles = browser.on("CSS.getMatchedStylesForNode", node);
    assert_eq!(property(&styles["inlineStyle"], "height")["disabled"], true);
    set(&styles["matchedCSSRules"][1]["rule"]["style"], "width: 100px; height: 70px; padding: 5px; border: 2px solid; margin: 3px;");
    assert_eq!(browser.page(height), "84");
    let params = json!({ "nodeId": node, "selector": "#box" });
    let own = browser.try_call("CSS.addRuleForNode", params).unwrap();
    set(&own["rule"]["style"], "height: 80px;");
    assert_eq!(browser.page(height), "94");
    assert_eq!(browser.page("document.adoptedStyleSheets.length"), "0");
    let params = json!({ "nodeId": node, "styleSheetId": own["rule"]["styleSheetId"], "selector": "#other" });
    browser.try_call("CSS.setRuleSelector", params.clone()).unwrap();
    assert_eq!(browser.page(height), "84");
    let mut wrong = params;
    wrong["selector"] = "a{".into();
    assert!(browser.try_call("CSS.setRuleSelector", wrong).is_err());
    let computed = browser.on("CSS.getComputedStyleForNode", node);
    let computed = computed["computedStyle"].as_array().unwrap();
    assert!(computed.contains(&json!({ "name": "height", "value": "70px" })));

    // Changing the page, and hearing of what it changes itself.
    client.take_events();
    let params = json!({ "nodeId": node, "name": "class", "text": "class=\"big wide\" title=box" });
    browser.try_call("DOM.setAttributesAsText", params).unwrap();
    assert_eq!(browser.page("document.getElementById('box').title"), "box");
    let changed = browser.event(&client, "DOM.attributeModified");
    assert_eq!((&changed["name"], &changed["value"]), (&json!("class"), &json!("big wide")));
    let list = browser.find("#list");
    browser.try_call("DOM.requestChildNodes", json!({ "nodeId": list })).unwrap();
    client.take_events();
    browser.page("document.querySelector('li').remove()");
    let changed = browser.event(&client, "DOM.setChildNodes");
    assert_eq!(changed["parentId"].as_u64(), Some(list));
    let left = changed["nodes"].as_array().unwrap();
    assert_eq!(left.len(), 2, "{changed}");
    let last = left[1]["nodeId"].as_u64().unwrap();
    assert_eq!(browser.on("DOM.getSelector", last)["selector"], "li:nth-of-type(2)");
    assert_eq!(browser.on("DOM.getOuterHTML", last)["outerHTML"], "<li><b>three</b></li>");
    browser.on("DOM.removeNode", last);
    assert_eq!(browser.page("document.querySelectorAll('li').length"), "1");

    let listeners = browser.on("DOM.getListenerTypes", node);
    let listeners = listeners["listeners"].as_array().unwrap();
    assert_eq!((&listeners[0]["type"], &listeners[0]["useCapture"]), (&json!("click"), &json!(false)));
    assert!(listeners.iter().any(|it| it["type"] == "keydown" && it["useCapture"] == true));

    browser.on("Overlay.highlightNode", node);
    browser.try_call("Overlay.hideHighlight", json!({})).unwrap();

    // The page cannot reach any of it.
    let ours = "Object.getOwnPropertyNames(window).filter((name) => /anderling|inspect/i.test(name))";
    assert_eq!(browser.page(ours), "");
    assert_eq!(browser.page("typeof inspector + typeof __sanderlingInspect"), "undefinedundefined");

    // Another page has other nodes.
    browser.view.reload();
    browser.event(&client, "DOM.documentUpdated");
    assert!(browser.try_call("DOM.describeNode", json!({ "nodeId": node })).is_err());
    browser.find("#box");
    drop(client);
    assert!(browser.try_call("DOM.getDocument", json!({})).is_err());
}
