# Sanderling for Homebrew

    brew install --cask sanderlingbrowser/tap/sanderling

[Sanderling](https://sanderlingbrowser.com) is a web browser written in Rust. This is an early preview
whose security nobody outside the project has reviewed: do not use it for banking, passwords or anything
private. It needs macOS 12 or later. The app updates itself, so `brew upgrade` leaves it alone.

To remove it with all its data: `brew uninstall --zap --cask sanderling`

A workflow here looks for a new version every hour and takes the checksums from
[its release](https://github.com/sanderlingbrowser/sanderling/releases/latest). Please report faults
[there](https://github.com/sanderlingbrowser/sanderling/issues).
