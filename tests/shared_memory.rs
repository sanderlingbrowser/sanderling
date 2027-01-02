//! Checks who gets shared memory: only a page that has kept other sites out of its process, with
//! `Cross-Origin-Opener-Policy` and `Cross-Origin-Embedder-Policy`, and its own frames, windows and
//! workers. All in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use net_traits::page_policies::SHARES_MEMORY;
use servo::{
    CreateNewWebViewRequest, JSValue, LoadStatus, Preferences, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const ISOLATED: &str = "coop=same-origin&coep=require-corp";

/// What pages and workers have at hand.
const TOOLS: &str = r#"
    // (import "e" "m" (memory 1 4 shared)), and "f" adds 1 to its first number, that many times.
    const MODULE = new Uint8Array([0,97,115,109,1,0,0,0, 1,5,1,96,1,127,0, 2,9,1,1,101,1,109,2,3,1,4, 3,2,1,0,
        7,5,1,1,102,0,0, 10,25,1,23,0,3,64,65,0,65,1,254,30,2,0,26,32,0,65,1,107,34,0,13,0,11,11]);
    const memory = () => new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true });
    const kind = (it) => Object.prototype.toString.call(it).slice(8, -1);
    /// What this global is given.
    const state = () => [crossOriginIsolated, typeof SharedArrayBuffer, kind(memory().buffer)].join(' ');
    /// The next message there, or `error` if it cannot be read.
    const next = (from) => new Promise((resolve) => {
        from.onmessage = (event) => event.data !== 'ready' && resolve(event.data);
        from.onmessageerror = () => resolve('error');
    });
    const thrown = (f) => { try { f(); return 'nothing'; } catch (error) { return error.name; } };
"#;

/// Does what it is told, and answers.
const WORKER: &str = r#"
    onmessage = async ({ data }) => {
        if (data.state) postMessage(state());
        if (data.nested) {
            const worker = new Worker(location);
            worker.onmessage = (event) => postMessage(event.data);
            worker.postMessage(data.nested);
        }
        if (data.module) {
            const { exports } = new WebAssembly.Instance(data.module, { e: { m: data.memory } });
            exports.f(data.times);
            postMessage('done');
        }
        if (data.ints) {
            postMessage('waiting');
            const answer = Atomics.wait(data.ints, 0, 0, data.timeout);
            Atomics.store(data.ints, 1, 7);
            postMessage(answer);
        }
        if (data.later) {
            const { async, value } = Atomics.waitAsync(data.later, 0, 0, data.timeout);
            postMessage('later');
            const answer = await value;
            Atomics.store(data.later, 1, 7);
            postMessage([async, answer].join());
        }
    };
    onmessageerror = () => postMessage('error');
"#;

const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><script>TOOLS
    let said = '';
    const frame = async (address, sandbox) => {
        const frame = document.createElement('iframe');
        if (sandbox) frame.sandbox = sandbox;
        frame.src = address;
        document.body.append(frame);
        await new Promise((resolve) => frame.onload = resolve);
        return frame.contentWindow;
    };
    const asked = (it, what, ...rest) => { const answer = next(it === self ? it : self); it.postMessage(what, ...rest); return answer; };
    // As a frame or a window: says what it is, or changes the memory it gets.
    if (parent !== self || opener) {
        const other = opener ?? parent;
        onmessage = ({ data }) => {
            if (data === 'state') return other.postMessage(state(), '*');
            Atomics.add(new Int32Array(data), 0, 5);
            other.postMessage('added', '*');
        };
        onmessageerror = () => other.postMessage('error', '*');
    }
    document.title = 'ready ' + location.pathname + location.search;
</script><body>"#;

