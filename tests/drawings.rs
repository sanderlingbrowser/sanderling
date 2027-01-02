//! Checks drawings that scripts and styles change, as Lottie animations do, and shortened text. All
//! in one test, because a process can have only one Servo.

use std::cell::Cell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, LoadStatus, Preferences, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 400;

/// Four squares. Scripts draw in the first one as lottie-web does, stylesheets change the drawing in
/// the second, and the others are black if the text below them has the right shape.
const PAGE: &str = "<!DOCTYPE html><style>
    body { margin: 0; font: 20px/20px sans-serif }
    .square { position: absolute; width: 100px; height: 100px }
    #second { left: 100px } #third { left: 200px } #fourth { left: 300px }
    #second rect { fill: black; transform-box: fill-box; transform-origin: center }
    #second.small rect { transform: scale(.5) }
    #second.clear rect { opacity: .5 }
    #second.moving rect { animation: move 1s linear forwards }
    @keyframes move { to { transform: translate(100px) } }
    .text { position: absolute; top: 200px; width: 200px; overflow: hidden }
    .clamped { display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2 }
    .cut { white-space: nowrap; text-overflow: ellipsis }
    .balanced { text-wrap: balance; overflow: visible }
    </style><div id=first class=square></div>
    <svg id=second class=square viewBox='0 0 10 10'><rect width=10 height=10 /></svg>
    <div id=third class=square></div><div id=fourth class=square></div>
    <div id=text class=text>Some words that take more than two of the lines in this narrow box, so
    that the rest of them does not show, and at last <span id=last>the end</span></div>
    <div id=title class='text balanced'>A title with one more word than <span id=word>fits</span>
    </div>";

/// Draws a black square. The id has characters like those that React makes, and the attribute
/// `xmlns` is set as an ordinary one, which lottie-web does.
const DRAW: &str = "
    const make = (name, attributes, parent) => {
        const element = document.createElementNS('http://www.w3.org/2000/svg', name);
        for (const key in attributes) element.setAttribute(key, attributes[key]);
        parent.append(element);
        return element;
    };
    const svg = make('svg', { xmlns: 'http://www.w3.org/2000/svg', viewBox: '0 0 20 20',
        width: 100, height: 100 }, first);
    const gradient = make('linearGradient', { id: 'a-\u{ab}r3\u{bb}' }, make('defs', {}, svg));
    window.stop1 = make('stop', { 'stop-color': '#000' }, gradient);
    window.group = make('g', {}, svg);
    window.shape = make('path', { d: 'M0 0H20V20H0Z', fill: 'url(#a-\u{ab}r3\u{bb})' }, group);
";

/// Four black squares with masks: one that is half transparent, a drawing that leaves out the
/// middle, all but that drawing, and one that goes by how light it is.
const MASKS: &str = "
    const image = 'url(\"data:image/svg+xml,<svg xmlns=%27http://www.w3.org/2000/svg%27 '
        + 'viewBox=%270 0 10 10%27><path d=%27M0 0H4V10H0z%27/></svg>\")';
    const half = '#00000080', all = 'linear-gradient(#000, #000)';
    window.masks = [`linear-gradient(${half}, ${half})`, image, `${image} exclude, ${all}`,
        'linear-gradient(#000, #fff) luminance'].map((mask, index) => {
        const square = document.createElement('div');
        square.className = 'square';
        square.style.left = index * 100 + 'px';
        square.style.background = 'black';
        square.style.mask = mask;
        return square;
    });
    document.body.replaceChildren(...masks);
";

/// Four black squares cut to shapes. The middle of the first and the third is outside.
const SHAPES: &str = "
    window.shapes = ['polygon(20% 0, 100% 0, 100% 80%)', 'polygon(0 0, 100% 20%, 0 100%)',
        'path(evenodd, \"M0 0H100V100h-100zM30 30h40v40h-40z\")',
        'shape(from 0 0, hline to 100%, vline by 100%, curve to 0 0 with 0 100%)',
    ].map((shape, index) => {
        const square = document.createElement('div');
        square.className = 'square';
        square.style.left = index * 100 + 'px';
        square.style.background = 'black';
        square.style.clipPath = shape;
        return square;
    });
    document.body.replaceChildren(...shapes);
";

