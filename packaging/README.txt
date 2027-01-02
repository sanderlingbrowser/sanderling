Sanderling VERSION, preview for Windows

A web browser written in Rust, built on the Servo engine.

THIS IS A PREVIEW. DO NOT USE IT FOR BANKING, PASSWORDS OR ANYTHING PRIVATE.
Pages run in a sandbox, but that is new, and putting the finished page
on the screen still happens outside of it. A malicious page that finds a bug there
could reach your files.

This copy does not update itself either. The one from the setup program does.

To start it, unpack the whole folder and open sanderling.exe. Windows may say
that it does not recognise the program, because it is not signed. Compare the
SHA-256 of the zip with the one on the download page before you continue.

It needs 64-bit Windows 10 or 11 and a graphics driver with OpenGL.

It blocks ads and trackers with the public lists EasyList and EasyPrivacy. The
shield next to the address bar allows ads on one site, or turns blocking off. The
lists are updated from easylist.to every four days while blocking is on.

AI agents such as Claude Code can use it without anything else to install. Run
"sanderling --mcp-setup" in a terminal to see what to enter. An agent gets an
empty profile of its own and cannot see your tabs, cookies or history.

lists                     the filter lists, their authors and their license
extensions                put Chromium extensions here, see the README inside
LICENSE.txt               the license of Sanderling's own code
THIRD-PARTY-LICENSES.txt  the licenses of everything it is built from
SOURCE.txt                where to get the source code
