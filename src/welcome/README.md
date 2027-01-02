# The welcome page

`sanderling://welcome` opens once, in a new installation, and from the main menu at any time.

- **A new thing it can set up:** a line in `SETUPS` in page.js, with the names of settings as in `Change` in src/browser/settings_page.rs. Add the setting to `is_for_welcome` there too, and to what `settings_state` answers: the page leaves out what it finds no value for. If it costs something, sends something or downloads something, give it `on: false`, so that the user has to turn it on.
- **Only what exists.** A wish that nothing answers yet is in `MISSING`, and the page says so. One that is answered by a key or a menu, and by no setting, is in `TIPS`.
- **A new kind of wish:** clauses in `SAYS` and words in `KEYS` in tools/welcome/train.py, then run that. It takes half a minute, needs numpy, and writes model.js. Write a new check file each time, as the old ones have been seen.
- **The words stay on the computer.** The browser gets them with `needs_help` and `done`, looks whether somebody needs help, and forgets them. If so, the first tab opens at once with who can help, and no setting changes. Don't write them down, also not in a log. Only the name is kept, in the settings.
- **The first tab is the payoff, on the same beach.** src/mood/beach.rs has the numbers of scene.js, and a test compares them. The scene only changes when somebody asks for it. One line there says what came of the answer, and only what is set by then: a new setting needs its words in `told` in src/browser/welcoming.rs.
- scene.frag is a copy of the scenes of the new tab. Once that is in the program, use its file.
- To try it: `SANDERLING_WELCOME=1` with an empty profile. Builds that are no release don't open it by themselves, as it would be in the way of tests.