/// Four masks that let half through, with a black canvas in each. The canvases have an opacity, a
/// filter, and a blend mode, which all need a picture of their own. The last one has the mask itself.
/// WebRender used to apply the mask to the canvas as well, and crashed.
const MASKED_PICTURES: &str = "
    window.boxes = ['opacity: .5', 'filter: opacity(.5)', 'mix-blend-mode: multiply', '']
        .map((style, index) => {
        const canvas = document.createElement('canvas');
        canvas.width = canvas.height = 100;
        canvas.getContext('2d').fillRect(0, 0, 100, 100);
        const box = document.createElement('div');
        box.append(canvas);
        const isLast = index == 3;
        canvas.style = isLast ? 'opacity: .5; mask-image: linear-gradient(#00000080, #00000080)' : style;
        if (!isLast) box.style.maskImage = 'linear-gradient(#00000080, #00000080)';
        box.className = 'square';
        box.style.left = index * 100 + 'px';
        return box;
    });
    document.body.replaceChildren(...boxes);
";

/// Shadows in boxes with round corners, all as dark as each other. The colour stops in the middle meet
/// within the pixels that are looked at, which used to be drawn twice.
const SHADOWS: &str = "
    const shadows = [129.9, 130, 130.3, 130.6].map((above, index) => {
        const box = document.createElement('div');
        box.className = 'square';
        box.style = `height: 300.5px; border-radius: 12px; top: -${above}px;
            background: linear-gradient(#0006, #0006 60%, #0006)`;
        box.style.left = index * 100 + 'px';
        return box;
    });
    document.body.replaceChildren(...shadows);
";

/// Text filled with a picture: an "I" in the middle of the square, one beside it, one that lets half
/// through, and one in a line of text.
const FILLED_TEXT: &str = "
    const texts = ['', 'text-align: left', '', ''].map((style, index) => {
        const box = document.createElement('div');
        const text = document.createElement(index == 3 ? 'span' : 'div');
        text.textContent = 'I';
        const color = index == 2 ? '#00000080' : 'black';
        text.style = `background: linear-gradient(${color}, ${color}); background-clip: text;
            color: transparent`;
        // Large backgrounds are drawn in another way.
        if (index == 0) text.style.paddingBottom = '300px';
        box.append(text);
        box.className = 'square';
        box.style = `font: bold 100px/100px sans-serif; text-align: center; ${style}`;
        box.style.left = index * 100 + 'px';
        return box;
    });
    document.body.replaceChildren(...texts);
";

/// Fields with an "I" in the middle: one whose padding leaves no height for the text, one like it with
/// a placeholder, one with enough height, and an empty one.
const FIELDS: &str = "
    const fields = ['value', 'placeholder', 'value', ''].map((attribute, index) => {
        const field = document.createElement('input');
        if (attribute) field.setAttribute(attribute, 'I');
        field.className = 'square';
        field.style = `box-sizing: border-box; border: 0; font: bold 40px/60px sans-serif;
            text-align: center; color: black; background: white;
            padding: ${index == 2 ? 0 : 49}px 0`;
        field.style.left = index * 100 + 'px';
        return field;
    });
    const style = document.createElement('style');
    style.textContent = '::placeholder { color: black; opacity: 1 }';
    document.body.replaceChildren(style, ...fields);
";

/// Borders cannot be drawn with a mask themselves. Here they are in a box that has one, where
/// WebRender finds that `preserve-3d` changes nothing and leaves out pictures.
const MASKED_IN_3D: &str = "
    for (const box of boxes) {
        const scene = document.createElement('div');
        scene.style.transformStyle = 'preserve-3d';
        box.replaceWith(scene);
        scene.append(box);
        box.style.maskImage = 'linear-gradient(#00000080, #00000080)';
        box.innerHTML = '<div style=\"border: 48px dashed black; height: 4px; background: black\"></div>';
    }
";

/// A canvas over the first two squares that may only be drawn on in the first one. A clip is set and
/// removed again, which has to leave the one before in place.
const CANVAS: &str = "
    second.setAttribute('class', 'square');
    const canvas = document.createElement('canvas');
    canvas.width = 200;
    canvas.height = 100;
    canvas.className = 'square';
    canvas.style.width = '200px';
    document.body.append(canvas);
    window.draw = canvas.getContext('2d');
    draw.setTransform(2, 0, 0, 2, 0, 0);
    draw.rect(0, 0, 50, 50);
    draw.clip();
    draw.save();
    draw.beginPath();
    draw.rect(10, 10, 10, 10);
    draw.clip();
    draw.restore();
    draw.fillStyle = 'white';
    draw.fillRect(-50, -50, 200, 200);
