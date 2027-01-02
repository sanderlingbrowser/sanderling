//! Checks what pages can do with passkeys. The test plays the part of the device.
//! All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling_passkeys::{Answer, AnswerKind, Device, Kind, Need, Refusal};
use servo::{
    JSValue, LoadStatus, PasskeyRequest, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use tungstenite::accept_hdr;
use tungstenite::handshake::server::{Request, Response};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// `create` and `use` give a promise. `outcome` runs one of them, and says how it went.
const SCRIPT: &str = "
    const bytes = (...numbers) => new Uint8Array(numbers);
    const create = (more, options) => navigator.credentials.create({ ...options, publicKey: {
        rp: { name: 'Shop' }, user: { id: bytes(9), name: 'ann', displayName: 'Ann' },
        challenge: bytes(1, 2, 3), pubKeyCredParams: [{ type: 'public-key', alg: -7 }], ...more } });
    const use = (more, options) => navigator.credentials.get({ ...options, publicKey: {
        challenge: bytes(1, 2, 3), ...more } });
    const outcome = promise => {
        window.result = 'waiting';
        promise.then(made => { window.made = made; result = 'done' },
            error => result = error.name ?? String(error));
    };";

/// Every address has the same page. `/frame/ADDRESS` shows that in a frame.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut line = String::new();
    while line != "\r\n" {
        line.clear();
        reader.read_line(&mut line)?;
    }
    let path = first.split(' ').nth(1).unwrap_or_default();
    let mut page = format!("<!DOCTYPE html><script>{SCRIPT}</script>");
    if let Some(address) = path.strip_prefix("/frame/") {
        page += &format!("<iframe src='{address}' allow='publickey-credentials-get *'></iframe>");
    } else if path == "/asks" {
        page += "<script>use().catch(error => parent.postMessage(error.name, '*'))</script>";
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

/// The device. It answers when the test says so.
#[derive(Default)]
struct Key {
    asked: RefCell<Option<PasskeyRequest>>,
    cancelled: Cell<u32>,
}

impl WebViewDelegate for Key {
    fn request_passkey(&self, _: WebView, request: PasskeyRequest) {
        *self.asked.borrow_mut() = Some(request);
    }

    fn cancel_passkey(&self, _: WebView) {
        self.cancelled.set(self.cancelled.get() + 1);
    }
}

struct Browser {
    servo: Servo,
    key: Rc<Key>,
    view: WebView,
}

impl Browser {
    fn wait_until(&self, what: &str, is_done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(Instant::now() < deadline, "waiting for {what}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn go(&self, address: &str) {
        self.view.load(Url::parse(address).unwrap());
        self.wait_for_page(address);
    }

    fn wait_for_page(&self, address: &str) {
        // The view has the new address before the page before it is gone, which has long been complete.
        let there = Rc::new(Cell::new(false));
        self.wait_until(address, || {
            let answer = there.clone();
            let expected = format!("complete {address}");
            self.view.evaluate_javascript(
                "document.readyState + ' ' + document.URL",
                move |value| {
                    if value == Ok(JSValue::String(expected)) {
                        answer.set(true);
                    }
                },
            );
            there.get() && self.view.load_status() == LoadStatus::Complete
        });
    }

    fn run(&self, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let setter = result.clone();
        self.view
            .evaluate_javascript(script, move |value| *setter.borrow_mut() = Some(value));
        self.wait_until(script, || result.borrow().is_some());
        result.take().unwrap().unwrap()
    }

    fn text(&self, script: &str) -> String {
        match self.run(script) {
            JSValue::String(text) => text,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn wait_for(&self, script: &str, text: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let value = self.text(script);
            if value == text {
                return;
            }
            assert!(Instant::now() < deadline, "{script}: {value}, not {text}");
        }
    }

    /// What reaches the device when the page runs this.
    fn asked(&self, script: &str) -> PasskeyRequest {
        self.run(&format!("outcome({script}); undefined"));
        self.wait_until(script, || self.key.asked.borrow().is_some());
        self.key.asked.take().unwrap()
    }

    /// For what must not reach the device.
    fn fails(&self, script: &str, error: &str) {
        self.run(&format!("outcome({script}); undefined"));
        self.wait_for("result", error);
        assert!(self.key.asked.borrow().is_none(), "{script}");
    }
}

/// A P-256 key whose numbers are all 7.
fn new_key() -> Vec<u8> {
    let mut data = vec![0; 37];
    data[32] = 0x45;
    data.extend([0; 16]);
    data.extend([0, 2, 5, 6]);
    data.extend([0xA5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 32]);
    data.extend([7; 32]);
    data.extend([0x22, 0x58, 32]);
    data.extend([7; 32]);
    data
}

#[test]
fn passkeys() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let shop = format!("http://localhost:{port}");
    thread::spawn(move || {
        for stream in listener.incoming() {
            thread::spawn(move || answer(stream.unwrap()));
        }
    });
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            // In the browser, only where the system has passkeys.
            dom_credential_management_enabled: true,
            ..Preferences::default()
        })
        .build();
    let key = Rc::new(Key::default());
    let view = WebViewBuilder::new(&servo, context)
        .delegate(key.clone())
        .url(Url::parse(&format!("{shop}/start")).unwrap())
        .build();
    view.set_focused(true);
    let browser = Browser { servo, key, view };
    browser.wait_for_page(&format!("{shop}/start"));
    browser.wait_for("String(document.hasFocus())", "true");

    // What sites look for. There are no passwords, so there is nothing about them.
    browser.run(
        "Promise.all([PublicKeyCredential.isConditionalMediationAvailable(), \
            PublicKeyCredential.getClientCapabilities()]) \
            .then(([a, b]) => window.can = [a, b.conditionalGet, b.hybridTransport].join()); \
            undefined",
    );
    browser.wait_for("String(window.can)", "false,false,true");
    assert_eq!(browser.text("typeof PasswordCredential"), "undefined");

    // A new one.
    let request = browser.asked(
        "create({ extensions: { credProps: true }, attestation: 'direct', timeout: 60000, \
            excludeCredentials: [{ type: 'public-key', id: bytes(4), transports: ['usb'] }], \
            authenticatorSelection: { residentKey: 'required', userVerification: 'required', \
                authenticatorAttachment: 'platform' } })",
    );
    let question = request.request();
    assert_eq!(question.site, "localhost");
    assert_eq!(question.challenge, [1, 2, 3]);
    assert_eq!(question.timeout, 60_000);
    assert_eq!(question.verification, Need::Required);
    assert_eq!(request.origin(), shop);
    let Kind::Create(create) = &question.kind else {
        panic!("{question:?}");
    };
    assert_eq!((&*create.site_name, &*create.user_name), ("Shop", "ann"));
    assert_eq!(
        (&*create.user_id, &*create.algorithms),
        (&[9][..], &[-7][..])
    );
    assert_eq!(
        (create.device, create.discoverable),
        (Device::Own, Need::Required)
    );
    assert_eq!(create.excluded[0].id, [4]);
    assert_eq!(create.excluded[0].transports, ["usb"]);
    let client_data = question.client_data(request.origin());
    request.answer(Ok(Answer {
        id: vec![5, 6],
        client_data,
        authenticator_data: new_key(),
        is_own_device: Some(true),
        kind: AnswerKind::Created {
            attestation: vec![0xA0],
            transports: vec!["internal".to_owned()],
            is_discoverable: Some(true),
        },
    }));
    browser.wait_for("result", "done");
    assert_eq!(
        browser.text(
            "const response = made.response; [made instanceof PublicKeyCredential, made.type, \
                made.id, new Uint8Array(made.rawId), made.rawId === made.rawId, \
                made.authenticatorAttachment, made.getClientExtensionResults().credProps.rk, \
                response instanceof AuthenticatorAttestationResponse, response.getTransports(), \
                response.getPublicKeyAlgorithm(), response.getPublicKey().byteLength, \
                response.getAuthenticatorData().byteLength, \
                JSON.parse(new TextDecoder().decode(response.clientDataJSON)).origin].join()"
        ),
        format!("true,public-key,BQY,5,6,true,platform,true,true,internal,-7,91,134,{shop}")
    );
    assert_eq!(
        browser.text(
            "const json = JSON.parse(JSON.stringify(made)); [json.id, json.response.attestationObject, \
                json.response.transports, json.clientExtensionResults.credProps.rk].join()"
        ),
        "BQY,oA,internal,true"
    );

    // Signing in, from what a server sends as text.
    let request = browser.asked(
        "navigator.credentials.get({ publicKey: PublicKeyCredential.parseRequestOptionsFromJSON({ \
            challenge: 'AQID', rpId: 'localhost', userVerification: 'discouraged', \
            allowCredentials: [{ type: 'public-key', id: 'BQY' }] }) })",
    );
    let question = request.request();
    assert_eq!(question.challenge, [1, 2, 3]);
    assert_eq!(question.verification, Need::Discouraged);
    let Kind::Use { allowed, .. } = &question.kind else {
        panic!("{question:?}");
    };
    assert_eq!(allowed[0].id, [5, 6]);
    request.answer(Ok(Answer {
        id: vec![5, 6],
        client_data: b"{}".to_vec(),
        authenticator_data: vec![0; 37],
        is_own_device: None,
        kind: AnswerKind::Used {
            signature: vec![1],
            user_id: Some(vec![9]),
            is_for_app_id: false,
        },
    }));
    browser.wait_for("result", "done");
    assert_eq!(
        browser.text(
            "[made.response instanceof AuthenticatorAssertionResponse, \
                new Uint8Array(made.response.signature), new Uint8Array(made.response.userHandle), \
                made.authenticatorAttachment, made.toJSON().response.userHandle].join()"
        ),
        "true,1,9,,CQ"
    );

    // The same for making one.
    let request = browser.asked(
        "navigator.credentials.create({ publicKey: PublicKeyCredential.parseCreationOptionsFromJSON({ \
            rp: { name: 'Shop' }, user: { id: 'CQ', name: 'ann', displayName: 'Ann' }, \
            challenge: 'AQID', pubKeyCredParams: [] }) })",
    );
    let Kind::Create(create) = &request.request().kind else {
        panic!("{:?}", request.request());
    };
    assert_eq!(
        (&*create.user_id, &*create.algorithms),
        (&[9][..], &[-7, -257][..])
    );

    // The ways in which it can go wrong. Nobody answers this one.
    drop(request);
    browser.wait_for("result", "NotAllowedError");
    browser.asked("create()").answer(Err(Refusal::InvalidState));
    browser.wait_for("result", "InvalidStateError");

    // The page gives up, before and after it has asked.
    browser.fails("use({}, { signal: AbortSignal.abort('late') })", "late");
    browser.fails("create({}, { signal: AbortSignal.abort() })", "AbortError");
    let before = browser.key.cancelled.get();
    let request =
        browser.asked("use({}, { signal: (window.stopper = new AbortController()).signal })");
    browser.run("stopper.abort(); undefined");
    browser.wait_for("result", "AbortError");
    browser.wait_until("the device to hear of it", || {
        browser.key.cancelled.get() > before
    });
    drop(request);
    // One that is over stays as it is.
    browser
        .asked("use({}, { signal: (window.stopper = new AbortController()).signal })")
        .answer(Err(Refusal::NotAllowed));
    browser.wait_for("result", "NotAllowedError");
    let before = browser.key.cancelled.get();
    assert_eq!(browser.text("stopper.abort(); result"), "NotAllowedError");
    assert_eq!(browser.key.cancelled.get(), before);

    // What sites must not do.
    browser.fails("use({ rpId: 'example.com' })", "SecurityError");
    browser.fails("create({ rp: { name: '', id: 'host' } })", "SecurityError");
    browser.fails(
        "create({ user: { id: bytes(), name: '', displayName: '' } })",
        "TypeError",
    );
    browser.fails(
        "create({ pubKeyCredParams: [{ type: 'other', alg: -7 }] })",
        "NotSupportedError",
    );
    browser.fails("use({}, { mediation: 'conditional' })", "NotSupportedError");
    browser.fails(
        "use({ extensions: { appid: 'https://example.com' } })",
        "SecurityError",
    );

    // Nothing is known about the site of a number.
    browser.go(&format!("http://127.0.0.1:{port}/number"));
    browser.fails("use()", "SecurityError");
    // A page of another site in a frame cannot ask. The person would not see who does.
    browser.go(&format!("http://127.0.0.1:{port}/frame/{shop}/quiet"));
    browser.wait_for("String(frames.length)", "1");
    browser.run(&format!(
        "onmessage = event => window.said = event.data; \
            frames[0].focus(); document.querySelector('iframe').src = '{shop}/asks'; undefined"
    ));
    browser.wait_for("String(window.said)", "NotAllowedError");
    assert!(browser.key.asked.borrow().is_none());

    // Nor a page in the background.
    browser.go(&format!("{shop}/back"));
    browser.view.set_focused(false);
    browser.wait_for("String(document.hasFocus())", "false");
    browser.fails("use()", "NotAllowedError");

    // A page there has a cookie, and its own connections carry it.
    browser.go(&format!("http://127.0.0.1:{port}/cookie"));
    browser.run("document.cookie = 'who=me'; undefined");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let mut has_cookie = false;
        let (stream, _) = listener.accept().unwrap();
        let _ = accept_hdr(stream, |asked: &Request, answer: Response| {
            has_cookie = asked.headers().contains_key("Cookie");
            Ok(answer)
        });
        has_cookie
    });
    browser.run(&format!("new WebSocket('ws://{address}/'); undefined"));
    browser.wait_until("the page's connection", || server.is_finished());
    assert!(server.join().unwrap());

    // The browser's own way to the server of a phone, which speaks the right protocol or not.
    for (spoken, is_right) in [("fido.cable", true), ("other", false)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("ws://{}/cable/connect/1", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let Ok(mut socket) = accept_hdr(stream, |asked: &Request, mut answer: Response| {
                // Nobody there learns who is asking.
                assert!(asked.headers().get("Cookie").is_none());
                let protocol = spoken.parse().unwrap();
                answer
                    .headers_mut()
                    .insert("Sec-WebSocket-Protocol", protocol);
                Ok(answer)
            }) else {
                return 0;
            };
            let mut count = 0;
            while let Ok(message) = socket.read() {
                if message.is_binary() {
                    count += 1;
                    socket.send(message).unwrap();
                }
            }
            count
        });
        let socket = browser.servo.network_manager().downloader().connect(
            Url::parse(&address).unwrap(),
            "fido.cable",
            TIMEOUT,
        );
        assert_eq!(socket.is_some(), is_right);
        if let Some(socket) = socket {
            assert_eq!(socket.receive(Duration::from_millis(20)).unwrap(), None);
            for message in [vec![1, 2, 3], vec![4; 5000]] {
                socket.send(message.clone()).unwrap();
                assert_eq!(socket.receive(TIMEOUT).unwrap(), Some(message));
            }
        }
        // Dropping it has closed the connection.
        assert_eq!(server.join().unwrap(), if is_right { 2 } else { 0 });
    }
}
