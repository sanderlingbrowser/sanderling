// Jumps over the ads in YouTube's videos. Runs before the page's own scripts, for the filter
// `+js(youtube)` in own.txt.
//
// The ads come from YouTube itself, so no address can be blocked. When a page takes the ads out of
// YouTube's answers, YouTube holds every video back for some seconds, and offers the ads again with
// the next one. So the page's own scripts and data stay as they are. An ad begins, unseen and
// without sound, and is over at once. YouTube still holds back the video that it came with, but the
// ones after it start without a wait.
() => {
    "use strict";
    const skipButtons = ".ytp-skip-ad-button, .ytp-ad-skip-button, .ytp-ad-skip-button-modern";
    // Seconds. Something longer may be the video itself, with an ad joined into it.
    const longestAd = 200;
    // How the videos were before the ad.
    const before = new WeakMap();

    // Says why the player is black. By player.
    const notes = new WeakMap();
    const showNote = (player) => {
        if (notes.has(player)) return;
        const note = document.createElement("div");
        note.className = "sanderling-ad-note";
        note.textContent = "Ad skipped. YouTube starts the video in a few seconds.";
        note.style.cssText =
            "position:absolute;top:24px;left:0;right:0;z-index:60;text-align:center;" +
            "font:500 16px/24px Roboto,Arial,sans-serif;color:#fff;pointer-events:none";
        player.append(note);
        notes.set(player, note);
    };
    const hideNote = (player) => {
        notes.get(player)?.remove();
        notes.delete(player);
    };

    const check = ({ target: video }) => {
        const player = video.closest?.(".html5-video-player");
        if (!player) return;
        const old = before.get(video);
        if (player.classList.contains("ad-showing")) {
            if (!old) before.set(video, { muted: video.muted, rate: video.playbackRate });
            video.muted = true;
            showNote(player);
            if (video.duration > longestAd) video.playbackRate = 16;
            else if (video.currentTime < video.duration - 0.2) {
                video.currentTime = video.duration - 0.1;
            }
            player.querySelector(skipButtons)?.click();
        } else if (old) {
            before.delete(video);
            video.muted = old.muted;
            video.playbackRate = old.rate;
        }
        // The video itself, not the wait before it.
        if (!player.classList.contains("ad-showing") && video.currentTime > 0) hideNote(player);
    };
    // These events do not bubble, but they can be seen on their way down.
    for (const type of ["loadedmetadata", "durationchange", "playing", "timeupdate"]) {
        document.addEventListener(type, check, true);
    }
}