/// Answers according to the address: `coop=` and `coep=` say what the page asks for.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
    while line.trim() != "" {
        line.clear();
        reader.read_line(&mut line)?;
    }
    let url = Url::parse("http://host/").unwrap().join(&path).unwrap();
    let mut headers = String::new();
    for (name, value) in url.query_pairs() {
        match &*name {
            "coop" => headers += &format!("Cross-Origin-Opener-Policy: {value}\r\n"),
            "coep" => headers += &format!("Cross-Origin-Embedder-Policy: {value}\r\n"),
            "corp" => headers += &format!("Cross-Origin-Resource-Policy: {value}\r\n"),
            "csp" => headers += &format!("Content-Security-Policy: {value}\r\n"),
            _ => {}
        }
    }
    let (kind, body) = match url.path() {
        "/worker" => ("text/javascript", format!("{TOOLS}{WORKER}")),
        _ => ("text/html", PAGE.replace("TOOLS", TOOLS)),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[derive(Default)]
struct Page {
    context: RefCell<Option<Rc<dyn RenderingContext>>>,
    windows: RefCell<Vec<WebView>>,
}

impl WebViewDelegate for Page {
    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        let context = self.context.borrow().clone().unwrap();
        let window = request.builder(context).delegate(parent.delegate()).build();
        self.windows.borrow_mut().push(window);
    }
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
    context: Rc<dyn RenderingContext>,
    port: u16,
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

    fn at(&self, host: &str, rest: &str) -> String {
        format!("http://{host}:{}{rest}", self.port)
    }

    fn open(&self, rest: &str) -> WebView {
        let view = WebViewBuilder::new(&self.servo, self.context.clone())
            .delegate(self.page.clone())
            .url(Url::parse(&self.at("127.0.0.1", rest)).unwrap())
            .build();
        self.wait_for(&view, rest);
        view
    }

    fn wait_for(&self, view: &WebView, rest: &str) {
        self.wait_until(rest, || {
            view.load_status() == LoadStatus::Complete
                && view
                    .page_title()
                    .is_some_and(|title| title == format!("ready {rest}"))
        });
    }

    fn run(&self, view: &WebView, script: &str) -> String {
        let answer = Rc::new(RefCell::new(None));
        let result = answer.clone();
        view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
        self.wait_until(script, || answer.borrow().is_some());
        match answer.take().unwrap() {
            Ok(JSValue::String(text)) => text,
            other => format!("{other:?}"),
        }
    }

    /// What an async function with this body returns.
    fn ask(&self, view: &WebView, body: &str) -> String {
        let script = format!(
            "said = ''; (async () => {{ {body} }})().then((it) => said = '=' + it, (error) => said = '!' + error); ''"
        );
        self.run(view, &script);
        self.wait_until(body, || self.run(view, "said") != "");
        let said = self.run(view, "said");
        said.strip_prefix('=').map(str::to_owned).unwrap_or(said)
    }
}

const NONE: &str = "false undefined ArrayBuffer";
const SHARED: &str = "true function SharedArrayBuffer";

/// Set for a run of its own, as a process can have only one Servo: all pages are in the browser's
/// process.
const IN_ONE_PROCESS: &str = "SHARED_MEMORY_IN_ONE_PROCESS";

#[test]
fn only_isolated_pages_share_memory() {
    let in_one_process = std::env::var_os(IN_ONE_PROCESS).is_some();
    if !in_one_process {
        let status = Command::new(std::env::current_exe().unwrap())
            .env(IN_ONE_PROCESS, "1")
            // Some runs set it for all tests.
            .env_remove("SANDERLING_CONTENT_PROGRAM")
            .status()
            .unwrap();
        assert!(status.success(), "with all pages in one process");
        // SAFETY: no other thread is running yet that reads it.
        unsafe {
            std::env::set_var(
                "SANDERLING_CONTENT_PROGRAM",
                env!("CARGO_BIN_EXE_sanderling"),
            );
        }
    }
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
            dom_indexeddb_enabled: true,
            dom_webgl2_enabled: true,
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    *page.context.borrow_mut() = Some(context.clone());
    let browser = Browser {
        servo,
        page,
        context,
        port,
    };

    // Nobody does as long as it is not switched on.
    SHARES_MEMORY.store(false, Ordering::Relaxed);
    let before = browser.open(&format!("/before?{ISOLATED}"));
    assert_eq!(browser.run(&before, "state()"), NONE);
    SHARES_MEMORY.store(true, Ordering::Relaxed);
    // Nor a page that stays with one from before.
    browser.run(&before, &format!("location = '/with?{ISOLATED}'; ''"));
    browser.wait_for(&before, &format!("/with?{ISOLATED}"));
    assert_eq!(browser.run(&before, "state()"), NONE);
    drop(before);

    if in_one_process {
        // Pages of other sites are there too.
        let page = browser.open(&format!("/together?{ISOLATED}"));
        assert_eq!(browser.run(&page, "state()"), NONE);
        return;
    }
    who_gets_it(&browser);
    what_it_is_good_for(&browser);
    what_reads_and_writes_it(&browser);
    where_it_does_not_go(&browser);
    waiting(&browser);
}

