# Large models with the user's own key

Sanderling works without any online model. People who want better results can add an API key of their
own, and then a feature may ask a large model at Anthropic or OpenAI. Nothing here runs without a key.

## What is sent, and when

- Only after a click or a key in one of the browser's own windows, for a feature that the user has
  agreed to. Each one (`Feature`) says what it sends before it is used for the first time.
- To the company that the key is from, and to no other server (`Provider::host`): the key, our instructions for the feature, what the user has typed for
  it in the browser's own window, and text that they have selected on a page. That text is marked as
  somebody else's (`page_text`), and the window shows all of it before it is sent. No address, no history, nothing that names the user.
- With a key from both, the chosen model says which one is asked. What was agreed to for one does not
  count for the other.
- OpenAI is told not to keep the questions (`store`). Both may keep them for 30 days or longer to look
  for abuse.
- Never from private windows, and never because a page, an extension or an agent wants it. Each
  request says who asks (`Ask::by`, `Ask::is_private`), and `Account::ask` refuses the others.

## Where the key is

- In one file in the profile, encrypted by `vault/` with a key that the system keeps. Where the system
  cannot do that, no key can be added. It is never written in any other way.
- In memory while a request is made. Our copies are wiped. The libraries for HTTP and TLS have buffers
  of their own, which are freed but not wiped.
- In no log, report, export or answer to a page. `Key` has no text form for printing, and `View`, which
  the settings show, has only its last four characters.

## How it travels

`engine/servo-net/own_client.rs` opens a connection for each request in the browser's own process:
HTTPS, the system's certificates without exceptions, no cookies, no cache, no redirects. The system's
proxy is used as a tunnel, which cannot read anything. If an extension has chosen a proxy, or
certificates are not checked, nothing is sent.

## Pictures

Only OpenAI draws, whichever model is chosen for text, and only for features that ask for pictures
(`Feature::draws`). The answer is a file that others have made: this crate only looks at its size and
its first bytes. It may be decoded in a locked-in process alone, never in the browser's own.

## What it can cost

- The user sets a limit for the month ($5 at first). Before sending, the highest possible cost is added
  to the sum on disk, and replaced by the real one when the answer is there. What was canceled stays at
  the highest, as we do not hear what it cost.
- One request at a time, and six a minute.
- These are our own sums. The limit that holds in any case is the one in the account at
  Anthropic or OpenAI. Both have one sum here.

## Answers

They are text that others have made. Text on a page can steer them, although the model is told not to
follow it. So a feature parses them strictly, with limits, and never uses an address, HTML, CSS or code
from them. Only whole answers count. What the server says about errors is not shown.

## What this does not help against

A program that runs as the same user can read what the browser can read, and so can one that changes
the browser. A key with a low limit of its own keeps the harm small.

The tests use a made-up key and a pretend server: `cargo test -p sanderling-large-model`.
