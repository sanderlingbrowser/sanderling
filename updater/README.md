# Installing and updating

Sanderling is installed for one user, without an administrator, by one program:
`sanderling-VERSION-windows-x64-setup.exe`. From then on it keeps itself up to date. A copy from the
zip, or from a package manager, never updates itself.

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

## Making a release

1. The workflow Package builds the program and writes to `target/package`, among others,
   `sanderling-VERSION-windows-x64-setup.exe` for people and `sanderling-VERSION-windows-x64.tar.zst`
   for updates. The version has to be higher than the last one, as in `0.1.0-preview.2`.
2. Put the packages of all systems in one folder, and describe them:

       sanderling-release announce VERSION OLDEST_SAFE ADDRESS sanderling-VERSION-*.tar.zst

   `ADDRESS` is the folder they are downloaded from, for a release on GitHub
   `https://github.com/OWNER/REPOSITORY/releases/download/vVERSION`. Add `--urgent` in front of the
   version if it closes a hole, and set `OLDEST_SAFE` to the first version without it.
3. Publish the packages with the release.
4. On the computer with the key, `packaging/sign-update.cmd` does the rest. Fill in the version and the
   hash of the package from the build's `SHA256SUMS.txt`, and double-click it. It fetches the package
   from the release, stops if that is not the one that was built, and writes `preview.txt`. By hand:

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
teach one version to read the new form, and let only the next one write it.

## Trying it

With the feature `test-updates`, the browser takes the address from `SANDERLING_TEST_UPDATES` and the
public keys from `SANDERLING_TEST_UPDATE_KEYS`. `packaging/package.py` refuses to package such a
build. `cargo test -p sanderling-updater -p sanderling-release` checks the rest.

## Other systems

- Linux: the same folders and launcher work, in `~/.local/lib/sanderling`.
- macOS: the bundle is signed as a whole, so it is replaced as a whole. `bundle::replace` does that
  with a package that has `Sanderling.app` in it. The browser does not call it yet.
