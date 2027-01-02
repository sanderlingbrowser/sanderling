# Video and sound

Servo's media support is a set of interfaces with GStreamer behind them, a large C framework, or with nothing. Our first builds had the nothing. "YouTube doesn't play videos at all" was one of the first remarks we got. This page is about what took its place.

## Whose decoder

Video formats are covered by patents. H.264, HEVC and AAC need licences if you ship a decoder. VP9, AV1 and Opus don't, but decoding them on the processor empties batteries. The system has decoders for all of them, licensed, and using the graphics card.

So we ship none of the patented ones and use what is there:

| | Video | Sound | Output |
|---|---|---|---|
| Windows | Media Foundation | Media Foundation | WASAPI |
| macOS | VideoToolbox | AudioToolbox | CoreAudio |
| Linux | The installed FFmpeg, versions 4.4 to 9 | FFmpeg | PulseAudio or PipeWire, else ALSA |
| Everywhere | | MP3, Vorbis, FLAC and WAV with [Symphonia](https://github.com/pdeljanov/Symphonia), in Rust | |

Consequences:

- **Everything is looked up while running.** Windows has editions without Media Foundation ("N"). A program that lists its DLL as required doesn't even start there. On Linux the function tables of six FFmpeg versions differ, and the code knows each.
- **Formats differ by computer.** The page is told what this one can do, so that sites choose well.
- **On Linux without FFmpeg**, only the last row plays. The `.deb` asks for it, and Fedora has a version without H.264.

The code is in [media/](https://github.com/sanderlingbrowser/sanderling/tree/main/media), about as large as a small player.

## A clock and two queues

Playing a film means keeping sound and pictures together while both arrive when they like. Sound leads. The ear hears a gap of a few milliseconds, and the eye doesn't notice a picture that is 10 ms late. So the sound card's clock is the time, and pictures are shown when that clock gets to them. Late ones are dropped.

Ordinary threads aren't punctual enough. Windows wakes them on a grid of 15.6 ms unless you ask for better. A virtual Mac made 26 to 34 ms of 10. So sound threads ask for special treatment on each system.

At other speeds the pitch should stay. The method, WSOLA, cuts sound into short overlapping pieces, looks for the place where the next one fits best, and moves them together. It is simple and good for speech.

**Films without sound that can't keep up.** On pages with several background videos on a weak machine, each decoder produced pictures that were all too late and all dropped, so nothing ever showed. If that happens, only a third of the pictures is decoded, and they are shown. Most decoders need several samples before their first picture, so a film that has jumped ahead to catch up must neither jump nor pause again until it has shown one. Without that rule, which came with preview.30, one could stay without a picture for seconds. Silent films far outside the visible part aren't decoded at all, and in a hidden tab no film's pictures are after ten seconds. Its sound goes on, so music from a video site costs what music costs.

## Films in pieces

Larger sites use MediaSource. A script downloads pieces of a film in the quality that it prefers and puts them into a buffer. The browser has to cut the pieces into samples, sort them by time, and replace samples when a better quality arrives in the middle.

We store them as groups that begin at a full picture, since that is where decoding can start. Jumping goes to the group before the target and decodes forward without showing.

Things that went wrong:

- A page calls `play()` again while the film jumps. Servo paused it for that, so every jump got stuck.
- Reading ahead was asleep when the film needed it, so 0.6 s of pictures went missing every ten seconds. All our test films were shorter than ten seconds.
- If a decoding error came before the first picture, the film waited forever.
- Clips with offsets counted from the start of the file were refused without an error. The page then waited, and one news site never finished loading.

One is left: when a page replaces the piece that is *playing* with one of better quality, we stop until enough of the new one is there. Chromium plays on from the old one.

[Memory of films](Memory-Across-the-Browser.md#films) has its own section.

## The page doesn't decode

Film files come from strangers, and decoders are where many of the worst holes in browsers were. The page's process takes the *files* apart, in Rust, where a mistake stays inside the [sandbox](Processes-and-Sandbox.md). What goes on to a decoder are single samples with checked sizes. The decoders themselves run in [a locked-in process of their own](Processes-and-Sandbox.md#helpers-that-know-one-thing), one for each page process, since preview.27. Before that they were in the browser's.

[hostile.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/media/src/hostile.rs) damages the test films in all kinds of ways, over and over. Each has to end in an error or in ugly pictures, and never in a crash.

## Cameras, microphones and screens

Since preview.28, a page can ask for a camera, a microphone or a screen. The code is in [capture/](https://github.com/sanderlingbrowser/sanderling/blob/main/capture/src/lib.rs), with a different way for each system, and on Linux for each kind of desktop.

**The page never has a device.** The browser asks you, opens the device, and sends the page what comes from it. The question names the site, and for a screen you choose from small pictures each time. A frame of another site gets nothing unless the page around it allows it.

**The sign.** As long as a page films or listens, a sign in the browser's own strip says so, where no page can cover it. In full screen, when there is no strip, a small sign stays in the corner. Stopping there ends it for all pages of the window.

**Devices that don't exist.** Test machines have no camera. With `SANDERLING_PRETEND_DEVICES=1` there are made-up ones, and every picture carries a number that can be read again even after a video codec. So a test doesn't only see *that* a picture arrives, but which one, and how late.

## Calls

WebRTC was the part we had put down as "a project of its own", and it was one. The usual answer is Google's library, a very large amount of C++. We use [str0m](https://github.com/algesten/str0m), which does the connection in Rust, and wrote the rest in [calls/](https://github.com/sanderlingbrowser/sanderling/blob/main/calls/src/lib.rs). The crates that it offers for cryptography would have brought C along, so [ours](https://github.com/sanderlingbrowser/sanderling/blob/main/calls/src/crypto.rs) connects it with RustCrypto.

### Cut in two

A call is the opposite of what a sandbox wants. A page sends its own packets to addresses that it names, by UDP, and among them are addresses in your home. So the work is divided:

- **In the page's process** is everything that needs thought: descriptions, encryption, and putting packets in order. What strangers send in a call is unpacked there, and not in the browser.
- **In the browser's process** is [the relay](https://github.com/sanderlingbrowser/sanderling/blob/main/calls/src/relay/mod.rs). It has the sockets and looks at each packet.

The relay doesn't believe the page. An address first has to show that it *wants* to talk to us, by answering a question of the protocol that is made for that (STUN). Until then nothing else goes out, and only a few of these questions. It also has to go on answering, or it is a stranger again. Without [this rule](https://github.com/sanderlingbrowser/sanderling/blob/main/calls/src/relay/filter.rs), any page could talk to every device in the network that listens for UDP. Chrome has the same one.

**Your address at home.** To find each other, two computers tell their addresses. A page that isn't allowed to use the camera or microphone only gets a random name instead, and only computers in the same network can find out what it stands for.

### Nothing may queue

A film can wait half a second and nobody knows. In a call, whatever waits is a delay that stays. So every part has the same rule: what comes too late, or too fast, is left out. Only the newest picture is kept.

Sound can't simply be left out, because you would hear it. Packets come early, late, twice or never, and the clocks of two computers are never the same. So [a buffer](https://github.com/sanderlingbrowser/sanderling/blob/main/media/src/call/buffer.rs) waits as long as the network makes necessary, plays slightly faster or slower to change that, and guesses what is missing.

Pictures are VP8 and sound is Opus, in Rust and the same on all systems. H.264 is there if the system can encode it.

### How far this is

We have tried it with made-up devices against Chromium, and with one real camera, microphone and screen on one Windows PC. We haven't tried it with the well known services yet. Calls don't work behind a proxy, a shared screen has no sound, and you can't choose the loudspeaker.

## Subtitles

Films show their subtitles since preview.32. Servo could read the files but not show them. A cue is a box that says where it wants to be, as a part of the height and width of the film, and two of them mustn't cover each other. We [put them there with CSS](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/webvtt/cue_boxes.rs), so layout does most of the work, and a file's own styles count only for its own cues.

## A film in a small window

A film can play in a small window that stays above all others, also those of other programs. The obvious way would be to open a window and let the page draw into it. But a page has no business in a window without an address bar. So the window [belongs to the browser](https://github.com/sanderlingbrowser/sanderling/blob/main/src/small_window.rs), and the page sends pictures, already [as small as they are shown](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/media/smallwindow.rs). If the window is slow, the page waits after two pictures.

There is one at a time, and none for a page that you haven't clicked. A button in the address bar offers it while a film plays that can be heard or has controls. Silent films without controls are decoration on most pages, and a button for each of them would be a nuisance. Subtitles don't show there yet.

## When sound may start

A page may only make sound after you have clicked or typed in it. Without that rule, the web is unbearable. But if you open the address of a video, you want it to play. A short list has the video sites where that is the point of the page, for their own pages and not for their players embedded elsewhere ([playback_sites.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net-traits/playback_sites.rs)). Browsers with many users learn such a list from behaviour. Ours is written by hand, and debatable.

## No protected video

Netflix and others need a DRM module. Those are closed programs, which their makers license to browsers they approve. We have none, and it would be the only part of the browser that we couldn't read. For such pages the menu can open a plain window of Edge or Chrome, if there is one.

## Web Audio

Servo's implementation, with fixes. One panic there ended all sound of a page if an echo effect received silence.

Since preview.32 a page can work on sound with a script of its own, an audio worklet. It runs on a thread for itself. Sound can't wait, so if the script is late, [the sound goes on without it](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-media-audio/worklet_node.rs).

## What is left

1. **Calls with real services**, many devices, and bad networks. Reports are very welcome.
2. **Decoding on the graphics card on Linux** (VA-API). preview.28 has [the code](https://github.com/sanderlingbrowser/sanderling/blob/main/media/src/decode/card.rs). Our Linux machines have no graphics card, so the tests put a pretended driver in its place, and somebody with a real one has to tell us what happens.
3. **Subtitles in the small window.**
4. **Fewer copies.** Decoded pictures travel through main memory on some systems. They could stay on the card.
5. **Changing quality** in the middle of a piece without a stop.
6. **Recording as MP4.** `MediaRecorder` writes WebM. WebCodecs and picture in picture are missing.