fn who_gets_it(browser: &Browser) {
    for rest in [
        "/plain",
        "/one?coop=same-origin",
        "/two?coep=require-corp",
        "/three?coop=same-origin-allow-popups&coep=require-corp",
        "/four?coop=same-origin&coep=wrong",
        // Its origin is nobody else's.
        "/five?coop=same-origin&coep=require-corp&csp=sandbox%20allow-scripts",
    ] {
        let view = browser.open(rest);
        assert_eq!(browser.run(&view, "state()"), NONE, "{rest}");
        // A frame cannot ask for it alone.
        let frame = format!("return asked(await frame('/frame?{ISOLATED}'), 'state', '*');");
        if !rest.contains("sandbox") {
            assert_eq!(browser.ask(&view, &frame), NONE, "{rest}");
            let worker = "const w = new Worker('/worker?coep=require-corp'); w.postMessage({ state: 1 }); return next(w);";
            assert_eq!(browser.ask(&view, worker), NONE, "{rest}");
        }
    }

    for policies in [ISOLATED, "coop=same-origin&coep=credentialless"] {
        let view = browser.open(&format!("/isolated?{policies}"));
        assert_eq!(browser.run(&view, "state()"), SHARED);
        // It has given up `document.domain`.
        let domain = "document.domain = document.domain; return document.domain;";
        assert_eq!(browser.ask(&view, domain), "127.0.0.1");
        let worker = "new Worker('/worker?coep=require-corp')";
        let own =
            "new Worker(URL.createObjectURL(new Blob([await (await fetch('/worker')).text()])))";
        let foreign = "new Worker('data:text/javascript,' + encodeURIComponent(await (await fetch('/worker')).text()))";
        for (worker, order, expected) in [
            (worker, "{ state: 1 }", SHARED),
            (worker, "{ nested: { state: 1 } }", SHARED),
            (own, "{ state: 1 }", SHARED),
            (foreign, "{ state: 1 }", NONE),
        ] {
            let script = format!("const w = {worker}; w.postMessage({order}); return next(w);");
            assert_eq!(browser.ask(&view, &script), expected, "{worker} {order}");
        }
        let other = browser.at("localhost", "/frame?coep=require-corp&corp=cross-origin");
        for (address, sandbox, expected) in [
            ("/frame?coep=require-corp", "", SHARED),
            ("/frame?coep=require-corp", "allow-scripts", NONE),
            (&other, "", NONE),
        ] {
            let script =
                format!("return asked(await frame('{address}', '{sandbox}'), 'state', '*');");
            assert_eq!(browser.ask(&view, &script), expected, "{address} {sandbox}");
        }
        // Its windows that ask for the same, and empty ones, but not the others.
        let window = format!("w = open('/window?{policies}'); await next(self); return 0;");
        browser.run(&view, &format!("(async () => {{ {window} }})(); ''"));
        browser.wait_until("a window", || !browser.page.windows.borrow().is_empty());
        let window = browser.page.windows.borrow_mut().pop().unwrap();
        browser.wait_for(&window, &format!("/window?{policies}"));
        assert_eq!(browser.run(&window, "state()"), SHARED);
        let share = "const m = memory(); const a = await asked(w, m.buffer, '*'); return a + new Int32Array(m.buffer)[0];";
        assert_eq!(browser.ask(&view, share), "added5");

        let empty = "const w = open('about:blank'); return [w.crossOriginIsolated, typeof w.SharedArrayBuffer].join();";
        assert_eq!(browser.ask(&view, empty), "true,function");
        browser.page.windows.borrow_mut().clear();

        // The next page in the tab.
        for (rest, expected) in [
            (format!("/next?{policies}"), SHARED),
            ("/plain".to_owned(), NONE),
            (format!("/again?{policies}"), SHARED),
            ("/one?coop=same-origin".to_owned(), NONE),
        ] {
            browser.run(&view, &format!("location = '{rest}'; ''"));
            browser.wait_for(&view, &rest);
            assert_eq!(browser.run(&view, "state()"), expected, "{rest}");
        }
        // Back to a page that has been kept.
        view.go_back(1);
        let rest = format!("/again?{policies}");
        browser.wait_until("the page before", || {
            view.url().is_some_and(|url| url.as_str().ends_with(&rest))
        });
        browser.wait_until("shared memory", || browser.run(&view, "state()") == SHARED);
    }
}