";

/// Drawings that a script has copied. The first has the height that goes with its width, the second no
/// longer after its `viewBox` is gone. The other two are parts of a file with several drawings.
const COPIES: &str = "
    const template = document.createElement('template');
    template.innerHTML = '<svg style=\"display: block; width: 100px\" viewBox=\"0 0 20 10\"></svg>';
    const squares = [0, 1, 2, 3].map(index => {
        const square = document.createElement('div');
        square.className = 'square';
        square.style.left = index * 100 + 'px';
        return square;
    });
    document.body.replaceChildren(...squares);
    for (const square of squares.slice(0, 2)) square.append(document.importNode(template.content, true));
    squares[1].firstChild.getBoundingClientRect();
    squares[1].firstChild.removeAttribute('viewBox');
    for (const [index, height] of [[0, 50], [1, 150]]) {
        const isRight = squares[index].firstChild.getBoundingClientRect().height == height;
        squares[index].style.background = isRight ? 'black' : 'white';
    }
    const file = 'data:image/svg+xml,<svg xmlns=%27http://www.w3.org/2000/svg%27>'
        + '<view id=%27white%27 viewBox=%270 0 9 9%27/><view id=%27black%27 viewBox=%270 9 9 9%27/>'
        + '<path fill=%27white%27 d=%27M0 0H9V9H0z%27/><path d=%27M0 9H9V18H0z%27/></svg>';
    squares[2].style.background = `url(\"${file}#white\")`;
    squares[3].style.background = `url(\"${file}#black\")`;
";

/// A corner that is cut off, one that is nearly square, and two boxes with `mask-border`: without the
/// middle, and with a middle that is mostly transparent.
const CORNERS: &str = "
    window.corners = [0, 1, 2, 3].map(index => {
        const box = document.createElement('div');
        box.style = `position: absolute; top: 0; left: ${index * 100}px; width: 100px; height: 100px;
            overflow: hidden; background: #fff`;
        box.innerHTML = `<div style=\"background: #000; ${[
            'width: 200px; height: 200px; border-radius: 100px; corner-shape: bevel; margin: -5px',
            'width: 200px; height: 200px; border-radius: 100px; corner-shape: squircle; margin: 30px',
            'height: 100%; mask-border: linear-gradient(#000, #000) 10 / 20px',
            'height: 100%; mask-border: linear-gradient(#0003, #0003) 10 fill / 20px',
        ][index]}\"></div>`;
        document.body.append(box);
        return box.firstChild;
    });
";

/// Filters in an SVG of the page.
const FILTERS: &str = "
    const filters = document.createElement('div');
    filters.innerHTML = `<svg width=\"0\" height=\"0\" style=\"position: absolute\">
        <filter id=\"half\" color-interpolation-filters=\"sRGB\"><feColorMatrix
            values=\"0 0 0 0 .2  0 0 0 0 .2  0 0 0 0 .2  0 0 0 1 0\"/></filter>
        <filter id=\"away\"><feOffset dx=\"200\"/></filter>
        <filter id=\"merged\" x=\"0\" y=\"0\" width=\"1\" height=\"1\"><feFlood flood-color=\"#fff\" result=\"white\"/>
            <feMerge><feMergeNode in=\"SourceGraphic\"/><feMergeNode in=\"white\"/></feMerge></filter>
        </svg>`;
    document.body.append(filters);
    window.filtered = ['url(#half)', 'url(#away)', 'url(#merged) invert(1)', 'url(#nothing)'].map((filter, index) => {
        const box = document.createElement('div');
        box.style = `position: absolute; top: 0; left: ${index * 100}px; width: 100px; height: 100px;
            overflow: hidden; background: #fff`;
        box.innerHTML = `<div style=\"height: 100%; background: #000; filter: ${filter}\"></div>`;
        document.body.append(box);
        return box.firstChild;
    });
";

/// A color that is not looked at.
const ANY: u8 = 1;

