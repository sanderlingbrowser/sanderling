# Installing and updating

Sanderling is installed for one user, without an administrator, by one program:
`sanderling-VERSION-windows-x64-setup.exe`. From then on it keeps itself up to date. So do
`Sanderling.app` on macOS and the AppImage on Linux, which need no setup. A copy from the zip or the
`.tar.xz`, or from a package manager, never updates itself.

## How an update reaches people

1. A minute after the start, every four hours, and after the computer has slept, the browser fetches
   `https://updates.sanderlingbrowser.com/v1/preview.txt`. It is the same for everybody. The request
   has no cookies and no referrer, and does not say which version asks. As with any request, the
   server sees the network address.
2. The file has to be signed with one of the keys in `packaging/update-keys.txt`. The signature is
   checked before anything else in it is read. It has to be for this program and not have expired.
3. If it names a newer version, the browser fetches the package and checks its size and SHA-256.
   Only then is it unpacked, into a folder of its own next to the version that runs.
4. The next start uses it. Until then a button next to the address bar offers a restart with the
   same tabs. For a version that closes a hole the button is red and says so.
5. A version that fails to start three times is given up for the one before, unless that has a known
   hole (`oldest_safe`).

People can turn updates off in the menu of the address bar. If there was no valid news for 30 days,
the button says that too, because somebody may be keeping updates away.

What this does not stop: a program that already runs as the same user can change the browser's files,
as with every program that is installed for one user.

## Keys

There are two, both made once, on a computer of the person who releases, never on GitHub:

    sanderling-release keygen update.key
    sanderling-release keygen spare.key

The program asks for a password for each. The public keys it prints go into
`packaging/update-keys.txt`. On Windows, a file next to a key with the ending `.password` can hold
its password, encrypted for the account of its owner, and then nothing asks for it. Such a file is
no backup, because it opens nowhere else. The spare belongs somewhere else, such as a USB stick in a drawer. If
the first key is lost or stolen, an update signed with the spare brings a list without it. If both are
lost, nobody who has Sanderling can be reached any more.

The files have the format of [minisign](https://jedisct1.github.io/minisign/), with Ed25519.

## Windows' own signature

Windows says who made a program if it has a signature that Microsoft trusts. That is separate from
the keys above, and updates do not depend on it. The workflow Package lets Microsoft's
[Artifact Signing](https://learn.microsoft.com/azure/artifact-signing/) sign `sanderling.exe`, the
launcher, the uninstaller and the setup program when it is given a version, if there is a file
`packaging/signing.json`:

    {"tenant": "ID", "client": "ID", "endpoint": "https://eus.codesigning.azure.net/",
     "account": "NAME", "profile": "NAME", "publisher": "The name in the certificate"}

None of that is secret. At Microsoft it needs an account for signing, a certificate profile of the
type Public Trust, and an app registration with a federated credential for the repository and the
branch that releases are built from. The app has the role Artifact Signing Certificate Profile
Signer, and no password. If signing fails, there is no package.

A signature changes a file, so it comes before all checksums. Files are signed again for each
build, so two builds of one commit differ.

## Making a release

1. The workflow Package builds the program for both kinds of processors and writes to
   `target/package`, among others, `sanderling-VERSION-windows-x64-setup.exe` for people and
   `sanderling-VERSION-windows-x64.tar.zst` for updates, and the same with `windows-arm64`. A copy
   takes updates for the processor it was built for. Only the version for x64 on an ARM computer takes
   the package for ARM, as its pages do not start there; without one it takes its own. The version
   has to be higher than the last one, as in `0.1.0-preview.2`.
2. Put the packages of all systems in one folder, and describe them:

       sanderling-release announce VERSION OLDEST_SAFE ADDRESS sanderling-VERSION-*.tar.zst \
           sanderling-VERSION-x86_64.AppImage sanderling-VERSION-aarch64.AppImage

   macOS has packages of its own besides the `.dmg` files, `sanderling-VERSION-macos-arm64.tar.zst` and
   `sanderling-VERSION-macos-x64.tar.zst`, which have to be published too. The version for x64 on a Mac
   with Apple silicon takes the one for that, as on Windows. The AppImages are the files that people download.

   `ADDRESS` is the folder they are downloaded from, for a release on GitHub
   `https://github.com/OWNER/REPOSITORY/releases/download/vVERSION`. Add `--urgent` in front of the
   version if it closes a hole, and set `OLDEST_SAFE` to the first version without it.
3. Publish the packages with the release.
4. On the computer with the key, `packaging/sign-update.cmd.template` does the rest. Copy it next to the
   key as `sign-update.cmd`, fill in the version and the hashes of the packages from
   the `SHA256SUMS.txt` of the builds, and double-click the copy. It fetches them from the release,
   stops if one is not what was built, and writes `preview.txt`. By hand:

       sanderling-release sign update.key announcement.json

5. Publish `preview.txt` as `https://updates.sanderlingbrowser.com/v1/preview.txt`. With that,
   everybody gets the update.

The browser copes without that address: it tries again every half hour, and says so only after 30
days. So a release can come before it.

An announcement counts for 90 days. Without a new version by then, announce and sign the same one
again. The workflow Announcement looks every Monday, and fails, which sends an email, when fewer than
30 days are left. GitHub stops such workflows in a public repository after 60 days without a commit,
so it must not be the only reminder.

A version that does not start is given up for the one before, which then reads the profile that the
newer one may have changed. So a version must write nothing that the last one cannot read: add
settings, columns and tables, but do not change what those that exist mean. If that is ever needed,
teach one version to read the new form, and let only the next one write it. `src/sealing.rs` does so for
encrypted files.

## Trying it

With the feature `test-updates`, the browser takes the address from `SANDERLING_TEST_UPDATES` and the
public keys from `SANDERLING_TEST_UPDATE_KEYS`. `packaging/package.py` refuses to package such a
build. `cargo test -p sanderling-updater -p sanderling-release` checks the rest.

## The app on macOS and the AppImage

They are one thing each, and no launcher stands before them, so the browser does that part itself
when it starts (`src/whole.rs`). Its notes are in the folder `updates` among the user's own files,
with one folder for each copy.

- Before a new version takes the place of the old one it has to run once with `--version` and say
  the right one. A version that needs a newer system stops there.
- The AppImage is replaced right away, under the name that the user has given it. What runs goes on
  running, because the old file is there until it is closed.
- `Sanderling.app` is replaced when the browser ends, as it starts its pages from there, and those
  of another version would not understand it. If that did not happen, the next start does it. Until
  then the new one is among the notes, or in a hidden folder next to the app if that is on another
  disk. `codesign` checks it first.
- The version before is kept until the new one has run for ten seconds.
- An app on the disk image, or a file in a folder that the user may not write in, cannot be
  replaced. The menu says so.
- Only programs built with `SANDERLING_RELEASE` do any of this, because nothing else says which
  version they are.
