# Sanderling as a Flatpak

    flatpak install --user https://flatpak.sanderlingbrowser.com/sanderling.flatpakref

[Sanderling](https://sanderlingbrowser.com) is a web browser written in Rust. This is an early preview
whose security nobody outside the project has reviewed: do not use it for banking, passwords or anything
private. New versions come with `flatpak update` and with the updates of your desktop.

It may use the network, the screen, sound, the graphics card, your keyring and your folder for
downloads, and no other files of yours. Web pages run in a second sandbox inside of that one.

Not there, compared with the other Linux packages: extensions that need a program of their own on the
computer, importing from other browsers, printing to a printer, and making it the default browser from its own settings. Your
desktop's settings can do the last one.

A workflow here looks for a new version every hour. After a person has approved it, it takes the program from
[its release](https://github.com/sanderlingbrowser/sanderling/releases/latest), signs it and publishes
it. Please report faults [there](https://github.com/sanderlingbrowser/sanderling/issues).