fn what_it_is_good_for(browser: &Browser) {
    let view = browser.open(&format!("/isolated?{ISOLATED}"));
    // Several threads count together.
    let count = "
        const m = memory(), module = new WebAssembly.Module(MODULE), times = 100000;
        const workers = Array.from({ length: 4 }, () => new Worker('/worker?coep=require-corp'));
        const done = Promise.all(workers.map(next));
        for (const worker of workers) worker.postMessage({ module, memory: m, times });
        return (await done).join() + new Int32Array(m.buffer)[0];";
    assert_eq!(browser.ask(&view, count), "done,done,done,done400000");
    let copy = "
        const it = new SharedArrayBuffer(8), same = structuredClone({ it, ints: new Int32Array(it) });
        same.ints[0] = 3;
        return [kind(same.it), same.it === it, new Int32Array(it)[0]].join();";
    assert_eq!(browser.ask(&view, copy), "SharedArrayBuffer,false,3");
}

/// What programs with threads do with their memory: all of it is in one array, of which they name a
/// part.
fn what_reads_and_writes_it(browser: &Browser) {
    let view = browser.open(&format!("/isolated?{ISOLATED}"));
    let texts = "
        const it = new Uint8Array(new SharedArrayBuffer(16)), result = new TextEncoder().encodeInto('h\u{e9}llo', it.subarray(1, 6));
        const read = (it) => new TextDecoder().decode(it).replaceAll('\\0', '-');
        return [result.read, result.written, read(it.subarray(0, 7)), read(it.buffer).length, thrown(() => new TextDecoder().decode({}))].join();";
    assert_eq!(browser.ask(&view, texts), "4,5,-h\u{e9}ll-,15,TypeError");

    let drawing = "
        const gl = document.createElement('canvas').getContext('webgl2');
        if (!gl) return 'no WebGL';
        const m = memory(), heap = new Uint8Array(m.buffer), floats = new Float32Array(m.buffer), said = [];
        for (let i = 0; i < 64; i++) heap[1000 + i] = i + 1;
        // Buffers, to and fro.
        const from = gl.ARRAY_BUFFER;
        gl.bindBuffer(from, gl.createBuffer());
        gl.bufferData(from, heap.subarray(1000, 1008), gl.STATIC_DRAW);
        gl.bufferSubData(from, 2, heap, 1020, 2);
        gl.getBufferSubData(from, 0, heap, 2001, 8);
        said.push(heap.slice(2000, 2010).join(' '));
        gl.bufferData(from, heap, gl.STATIC_DRAW, 1010, 4);
        said.push(gl.getBufferParameter(from, gl.BUFFER_SIZE), gl.getError());
        gl.bufferData(from, m.buffer, gl.STATIC_DRAW);
        said.push(gl.getBufferParameter(from, gl.BUFFER_SIZE), gl.getError());
        gl.bufferSubData(from, 0, heap, 65530, 7);
        said.push(gl.getError() == gl.INVALID_VALUE, thrown(() => gl.bufferData(from, {}, gl.STATIC_DRAW)));
        gl.bufferData(from, null, gl.STATIC_DRAW);
        said.push(gl.getError() == gl.INVALID_VALUE);
        // Pictures.
        const texture = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, texture);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, heap, 1000);
        gl.texSubImage2D(gl.TEXTURE_2D, 0, 1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, heap, 1040);
        gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
        gl.readPixels(0, 0, 2, 2, gl.RGBA, gl.UNSIGNED_BYTE, heap, 3001);
        said.push(heap.slice(3000, 3018).join(' '), gl.getError());
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, heap, 65530);
        said.push(gl.getError() == gl.INVALID_OPERATION);
        floats.set([1, 0, 1, 1], 100);
        gl.clearBufferfv(gl.COLOR, 0, floats, 100);
        gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, heap.subarray(4000, 4004));
        said.push(heap.slice(4000, 4004).join(' '), gl.getError());
        gl.clearBufferfv(gl.COLOR, 0, floats, 16382);
        said.push(gl.getError() == gl.INVALID_VALUE);
        return said.join();";
    let said = browser.ask(&view, drawing);
    if said != "no WebGL" {
        assert_eq!(
            said,
            "0 1 2 21 22 5 6 7 8 0,4,0,65536,0,true,TypeError,true,\
             0 1 2 3 4 5 6 7 8 9 10 11 12 41 42 43 44 0,0,true,255 0 255 255,0,true"
        );
    }
}

