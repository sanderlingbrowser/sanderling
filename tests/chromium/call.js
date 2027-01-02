// Opens a page in Chromium until the input ends. What the page says goes to the output.
const { chromium } = require("playwright");

// Chromium never finds an address if an offer makes it take its own back before it knows the
// networks. Two Chromiums do not reach each other then either.
const learn = async () => {
    const connection = window.first = new RTCPeerConnection();
    connection.createDataChannel("");
    const found = new Promise(done => connection.onicecandidate = done);
    await connection.setLocalDescription();
    await found;
};

(async () => {
    const browser = await chromium.launch({
        args: [
            "--autoplay-policy=no-user-gesture-required",
            // Nobody answers multicast in most test machines, and then its names lead nowhere.
            "--disable-features=WebRtcHideLocalIpsWithMdns",
        ],
    });
    const page = await browser.newPage();
    page.on("console", message => console.error("chromium:", message.text()));
    page.on("pageerror", error => console.error("chromium:", String(error)));
    await page.goto(process.argv[2]);
    await page.evaluate(learn);
    await page.click("#begin");
    process.stdin.resume();
    process.stdin.on("end", () => browser.close());
})();
