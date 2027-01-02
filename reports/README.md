# Reports about problems

How somebody tells us that a site does not work or that Sanderling crashed, without an account and without saying who they are.

## What the browser does

"Report a problem…" in the main menu opens `sanderling://report`, as does "Report it…" after a crash. The page shows the whole report as it will go out. Nothing is sent before the user presses a button there, and nothing ever by itself.

| Field | | Can be left out |
|---|---|---|
| `kind` | `site`, `crash` or `other` | |
| `text` | what the user writes, up to 4,000 letters | may be empty |
| `version` | such as `0.1.0-preview.31` | |
| `page` | the address of the page, without what follows a `?` or `#`. The user can change it. After a crash it is out until the user ticks it. | yes |
| `ad_blocking` | whether ads were blocked there | yes |
| `system` | such as `Ubuntu 24.04.1 LTS, Wayland (x86_64)` | yes |
| `errors` | the last three lines of `crashes.txt`: times, versions and places in our code | yes |

The request has no cookies, and the same headers from everybody. From a private window the page opens in a normal one and does not know the address.

## What the server does

`worker.js` runs on Cloudflare Workers. It takes a report only if it says exactly the above, and keeps it in one Durable Object, a small database, with the day it came and not the time. Reports are deleted after 90 days. There is no way to read them from outside: the owner of the account reads them with Cloudflare's own tools, for example:

```sql
SELECT kind, subject, COUNT(*) AS count FROM reports GROUP BY kind, subject ORDER BY count DESC
```

`subject` is the site, or the place in our code where it crashed. Treat what is in a report as text from strangers: anybody can send anything there.

What else is known there:

- To slow down made-up reports, each network address may send 5 a minute. Cloudflare counts that in memory; the worker writes it nowhere. The worker's logs are off. Of one day, at most 10,000 are kept.
- Cloudflare keeps the network address, the time and the path of requests to every site it serves, and shows them to the owner of the account for 31 days. That cannot be turned off, and has nothing of what a report says.
- Cloudflare can bring back the database as it was at any time of the last 30 days, so a deleted report is gone for good 30 days later.

## Changing it

`node --test reports/report.test.js` checks what is taken. `npx wrangler deploy` in this folder publishes the worker. A field that is new needs a change here first, because the server refuses what it does not know.

To try both together: `npx wrangler dev` here, and a browser built with `--features test-updates` and started with `SANDERLING_TEST_REPORTS=http://localhost:8787/v1/report`.