fn where_it_does_not_go(browser: &Browser) {
    let view = browser.open(&format!("/isolated?{ISOLATED}"));
    for script in [
        "history.pushState(it, '')",
        "new BroadcastChannel('a').postMessage(it)",
        "performance.mark('a', { detail: it })",
        "structuredClone(it, { transfer: [it] })",
        "structuredClone(module, { transfer: [module] })",
    ] {
        let script = format!(
            "const it = new SharedArrayBuffer(8), module = new WebAssembly.Module(MODULE); return thrown(() => {script});"
        );
        assert_eq!(browser.ask(&view, &script), "DataCloneError", "{script}");
    }
    // Others may write to it at any time, so what works on bytes in place refuses it.
    for script in [
        "crypto.getRandomValues(new Uint8Array(it))",
        "new ImageData(new Uint8ClampedArray(it), 1, 2)",
        "new Blob([new Uint8Array(it)])",
        "new Response(new Uint8Array(it))",
    ] {
        let script = format!("const it = new SharedArrayBuffer(8); return thrown(() => {script});");
        assert_eq!(browser.ask(&view, &script), "TypeError", "{script}");
    }
    let digest = "return crypto.subtle.digest('SHA-256', new Uint8Array(new SharedArrayBuffer(8))).then(() => 'done', (error) => error.name);";
    assert_eq!(browser.ask(&view, digest), "TypeError");
    let database = "
        const open = indexedDB.open('a');
        open.onupgradeneeded = () => open.result.createObjectStore('b');
        await new Promise((resolve) => open.onsuccess = resolve);
        const store = open.result.transaction('b', 'readwrite').objectStore('b');
        const it = new SharedArrayBuffer(8);
        return [thrown(() => store.put(it, 1)), thrown(() => store.put(1, new Uint8Array(it)))].join();";
    assert_eq!(browser.ask(&view, database), "DataCloneError,DataError");

    // Through a port it gets to workers of the page, in both ways, but not to a shared worker.
    let ports = "
        const it = new SharedArrayBuffer(8), seen = new Int32Array(it), module = new WebAssembly.Module(MODULE);
        const source = `
            const serve = (port) => {
                port.onmessage = ({ data }) => {
                    if (data instanceof WebAssembly.Module) port.postMessage(data);
                    else port.postMessage(Atomics.add(new Int32Array(data), 0, 5));
                };
                port.onmessageerror = () => port.postMessage('error');
            };
            onmessage = ({ ports }) => serve(ports[0]);
            onconnect = onmessage;`;
        const file = URL.createObjectURL(new Blob([source]));
        const ask = (port, what) => new Promise((resolve) => {
            port.onmessage = ({ data }) => resolve(data instanceof WebAssembly.Module ? 'module' : data);
            port.onmessageerror = () => resolve('error here');
            port.postMessage(what);
            setTimeout(() => resolve('nothing'), 5000);
        });
        const { port1, port2 } = new MessageChannel();
        new Worker(file).postMessage(0, [port2]);
        const { port } = new SharedWorker(file);
        const answers = [];
        for (const to of [port1, port]) for (const what of [it, module]) answers.push(await ask(to, what));
        return [...answers, seen[0]].join();";
    assert_eq!(browser.ask(&view, ports), "0,module,error,error,5");
    // In a stream that a shared worker was given, it ends the stream there, and not the worker.
    let stream = "
        const source = `onconnect = ({ ports: [port] }) => port.onmessage = ({ data }) =>
            data.getReader().read().then(() => 'read', (error) => error.name).then((it) => port.postMessage(it));`;
        const { port } = new SharedWorker(URL.createObjectURL(new Blob([source])));
        const answer = new Promise((resolve) => port.onmessage = ({ data }) => resolve(data));
        const module = new WebAssembly.Module(MODULE);
        const stream = new ReadableStream({ start: (it) => it.enqueue(module) });
        port.postMessage(stream, [stream]);
        return answer;";
    assert_eq!(browser.ask(&view, stream), "DataCloneError");

    // A frame of another site is told that it could not be read, whatever process it is in.
    let other = browser.at("localhost", "/frame?coep=require-corp&corp=cross-origin");
    for (address, sandbox) in [(&*other, ""), ("/frame?coep=require-corp", "allow-scripts")] {
        for it in [
            "new SharedArrayBuffer(8)",
            "memory()",
            "new WebAssembly.Module(MODULE)",
        ] {
            let script = format!(
                "const w = await frame('{address}', '{sandbox}'); try {{ return await asked(w, {it}, '*'); }} catch (error) {{ return error.name; }}"
            );
            let said = browser.ask(&view, &script);
            assert!(
                ["error", "DataCloneError"].contains(&&*said),
                "{address} {sandbox} {it}: {said}"
            );
        }
    }
}

