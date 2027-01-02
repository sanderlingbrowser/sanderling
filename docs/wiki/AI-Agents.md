# AI agents

`sanderling --mcp` turns the browser into a tool for an AI agent on the same computer. [The guide](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/guide.md) says how to use it. This page is about the choices behind it.

## Why not just CDP

Programs that drive a browser normally use Chrome's DevTools protocol, or WebDriver, through a library such as Playwright. We looked at that first and decided against it for agents, for two reasons.

**Safety.** CDP opens a port on the computer. Anything that can reach the port controls the browser with all of its sessions. Other programs on the same machine can, and with some tricks so can web pages.

**Fit.** CDP is made for programs that know a page's structure. An agent doesn't. It has to read, decide, and act, and each step costs a round through a language model, which takes seconds and money. What helps an agent is fewer rounds and less text.

So there is an [MCP](https://modelcontextprotocol.io/) server inside, over standard input and output. The agent starts the browser as its own child process. There is nothing to connect to.

### And then we built both after all

Agents aren't the only programs that drive a browser. Whoever tests a site has scripts for Selenium, Playwright or Puppeteer, and won't rewrite them for us. So since preview.27 there are `--webdriver` and `--remote-debugging-port` ([src/driver](https://github.com/sanderlingbrowser/sanderling/blob/main/src/driver/mod.rs)), for tests. The first argument above hasn't changed, so they were built around it:

- **Nothing listens** unless you start the program that way, and a Sanderling that you have opened yourself can't be driven.
- **The process that listens isn't a browser.** It only passes on what it hears. Each session is a browser process of its own with an empty profile that is deleted at the end. Sessions know nothing of each other, and a crash ends only one.
- **Web pages can't connect.** Browsers add certain headers to every request that a page makes, and a request with one of these is refused.
- **No files** without `--allow-files`.
- **Other programs on the same computer can connect**, as with the drivers of other browsers. The guide says so.

Of Chrome's protocol we have the parts that these libraries use: pages, frames, scripts, input, dialogs, screenshots, cookies, the network, and accessibility. Since preview.28 a program can also answer, change or stop the requests of a page ([routes.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/driver/routes.rs)). Pretending to be a phone and printing are missing. [The guide](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/guide.md#playwright-and-puppeteer) has the list.

## Rules

- **An empty profile**, deleted at the end. An agent never gets the tabs, cookies or history of the person. It would be convenient to let it use your signed-in browser, and one sentence on a hostile page would be enough to misuse that.
- **A browser that you have opened can't be driven.**
- **Pages from the internet can't reach the local network**, by a redirect or a name either. The agent itself may, to test your own site. Nobody can open the addresses at which cloud machines hand out keys.
- **Text from a page is fenced.** Everything a page says stands between marks that the page can't know, and the agent is told that it is a quotation and not an order. Text that people couldn't see is left out, since that is where such orders are usually hidden. This makes prompt injection harder and doesn't prevent it. Give an agent only what it may get wrong.
- **`navigator.webdriver` is true.** Sites may know that a program is there.
- With `--show` there is a window to watch, to help with a sign-in, or to stop it all by closing it.

Every answer that contains words of a page has to go through `fence()` in [session.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/agent/session.rs). If you add a tool, that is the rule not to forget.

## What an agent sees

Text, with a number for each link, button and field. At most 10,000 characters at a time. After a click, only what is *new* on the page comes back, without the menus that it has seen already. There are screenshots for when text isn't enough.

The text is made by [page.js](https://github.com/sanderlingbrowser/sanderling/blob/main/src/agent/page.js), a script that runs in every document, in a world of its own. It works on the same elements as the page, but the page's scripts can't see it or change its functions. Three things in it are worth knowing.

**A number belongs to one element for good.** Numbers aren't counted anew when a page is read again, and the next page goes on where the last one stopped. So an old number never means something else. If its element is gone, the answer says so, and asks the agent to read again. The other way round would be worse than any error: a model that clicks on "7" from two answers ago, and hits whatever is the seventh thing now.

**A name has to be clear.** An agent can also say "Add to cart". Then all frames are searched, for up to 1.5 seconds if the button isn't there yet. An exact name goes before one that only contains the words. Two links with the same target count as one, as pages often link a picture and its title to the same place. If several are left, nothing is clicked. The agent gets a list with numbers and chooses. We don't guess, because a wrong click can buy something.

**A click goes where a person's would.** The script scrolls the element into view and tries several points on it: the middle, and then towards the sides. It takes the first where nothing else lies on top. Only an element without any box is clicked by script. If something covers it, such as a cookie notice, the agent learns what that is, and can deal with it as a person would.

Twelve tools are few on purpose. Each one takes a place in the agent's context all the time, and a model chooses better among twelve than among sixty.

## Not waiting

Our first version took 1,503 ms for eight small tasks in a row, a test of our own. Now it takes 617. For comparison, on the same machine, Playwright's MCP server with Chrome needed 3,275, and a Playwright script written by hand, which knows the pages, 490. These are single runs of our own tasks on local pages. They say little about yours.

Nearly all of it was waiting for nothing:

- **When is a page done?** Tools wait until the network is quiet for half a second, or just a fixed time. We have the engine at hand. It knows which requests, timers and layouts the click has started, and says when they are finished. So the answer goes out at that moment. No fixed waits may be added to `session.rs`.
- **Nothing is waited for without end.** Real pages are never quite done, so each kind of waiting has a budget:

  | What | At most |
  |---|---|
  | Everything together | 20 s for opening a page, 6 s after a click |
  | Scripts, styles, frames | 4 s |
  | Data that a script has asked for | 2.5 s, as some requests stay open on purpose |
  | Pictures, when all else is there | 1 s |
  | A page that only keeps moving | 1.5 s |
  | A timer of the page | Counts if it is due within 80 ms, or 350 ms after typing, when many pages wait for a pause before they search |

  Without any of these, 12 ms in which nothing changes are enough. The budgets are in [session.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/agent/session.rs) and [requests.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/agent/requests.rs). When one runs out, the agent gets the page as it is, which is nearly always what it needs.
- **`steps`** does several things in one call. The agent can name a button by its words: open the shop, search for a kettle, click the first result.
- **Frames.** Without a display there is no reason to draw at 60 a second. While an agent waits, the next frame comes after 2 ms.

### What came back

All that speed gave wrong answers on slow machines. On an ordinary Linux computer every test passed. On small Windows machines, "done" was said too early, because one of the things a click had started wasn't counted yet. We now test every change to the waiting on one processor that is shared with several busy programs. If you work on this, do the same. A fast machine hides precisely the faults that this kind of code has.

Another one: letters typed right after a click in a frame went to the wrong frame, because the message "this frame has the focus" and the keys took different ways through the browser. It was found by giving one thread the lowest priority.

## What is left

1. Uploads, downloads and permissions.
2. HTTP sign-in.
3. Very long pages, which take most of the time that is left.
4. A way for a person to hand over *one* tab or *one* signed-in site on purpose. We don't know yet what a safe form of that would look like.