/// A filter with a picture from a file, one with a place that is far away, and one that is too wide.
const ODD_FILTERS: &str = "
    document.querySelector('#away').parentNode.innerHTML += `
        <filter id=\"picture\" x=\"0\" y=\"0\" width=\"1\" height=\"1\"><feImage href=\"PICTURE\"/></filter>
        <filter id=\"far\" filterUnits=\"userSpaceOnUse\" primitiveUnits=\"userSpaceOnUse\"
            x=\"-1e13\" y=\"-1e13\" width=\"2e13\" height=\"2e13\"><feFlood flood-color=\"#f00\" x=\"1e12\"
            y=\"0\" width=\"10\" height=\"10\"/><feMerge><feMergeNode in=\"SourceGraphic\"/></feMerge></filter>
        <filter id=\"far2\" filterUnits=\"userSpaceOnUse\" x=\"-1e13\" y=\"-1e13\" width=\"2e13\" height=\"2e13\">
            <feFlood flood-color=\"#f00\" x=\"1e12\" y=\"0\" width=\"10\" height=\"10\"/></filter>
        <filter id=\"wide\" x=\"-1e30\" width=\"2e30\"><feOffset dx=\"3e38\"/>
            <feGaussianBlur stdDeviation=\"3e38\"/></filter>`;
    ['picture', 'far', 'far2', 'wide'].forEach((id, index) => {
        filtered[index].style.filter = `url(#${id})`;
    });
";

/// Filters with numbers that are far too large, and the styles that use them.
const EXTREME_FILTERS: &[(&str, &str)] = &[
    (
        "filterUnits=\"userSpaceOnUse\" primitiveUnits=\"userSpaceOnUse\" x=\"-1e13\" y=\"0\" width=\"2e13\" height=\"100\">
            <feFlood x=\"1e12\" y=\"0\" width=\"10\" height=\"10\" result=\"a\"/>
            <feMerge><feMergeNode in=\"SourceGraphic\"/><feMergeNode in=\"a\"/></feMerge>",
        "filter: URL",
    ),
    (
        "filterUnits=\"userSpaceOnUse\" primitiveUnits=\"userSpaceOnUse\" x=\"0\" y=\"-1e13\" width=\"100\" height=\"2e13\">
            <feFlood x=\"0\" y=\"1e12\" width=\"10\" height=\"10\" result=\"a\"/>
            <feMerge><feMergeNode in=\"SourceGraphic\"/><feMergeNode in=\"a\"/></feMerge>",
        "filter: URL",
    ),
    ("><feGaussianBlur stdDeviation=\"3e38\"/>", "filter: URL"),
    (
        "filterUnits=\"userSpaceOnUse\" x=\"-1e13\" y=\"-1e13\" width=\"2e13\" height=\"2e13\">
            <feGaussianBlur stdDeviation=\"3e38\"/>",
        "filter: URL",
    ),
    ("><feDropShadow dx=\"3e38\" dy=\"0\" stdDeviation=\"3e38\"/>", "filter: URL"),
    ("><feDropShadow dx=\"3e38\" dy=\"0\" stdDeviation=\"3e38\"/>", "backdrop-filter: URL"),
    ("><feOffset dx=\"1\"/>", "filter: blur(3e38px) drop-shadow(3e38px 0 3e38px red) URL"),
    ("><feMorphology operator=\"dilate\" radius=\"3e38\"/>", "filter: URL"),
];

/// A background that is multiplied with its color, a letter with a very wide outline, the corner of
/// a dashed border with a small radius, and an outline without a color.
const FAULTS: &str = "
    [
        'height: 100%; background: linear-gradient(#808080, #808080) #808080; background-blend-mode: multiply',
        'font: 60px sans-serif; color: #fff; -webkit-text-stroke: 200px #333',
        'width: 200px; height: 200px; margin: 20px; box-sizing: border-box; border: 60px dashed #000; border-radius: 10px',
        'font: 60px sans-serif; color: #fff; -webkit-text-stroke: 200px transparent',
    ].forEach((style, index) => {
        const box = document.createElement('div');
        box.style = `position: absolute; top: 0; left: ${index * 100}px; width: 100px; height: 100px;
            overflow: hidden; background: #fff`;
        box.innerHTML = `<div style=\"${style}\">${index % 2 ? 'H' : ''}</div>`;
        document.body.append(box);
    });
";