fn waiting(browser: &Browser) {
    let view = browser.open(&format!("/isolated?{ISOLATED}"));
    let start = "
        const ints = new Int32Array(new SharedArrayBuffer(8)), worker = new Worker('/worker?coep=require-corp');
        const starts = next(worker);
        worker.postMessage({ ints, timeout: TIMEOUT });
        await starts;";
    let woken = "
        const answer = next(worker);
        while (!Atomics.notify(ints, 0)) await new Promise((resolve) => setTimeout(resolve, 1));
        return [await answer, ints[1]].join();";
    let long = start.replace("TIMEOUT", "Infinity");
    assert_eq!(browser.ask(&view, &format!("{long}{woken}")), "ok,7");
    let short = start.replace("TIMEOUT", "5");
    let over = "return next(worker);";
    assert_eq!(browser.ask(&view, &format!("{short}{over}")), "timed-out");
    // The page itself has the user waiting.
    let page =
        "return thrown(() => Atomics.wait(new Int32Array(new SharedArrayBuffer(8)), 0, 0, 0));";
    assert_eq!(browser.ask(&view, page), "TypeError");
    // One that waits forever can be ended: it does not go on, and nobody waits any longer.
    let ended = "
        await new Promise((resolve) => setTimeout(resolve, 50));
        worker.terminate();
        await new Promise((resolve) => setTimeout(resolve, 200));
        return [Atomics.notify(ints, 0), ints[1]].join();";
    assert_eq!(browser.ask(&view, &format!("{long}{ended}")), "0,0");
    waiting_without_standing_still(browser, &view);
    // So it does not keep the page either.
    browser.ask(&view, &long);
    browser.run(&view, "location = '/plain'; ''");
    browser.wait_for(&view, "/plain");
}

