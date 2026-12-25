Sanderling VERSION, preview for Linux

A web browser written mostly in Rust, built on the Servo engine.

THIS IS A PREVIEW. DO NOT USE IT FOR BANKING, PASSWORDS OR ANYTHING PRIVATE.
Pages do not run in a sandbox, so a malicious page that finds a bug in the
browser could reach your files. Cookies are kept in ~/.local/share/sanderling
without encryption. It does not update itself either.

It needs a 64-bit Intel or AMD processor, glibc 2.35 or later (Ubuntu 22.04,
Debian 12, Fedora 36 and later), OpenGL, and a Wayland or X11 desktop. 3D pages
(WebGL) need a Vulkan driver.

To start it, unpack the whole folder and run ./sanderling. To add it to the menu
of your desktop, for you alone:

    ./install.sh             puts it into ~/.local
    ./install.sh --remove    takes it away again, but keeps your data

VIDEO: Sanderling plays most videos with the FFmpeg libraries of your system. If
videos do not play, install them:

    Ubuntu, Debian, Mint     sudo apt install ffmpeg
    Fedora                   sudo dnf install libavcodec-free
    Arch                     sudo pacman -S ffmpeg

It blocks ads and trackers with the public lists EasyList and EasyPrivacy. The
shield next to the address bar allows ads on one site, or turns blocking off. The
lists are updated from easylist.to every four days while blocking is on.

lists                     the filter lists, their authors and their license
extensions                put Chromium extensions here, see the README inside,
                          or in ~/.local/share/sanderling/extensions
LICENSE.txt               the license of Sanderling's own code
THIRD-PARTY-LICENSES.txt  the licenses of everything it is built from
SOURCE.txt                where to get the source code