/// Four black squares with so much text that another thread draws them, and drawings below them that
/// take long, so that the squares are ready before those.
const LONG_DRAWINGS: &str = "
    document.body.innerHTML = [0, 1, 2, 3].map(index => `<svg class=square viewBox='0 0 10 10'
        style='left: ${index * 100}px'><path d='M0 0H10V10H0Z${`M1 1H2V2H1Z`.repeat(400 + index)}'
        /></svg>`).join('') + [...Array(12).keys()].map(index => `<svg viewBox='0 0 900 600'
        style='position: absolute; top: 200px; width: 900px; height: 600px'><filter id=blur${index}>
        <feGaussianBlur stdDeviation='${20 + index}'/></filter><rect x=100 y=100 width=200
        height=200 fill=teal filter='url(#blur${index})'/></svg>`).join('');
";

/// Makes a square black if `condition` is true.
fn black_if(square: &str, condition: &str) -> String {
    format!("{square}.style.background = {condition} ? 'black' : 'white'")
}

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
    context: Rc<SoftwareRenderingContext>,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.turn();
        }
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    /// The red part of the colour in the middle of each of the four squares.
    fn colors(&self) -> [u8; 4] {
        let size = SIZE as i32;
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(size, size),
        );
        let image = self.context.read_to_image(area).unwrap();
        [50, 150, 250, 350].map(|x| image.get_pixel(x, 50)[0])
    }

    fn check(&self, script: &str, expected: [u8; 4]) {
        self.webview.evaluate_javascript(script, |_| {});
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let colors = self.colors();
            let is_right = colors
                .iter()
                .zip(expected)
                .all(|(color, expected)| expected == ANY || color.abs_diff(expected) <= 2);
            if is_right {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{colors:?} instead of {expected:?} after {script}"
            );
            self.turn();
        }
        // It stays like that.
        for _ in 0..50 {
            self.turn();
        }
        for (color, expected) in self.colors().iter().zip(expected) {
            assert!(expected == ANY || color.abs_diff(expected) <= 2, "{script}");
        }
    }
}

