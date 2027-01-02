# Networking, cookies and storage

The parts that talk to servers and to the disk. They decide who sees which data, so most of what we changed in Servo here is about rules and not about speed. Speed has [its own page](Page-Loading.md).

## Connections

HTTP/1 and HTTP/2 come from hyper, TLS from rustls. Encryption itself is [Graviola](https://github.com/ctz/graviola), Rust with assembly that was proven correct, or RustCrypto on processors that Graviola doesn't support. [Why](One-Hundred-Percent-Rust.md) is told elsewhere. Neither the combination nor our glue between them has been audited.

There is no HTTP/3.

### Files that were cut off

If a connection breaks in the middle of a script, what has arrived so far isn't the script. Servo stored it as complete, and the site stayed broken until the cache was emptied. An answer now counts as whole only if its length or its end was confirmed by the protocol.

### The local network

A page on the internet has no business with your router. Browsers are only beginning to enforce that. Pages from public addresses can't reach private ones here. Checking the address in the URL isn't enough, since anyone can point a name at `192.168.1.1`, or at a public address for the first request and a private one for the second. So the check comes *after* the name was looked up, for the very address that is about to be connected to ([local_network.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/local_network.rs)).

### Proxies

The system's proxy settings are followed on all systems, with exceptions, `ALL_PROXY` and SOCKS5, while they change. Proxy scripts (PAC) are JavaScript from the network, and run in a hidden, locked-in page like any other. Sign-in methods of Windows company networks (NTLM, Kerberos) are missing.

This came late, in preview.14. No test had shown that it was missing, since no test machine had a proxy.

### Reading and deciding are apart

Since preview.27, a locked-in process does the encryption, HTTP and unpacking, and the browser keeps the decisions. [Why the cut is there](Processes-and-Sandbox.md#helpers-that-know-one-thing).

## Cookies

The rules follow Chromium, in detail, because sign-ins depend on the detail.

- **A cookie without `SameSite`** counts as `Lax`, with an exception for the first two minutes that some payment pages rely on. Servo had ignored `SameSite` altogether.
- **`Partitioned`** cookies are kept for each site around them.
- **180 cookies for each site.** That is Chromium's number too. When there are more, old ones go.
- **Cookies of others.** Cookies with `SameSite=None` are allowed in frames of other sites, as in Chrome. Blocking them would be better for privacy and breaks sign-ins. The ad blocker stops the known trackers, which is a compromise.
- **Cookies without an end** go when you close the browser, unless you have it restore your tabs.

To apply this, a request has to know where it comes from: the address in the tab, whether it is in a frame of another site, and whether there is anyone in between. The page's process states it, and [the gateway checks it](Processes-and-Sandbox.md#the-guard-at-the-door).

A page's `document.cookie` has to wait for the browser. The answer is remembered for the rest of a task, because [some pages ask 174 times](Processes-and-Sandbox.md#what-it-costs).

## Asking not to be sold

Since preview.30, Sanderling sends [Global Privacy Control](https://globalprivacycontrol.org/) from the start: `Sec-GPC: 1` with each request, and `navigator.globalPrivacyControl` for scripts. It blocks nothing. It is a wish, which companies have to respect under some laws, as in California, and can ignore elsewhere. The settings can turn it off.

One header and one boolean are simple. The interesting question is what happens when you move the switch while pages are open. If each request looked at the current setting, a page's scripts would say one thing and its requests another. So [the answer is settled for each page](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net-traits/page_policies.rs) before it can load and stays until it is gone. A frame takes the answer of the page around it. A service worker goes by the setting when it starts, so those that have nothing to do are ended when you move the switch.

## Storage

### One database

Cookies, history, `localStorage`, IndexedDB and the network cache were SQLite files in Servo. SQLite is excellent, and written in C. We moved to [redb](https://github.com/cberner/redb), a key-value store in Rust, for all of them. What had been a query became a key with the right order of its parts. For history that made things simpler. [One Hundred Percent Rust](One-Hundred-Percent-Rust.md) tells what we considered and what we lost.

Things that matter when you touch this:

- **Waiting for the disk.** redb makes sure of each commit, which means an `fsync`. That can take tens of milliseconds. Writes are therefore collected, for 200 ms and at most 2 s ([store/](https://github.com/sanderlingbrowser/sanderling/tree/main/store)), except where a page was promised that something is safe.
- **Files grow.** Space inside is reused, but the file shrinks only when it is compacted, which is done if that wins 64 MB or more.
- **Several programs.** An open database belongs to one process. A second start of the browser therefore hands its link over to the first.
- **Old files** of versions before preview.9 are converted at the first start and kept for 14 days, so that one can go back.

### IndexedDB

One transaction of a page is one transaction of redb, which gives the guarantees for free. The keys of IndexedDB have an order of their own (numbers before dates before text before arrays), so they are encoded such that comparing bytes gives that order.

Cursors were the interesting part. The simple way is to read the whole range and hand it out, which is what many pages with a hundred thousand records can't afford. Ours reads one record at a time, as the page asks for it.

Known gaps are in [engine/README.md](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md).

### Encrypted on disk

Whoever has your cookies is signed in as you. Since preview.27, cookies, history, open tabs, cached files and what sites and extensions store are encrypted, with a key that the system looks after ([vault/](https://github.com/sanderlingbrowser/sanderling/blob/main/vault/README.md)). Settings, bookmarks and the names of folders aren't.

Most of the work was in the questions around it.

**Against whom?** Somebody who gets the files: from a stolen disk, a backup, a synchronized folder. *Not* against a program that you run yourself. On Windows and Linux it can ask the system for the key exactly as we do. No browser can change that alone, and we say so in the settings.

**What if there is no place for a key?** Windows always has one, and a Mac has the keychain. A Linux desktop has a keyring, or doesn't. We could put the key in a file beside the data, and every checklist would be satisfied. It would only look like protection. So without a keyring nothing is encrypted, and the settings page tells you.

**Which way of encrypting?** Small files get AES-256-GCM, which also notices changes. Databases are different, as they are written in the middle, page by page. A checksum for each page needs a place of its own, and then a power cut can leave the page new and its checksum old, and the page is lost. We chose what disks use, AES-256 in XTS mode. A file stays as long as it is, and a power cut does no more harm than before. The price is that XTS doesn't notice when somebody changes a file. The change shows only as 16 bytes of nonsense ([pages.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/vault/src/pages.rs)).

**How does one go back?** An update that doesn't start is [taken back](Build-and-Releases.md#updates), and the older version has to be able to read the files. So one version must learn to *read* the new form before any version may *write* it. Each version that can read encrypted files notes itself, and encryption begins once all that are installed have done so ([sealing.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/sealing.rs)). On Windows, preview.27 learned to read and preview.28 writes. A fresh installation has nothing to go back to and encrypts from the start.

### Service workers

A service worker is a script of a site that stands between its pages and the network. It can answer from a cache, so an app opens without a connection. We have had them since preview.28.

They are a strange thing for a browser with a process for each site. A script from a stranger decides about requests, outlives its page, and is started by the browser. Our division follows [the usual principle](Processes-and-Sandbox.md#the-guard-at-the-door):

- **The browser has the registrations** and decides about every state ([service_workers.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-constellation/service_workers.rs)). It also loads and stores the scripts. A page's process only runs them. It can't supply their text, and can't say what a worker controls.
- **A worker runs as a thread** in a process that already has a page of the same site. It hears and says no more than that page could.
- **Its answers are checked again** by [the network code](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/service_workers.rs), as if they came from a server.
- **Answers that a page may not read** stay in the browser. The page's process gets a random number for each, and can put that into a cache or hand it to a page without ever seeing the contents.

**A broken worker must not lock a site away.** That is the fear of everyone who has shipped one: a fault in the script, and the site never opens again, not even to fetch the repair. So a worker that throws, hangs, or doesn't answer a page within 25 seconds is left out, and the request goes to the network.

Sync in the background isn't there.

### Messages from sites

Since preview.32, sites can show notifications, and reach their service worker while none of their pages is open. Sending is standardized, but between the sender and the browser there has to be a server that always knows where the browser is. Large browsers have their own. We had to choose between using somebody else's and running one.

We run one, a small program in Rust at Cloudflare ([push-relay/](https://github.com/sanderlingbrowser/sanderling/blob/main/push-relay/README.md)). What it may know was the whole design:

- **It can't read the messages.** The site encrypts them, and only the browser has the key. That part is the standard's.
- **There is no account.** A browser makes up a secret, and the name of its mailbox is the hash of it.
- **Two sites can't see that they have the same user.** The address that a site gets is encrypted, so those of two sites for one browser have nothing in common.
- **No site, no connection.** The browser only connects while some site has a subscription. Private windows have none.
- **What it does see** is the network address while the browser is connected, and when messages come for a random name. We keep no log of it. Cloudflare sees requests, as with any server there.

A message that the browser doesn't confirm within ten seconds is kept for up to seven days. They only arrive while Sanderling runs, as nothing of ours stays in the background after you close it.

**A site mustn't work unseen.** If one gets a message and shows nothing, while no page of it is in front, the browser shows a plain notification in its place. So nobody can wake a worker all day without the user finding out who it is ([push.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/push.rs)).

### Private windows

A private window is a process of its own that isn't told where the profile is. We preferred that to a flag that each feature has to check: whoever forgets to think of private windows in new code gets an error, and not a trace on the disk. All storage is in memory there.

## Signing in

Sign-in windows ("Continue with …") need a surprising number of things to be exactly right at the same time: the window has to open from a click, know who opened it, send a message back, have its cookies, and close itself. Each of these has a rule that restricts it.

### Passkeys

On Windows, the system asks for passkeys, in a window of its own. Linux has nothing like that, and on a Mac the system's own keychain is only open to browsers that Apple has approved. So since preview.32 we [do it ourselves](https://github.com/sanderlingbrowser/sanderling/blob/main/authenticator/README.md) on these two: about 5,000 lines of Rust that speak to security keys on USB, to phones, and to a store on this computer.

**A phone** is the strangest part. The screen shows a secret as a QR code. The phone reads it, connects to a server of its maker, and says over Bluetooth, encrypted with the secret, where that is. Then both talk through the server, which can't read any of it. Why Bluetooth? Because it proves that the phone is near. Somebody who sends you a code from far away gets nothing, even if you scan it.

**On this computer** the passkeys are in an encrypted file. A Mac asks for a finger or the password before one is used. Linux has no such service that all desktops share, so there is a PIN, and after eight wrong ones in a row the passkeys no longer work. Without a keyring there is no safe place for the file's key, and then sites hear that this computer can't keep any. The README says what this doesn't protect from: a program that runs as the same user.

The tests go through whole rounds with keys and phones that are simulated. Reports from people with real ones are very welcome.

## What a site may do

The camera, the microphone, your location and notifications are decided in one place since preview.32 ([permissions.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/permissions.rs)). A button at the left end of the address bar shows it for the site, and the settings have a list of all sites.

- **The engine keeps nothing.** It asks the browser each time, so a permission that is taken back is gone at once.
- **What you allow for good counts only for the site itself**, and not for its frames in other sites. Any other site could have it in a frame that nobody sees. What you block is blocked everywhere.
- **Notifications can only be asked for after a click or a key.** A site that asks on arrival is asking before you know it.
- **The location comes from the system**, and only while an allowed page waits for it. Many browsers ask a service on the internet, which then knows where everyone is. We have none, and so a computer whose system doesn't know its place can't tell it.

## What is left

- **HTTP/3.**
- **Encryption on Linux without a keyring**, if there is an honest way.
- **A password manager**, and passkeys from iCloud Keychain.
- **Sync in the background**, which wakes a service worker once there is a connection again.
- **Quotas** for how much a site may store.
