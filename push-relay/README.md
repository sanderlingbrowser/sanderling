# The push relay

Websites send push messages to this service, and it passes them on to Sanderling, over a connection that the browser keeps open while it runs. It is a [Cloudflare Worker](https://developers.cloudflare.com/workers/) in Rust with a small store for each browser (a Durable Object).

- **Sites** use the standards: [RFC 8030](https://www.rfc-editor.org/rfc/rfc8030) for sending, [RFC 8291](https://www.rfc-editor.org/rfc/rfc8291) for the encryption, which only the browser can undo, and [RFC 8292](https://www.rfc-editor.org/rfc/rfc8292) for the signature, which every message needs.
- **Browsers** have a secret of their own instead of an account. The name of their store is its hash. They open a WebSocket to `/browser` with the secret as the password. What both say is in `src/rules.rs`, `FromBrowser` and `ToBrowser`.
- **Addresses** hold the store and the subscription, encrypted with the relay's `ADDRESS_KEY`, so two sites cannot see that they have the same user.
- A message is kept only if the browser does not confirm it within 10 seconds: at most 20 for a subscription, for at most 7 days. All limits that a site can notice are its own, so that it learns nothing about others. What a browser has here is deleted 60 days after its last visit, or after one day if it has no subscription.
- We log nothing. Cloudflare itself shows the owner of the account the network address, time and path of every request for 31 days, and can bring back a store as it was in the last 30 days, see [metrics/README.md](../metrics/README.md).

## Testing

`cargo test` tries the rules. For the rest, with `worker-build` and `wrangler`:

```sh
echo "ADDRESS_KEY=$(head -c32 /dev/urandom | basenc --base64url | tr -d =)" > .dev.vars
wrangler dev --port 8787 &
node test.mjs http://127.0.0.1:8787
```

## Going live

Live since 2027-01-01 at push.sanderlingbrowser.com. A new version keeps the secret: leave `ADDRESS_KEY` alone. The first time: `head -c32 /dev/urandom | basenc --base64url | tr -d = | wrangler secret put ADDRESS_KEY`, then `wrangler deploy`, then the address in `wrangler.toml` as the Worker's own domain. A new `ADDRESS_KEY` ends all subscriptions.