#[test]
fn drawings_and_text_look_right() {
    // The same as in src/browser.rs.
    stylo_static_prefs::set_pref!("layout.css.svg-properties.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.masking.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.corner-shape.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.ellipse-corners.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.filter-urls.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.transform-box.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.text-overflow.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.line-clamp.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.display-webkit-box.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.text-wrap-style.balance.enabled", true);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences::default())
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .build();
    let browser = Browser {
        servo,
        webview,
        page,
        context,
    };
    browser.wait_until("the empty page it starts with", || {
        browser.page.is_loaded.get()
    });
    browser.page.is_loaded.set(false);
    let url = format!("data:text/html,{}", PAGE.replace('#', "%23"));
    browser.webview.load(Url::parse(&url).unwrap());
    browser.wait_until("page load", || browser.page.is_loaded.get());

    browser.check("", [255, 0, 255, 255]);
    browser.check(DRAW, [0, 0, 255, 255]);
    // Again and again, as only the first change of an animation needs a layout.
    for (opacity, color) in [(0.8, 51), (0.6, 102), (0.4, 153)] {
        browser.check(
            &format!("group.setAttribute('opacity', {opacity})"),
            [color, 0, 255, 255],
        );
    }
    browser.check(
        "group.setAttribute('transform', 'translate(11 0)')",
        [255, 0, 255, 255],
    );
    browser.check(
        "group.setAttribute('transform', ''); group.setAttribute('opacity', 1)",
        [0, 0, 255, 255],
    );
    browser.check(
        "stop1.setAttribute('stop-color', '#fff')",
        [255, 0, 255, 255],
    );
    browser.check("shape.setAttribute('fill', '#000')", [0, 0, 255, 255]);
    browser.check("shape.style.display = 'none'", [255, 0, 255, 255]);
    browser.check("shape.style.display = 'block'", [0, 0, 255, 255]);
    // Asking where something is does not draw, and what changed has to show all the same.
    browser.check(
        "shape.setAttribute('fill', '#fff'); shape.getBoundingClientRect()",
        [255, 0, 255, 255],
    );
    browser.check(
        "for (const fill of ['#000', '#fff', '#000']) {
            shape.setAttribute('fill', fill);
            shape.getBoundingClientRect();
        }",
        [0, 0, 255, 255],
    );
    // Also if it is not there when the next frame is drawn, and comes back later.
    browser.check(
        "window.kept = shape.ownerSVGElement; shape.setAttribute('fill', '#fff');
        shape.getBoundingClientRect(); kept.remove(); first.style.background = '#000'",
        [0, 0, 255, 255],
    );
    browser.check(
        "first.append(kept); shape.getBoundingClientRect()",
        [255, 0, 255, 255],
    );
    browser.check(
        "first.style.background = ''; shape.setAttribute('fill', '#000')",
        [0, 0, 255, 255],
    );
    browser.check("shape.remove()", [255, 0, 255, 255]);

    // Half a pixel of the clip path shows in the middle.
    browser.check(
        "const clip = make('clipPath', { id: 'clip' }, svg);
        window.area = make('rect', { width: 10.1, height: 20 }, clip);
        group.setAttribute('clip-path', 'url(#clip)');
        make('rect', { width: 20, height: 20 }, group)",
        [127, 0, 255, 255],
    );
    browser.check("area.setAttribute('width', 10)", [255, 0, 255, 255]);
    browser.check("area.setAttribute('width', 11)", [0, 0, 255, 255]);
    browser.check("group.setAttribute('opacity', .4)", [153, 0, 255, 255]);
    // Drawing this used to end the page's process.
    browser.check(
        "group.replaceChildren(); group.removeAttribute('clip-path');
        make('circle', { r: 1e30, transform: 'matrix(-1 0 0 1 1785714300 3)' }, group)",
        [255, 0, 255, 255],
    );
    browser.check(
        "group.replaceChildren(); make('rect', { width: 20, height: 20 }, group)",
        [153, 0, 255, 255],
    );
    browser.check("group.remove()", [255, 0, 255, 255]);

    browser.check(
        "second.setAttribute('class', 'square clear')",
        [255, 128, 255, 255],
    );
    // The middle stays black when the square shrinks towards it.
    browser.check(
        "second.setAttribute('class', 'square small')",
        [255, 0, 255, 255],
    );
    browser.check(
        "second.setAttribute('class', 'square moving')",
        [255, 255, 255, 255],
    );

    // Drawings keep their aspect ratio in the middle of the box, unless they say otherwise.
    browser.check(
        "second.setAttribute('class', 'square'); second.style.width = '240px'",
        [255, 255, 0, 255],
    );
    browser.check(
        "second.setAttribute('preserveAspectRatio', 'none')",
        [255, 0, 0, 255],
    );
    // They end at the edge of the box, unless the style says otherwise.
    browser.check(
        "second.style.width = ''; second.firstChild.setAttribute('width', 20)",
        [255, 0, 255, 255],
    );
    browser.check("second.style.overflow = 'visible'", [255, 0, 0, 255]);
    browser.check("second.style.overflow = ''", [255, 0, 255, 255]);

    // Clips and clears with a transform, as the canvas version of lottie-web does.
    browser.check(CANVAS, [255, 0, 255, 255]);
    browser.check(
        "draw.fillStyle = 'black'; draw.fillRect(-50, -50, 200, 200)",
        [0, 0, 255, 255],
    );
    browser.check("draw.clearRect(0, 0, 50, 50)", [255, 0, 255, 255]);

    let height = "text.offsetHeight";
    browser.check(
        &black_if("third", &format!("{height} > 60")),
        [255, 0, 0, 255],
    );
    browser.check(
        &format!(
            "text.className = 'text clamped'; {}",
            black_if(
                "fourth",
                &format!("{height} == 40 && text.scrollHeight > 60")
            )
        ),
        [255, 0, 0, 0],
    );
    browser.check(
        &format!(
            "text.className = 'text cut'; {}",
            black_if(
                "third",
                &format!("{height} != 20 || text.scrollWidth < 400")
            )
        ),
        [255, 0, 255, 0],
    );
    // The text is a little too long for one line. Without a balance, only the last word is on the
    // second line, at its start.
    browser.check(
        &format!(
            "title.className = 'text cut'; title.style.width = title.scrollWidth - 5 + 'px';
            title.className = 'text balanced'; {}",
            black_if("third", "title.offsetHeight == 40 && word.offsetLeft > 0")
        ),
        [255, 0, 0, 0],
    );

    browser.check(COPIES, [0, 0, 255, 0]);

    browser.check(MASKS, [127, 255, 0, 127]);
    browser.check(
        "masks[0].style.maskImage = 'linear-gradient(#0003, #0003)';
        masks[1].style.mask = ''; masks[2].style.maskSize = '200% 100%';
        masks[3].style.maskMode = 'alpha'",
        [204, 0, 255, 0],
    );
    // Soft masks are drawn smaller than the box, which must not show. Edges have to stay sharp.
    browser.check(
        "masks.slice(1).forEach(mask => mask.remove());
        masks[0].style.width = masks[0].style.height = '400px';
        masks[0].style.mask = 'radial-gradient(circle 400px at 0 50px, #000 25%, #0000 75%)'",
        [0, 64, 191, 255],
    );
    browser.check(
        "masks[0].style.mask = 'linear-gradient(90deg, #000 152px, #0000 152px)'",
        [0, 0, 255, 255],
    );
    browser.check(SHAPES, [255, 0, 255, 0]);
    // Another shape for one, a mask beside it for another, and a drawing in the third.
    browser.check(
        "shapes[0].style.clipPath = 'polygon(0 20%, 100% 100%, 0 100%, 0 0, 100% 0)';
        shapes[1].style.mask = 'linear-gradient(#0003, #0003)';
        shapes[2].style.clipPath = 'path(\"M0 50A50 50 0 0 1 100 50V60H0z\")';
        shapes[3].style.clipPath = 'polygon(0 0, 40% 0, 40% 100%, 0 100%)'",
        [255, 204, 0, 255],
    );
    browser.check(MASKED_PICTURES, [191, 191, 127, 191]);
    browser.check(MASKED_IN_3D, [127; 4]);
    browser.check(FILLED_TEXT, [0, 255, 127, 0]);
    browser.check(SHADOWS, [153; 4]);
    browser.check(FIELDS, [0, 0, 0, 255]);
    browser.check(CORNERS, [0, 0, 255, 204]);
    browser.check(
        "corners[0].style.cornerShape = 'scoop'; corners[1].style.cornerShape = 'round';
        corners[2].style.maskBorderSlice = '10 fill'; corners[3].style.maskBorderMode = 'luminance'",
        [255, 255, 0, 255],
    );
    browser.check(FILTERS, [51, 255, 0, 0]);
    // A change of a filter, and another one.
    browser.check(
        "document.querySelector('#half feColorMatrix').setAttribute('values',
            '0 0 0 0 .6  0 0 0 0 .6  0 0 0 0 .6  0 0 0 1 0');
        filtered[1].style.filter = 'none'; filtered[3].style.filter = 'url(#away)'",
        [153, 0, 0, 255],
    );
    // Pictures in a filter are not loaded, and above all not from this computer. Places and lengths
    // that are too large for WebRender are cut off.
    let picture = std::env::temp_dir().join(format!("sanderling-filter-{}.svg", std::process::id()));
    std::fs::write(
        &picture,
        "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'><rect width='100' height='100' fill='red'/></svg>",
    )
    .unwrap();
    browser.check(
        &ODD_FILTERS.replace("PICTURE", &picture.display().to_string().replace('\\', "/")),
        [0, 0, 0, 255],
    );
    _ = std::fs::remove_file(picture);
    // It still draws what comes after them.
    for (index, (filter, style)) in EXTREME_FILTERS.iter().enumerate() {
        browser.check(
            &format!(
                "document.querySelector('#away').outerHTML += `<filter id=\"extreme{index}\" {filter}</filter>`;
                filtered[0].style = `height: 100%; background: #000; {}`;
                filtered[2].style.filter = 'invert({})'",
                style.replace("URL", &format!("url(#extreme{index})")),
                index % 2,
            ),
            // The first one is not looked at, as it may be anything.
            [ANY, 0, if index % 2 == 0 { 0 } else { 255 }, 255],
        );
    }
    browser.check("filtered[0].style = 'height: 100%; background: #000'", [0, 0, 255, 255]);
    browser.check(FAULTS, [64, 51, 0, 255]);
    // The painter once got some of these before it knew of their images, and showed nothing then.
    for _ in 0..5 {
        browser.check(LONG_DRAWINGS, [0, 0, 0, 0]);
    }
}
