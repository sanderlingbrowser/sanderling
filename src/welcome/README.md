# The welcome page

`sanderling://welcome` opens once, in a new installation, and from the main menu at any time.

- **A new thing it can set up:** a line in `SETUPS` in page.js, with the names of settings as in `Change` in src/browser/settings_page.rs. Add the setting to `is_for_welcome` there too, and to what `settings_state` answers: the page leaves out what it finds no value for. If it costs something, sends something or downloads something, give it `on: false`, so that the user has to turn it on.
- **Only what exists.** A wish that nothing answers yet is in `MISSING`, and the page says so. One that is answered by a key or a menu, and by no setting, is in `TIPS`.
- **A new kind of wish:** clauses in `SAYS` and words in `KEYS` in tools/welcome/train.py, then run that. It takes half a minute, needs numpy, and writes model.js. Write a new check file each time, as the old ones have been seen.
- **The words stay in the page.** Don't send them to the browser, and don't write them down.
- scene.frag is a copy of the scenes of the new tab. Once that is in the program, use its file.
- To try it: `SANDERLING_WELCOME=1` with an empty profile. Builds that are no release don't open it by themselves, as it would be in the way of tests.
