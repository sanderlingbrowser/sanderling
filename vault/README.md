# Encrypted files

Whoever has the cookies is signed in as the user, and what sites store and the history can say as much. So Sanderling encrypts them, with a key that the system looks after.

## Against whom it helps

- Somebody who gets the files: from a stolen disk, a backup, a folder that is synchronized, or another account on the same computer.
- On a Mac, also against other programs of the same user, unless the user lets them have the key.

It does not help against programs that the user runs on Windows and Linux: they can ask the system for the key as Sanderling does. No browser can keep them out by itself. Nor does it help against a page that takes over the engine's main process.

## Where the key is

| System | Place | Without it |
|---|---|---|
| Windows | in `keys.json`, encrypted for the user's account (DPAPI) | does not happen |
| macOS | in the keychain, only for apps signed with the same certificate | apps without a certificate from Apple do not encrypt |
| Linux | in the keyring of the desktop, through the Secret Service (GNOME Keyring, KWallet, KeePassXC) | files are not encrypted |

A key in a file next to the others would only look like protection, so there is none. The page "Privacy and security" in the settings says how it is on this computer.

On Linux, Sanderling does not ask for the password of a locked keyring only to begin with encryption. Once there are encrypted files, it does. If the user says no, the files stay as they are and the browser runs as if it were new: nothing is saved until the next start.

If the key is gone for good, such as after the keyring was deleted, or somebody else has reset the password of a Windows account, there is a new one. The old files are put aside with `damaged` or `lost` in their names, but nothing can read them any more. The user is signed out everywhere, and the history, open tabs, what sites stored and what extensions stored are gone. Bookmarks and settings stay. A notice says so once.

## What is encrypted

| Files | How |
|---|---|
| Cookies | Windows and macOS: as before there were other encrypted files, so that every version can read them. Linux: as the small files |
| Databases: `localStorage`, IndexedDB, their list of sites, the history, cached files | AES-256 in XTS mode, as disks are, with keys of its own for each file. A file starts with a page that says which key it needs |
| Small files: open tabs, which sites want HTTPS, what extensions store with `chrome.storage` | AES-256-GCM |

Not encrypted: settings with their lists of sites, bookmarks, the extensions themselves and which scripts and rules they have registered, `crashes.txt`, names of folders. Folders of `localStorage` have names made from the site's address, so somebody can check whether a certain site is among them.

XTS does not notice when somebody changes a file, and shows which 16 bytes of a file have changed between two copies of it. Whoever can write to the disk can also put zeros into it that are read as zeros, as the parts of a file that nothing was written to yet are zeros. In return, a power cut does no more harm than without encryption: `pages.rs` says why.

Deleting a file does not wipe the disk. What was there before a file was encrypted can still be found with special tools for a while.

## Updates

An update that does not start is taken back, so a version must not write what the one before cannot read. `src/sealing.rs` takes care of it: each version that can read encrypted files notes itself, and files are encrypted only once all that are installed have done so. A new installation encrypts from the start.

Files change over when they are opened, and the rest a minute after the start. The cache of pages starts empty instead.

A version from before that is installed by hand later cannot read the files. It puts them aside and starts empty.

## Trying it

`cargo test -p sanderling-vault -p sanderling-store` needs no keyring. `vault/tests/keyring.sh` starts a GNOME Keyring of its own on Linux. `vault/tests/browser.py` checks with the whole browser that its files cannot be read and come back.