/// `Atomics.waitAsync`, by which programs with threads send each other messages.
fn waiting_without_standing_still(browser: &Browser, view: &WebView) {
    let here = "
        const ints = new Int32Array(new SharedArrayBuffer(16));
        const wait = (at, value, time) => { const it = Atomics.waitAsync(ints, at, value, time); return Promise.resolve(it.value).then((value) => it.async + ' ' + value); };
        const said = [await wait(0, 1), await wait(0, 0, 0), await wait(0, 0, 20)];
        // The first is woken first, and one that is over is not counted.
        const order = [], two = [wait(0, 0).then(() => order.push(1)), wait(0, 0, 100000).then(() => order.push(2)), wait(1, 0)];
        said.push(Atomics.notify(ints, 0, 1));
        await two[0];
        said.push(order.join('+'), Atomics.notify(ints, 0), Atomics.notify(ints, 0));
        await two[1];
        said.push(order.join('+'), Atomics.notify(ints, 1), await two[2]);
        return said.join();";
    assert_eq!(
        browser.ask(view, here),
        "false not-equal,false timed-out,true timed-out,1,1,1,0,1+2,1,true ok"
    );
    let start = "
        const ints = new Int32Array(new SharedArrayBuffer(8)), worker = new Worker('/worker?coep=require-corp');
        const starts = next(worker);
        worker.postMessage({ later: ints, timeout: TIMEOUT });
        await starts;";
    let long = start.replace("TIMEOUT", "Infinity");
    // The worker goes on with other things meanwhile.
    let woken = "
        const state = next(worker);
        worker.postMessage({ state: 1 });
        const said = [await state], answer = next(worker);
        said.push(Atomics.notify(ints, 0), await answer, ints[1]);
        return said.join();";
    assert_eq!(
        browser.ask(view, &format!("{long}{woken}")),
        format!("{SHARED},1,true,ok,7")
    );
    let short = start.replace("TIMEOUT", "5");
    assert_eq!(
        browser.ask(view, &format!("{short}return next(worker);")),
        "true,timed-out"
    );
    // A worker wakes the page, which does not stand still for it.
    let other_way = "
        const ints = new Int32Array(new SharedArrayBuffer(8)), { value } = Atomics.waitAsync(ints, 0, 0);
        const worker = new Worker(URL.createObjectURL(new Blob(['onmessage = ({ data }) => Atomics.notify(data, 0)'])));
        worker.postMessage(ints);
        return value;";
    assert_eq!(browser.ask(view, other_way), "ok");
    // Many at once, of which each is answered.
    let many = "
        const ints = new Int32Array(new SharedArrayBuffer(8)), workers = [];
        const all = Array.from({ length: 2000 }, (_, i) => Atomics.waitAsync(ints, 0, 0, i % 2 ? 1 + i % 40 : undefined).value);
        const code = 'onmessage = ({ data }) => { for (let i = 0; i < 400; i++) Atomics.notify(data, 0, 3); }';
        for (let i = 0; i < 4; i++) (workers[i] = new Worker(URL.createObjectURL(new Blob([code])))).postMessage(ints);
        const said = await Promise.all(all);
        return [said.length, said.every((it) => it === 'ok' || it === 'timed-out'), Atomics.notify(ints, 0)].join();";
    assert_eq!(browser.ask(view, many), "2000,true,0");
    // A worker that is gone does not wait any longer, and nothing is sent to it.
    let ended = "
        worker.terminate();
        await new Promise((resolve) => setTimeout(resolve, 200));
        return [Atomics.notify(ints, 0), ints[1]].join();";
    assert_eq!(browser.ask(view, &format!("{long}{ended}")), "0,0");
    let ended = ended.replace("200", "300");
    let soon = start.replace("TIMEOUT", "250");
    assert_eq!(browser.ask(view, &format!("{soon}{ended}")), "0,0");
}
