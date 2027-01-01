# What is new

After an update, the browser opens `sanderling://whats-new` once, in a tab of its own. It shows what has changed since the version that this computer used before, and a line to share.

Every version that people download needs an entry at the top of `notes.json`. A build with `SANDERLING_RELEASE` stops right at the start without one. A version that was never published needs none: put its changes into the next one.

- `title`: a few cheerful words.
- `share`: one sentence that goes on after "just updated Sanderling...". It must be true for everybody, as it goes out in their name.
- `items`: up to six. Each is a kind, a title and a sentence or two. The kinds are those of `DRAWINGS` in `page.js`.

Say only what the release notes say, in fewer words. Nothing about how an attack works. Old entries can go once few people come from there.

Everything is in the program, so showing it asks no server. The buttons for X and Bluesky open their pages with the text filled in, and nothing is sent before someone posts it there.
