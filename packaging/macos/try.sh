#!/bin/bash
# Opens pages in the app, one after another, with a real window, and keeps pictures of the screen.
#
#     packaging/macos/try.sh FOLDER
#
# FOLDER gets a picture, a log and the memory for each page. The exit code says whether the
# browser was still running each time. Removes Sanderling's data of this user: only for machines
# that are thrown away afterwards.
set -u
[ "${CI:-}" = true ] || { echo "this removes Sanderling's data, so it only runs on a build machine"; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
app=${CARGO_TARGET_DIR:-$root/target}/package/macos/Sanderling.app
mkdir -p "$1"
out=$(cd "$1" && pwd)
sdef "$app" > "$out/sdef.xml" || { echo "the app has no AppleScript dictionary"; exit 1; }
failed=0

cat > "$out/video.html" <<END
<!DOCTYPE html><title>Video and WebGL</title><body style="font: 20px sans-serif">
<video src="file://$root/media/tests/files/index-first.mp4" autoplay muted loop controls width=400></video>
<canvas id=c width=300 height=200></canvas><pre id=log></pre><script>
const video = document.querySelector('video'), log = document.querySelector('#log');
const gl = document.querySelector('#c').getContext('webgl');
setInterval(() => {
    log.textContent = 'video at ' + video.currentTime + ', error ' + (video.error?.message ?? 'none')
        + '\nWebGL ' + (gl ? gl.getParameter(gl.VERSION) : 'none');
    if (!gl) return;
    // Left red, right green, blue at the bottom, to see whether colours or sides are swapped.
    gl.enable(gl.SCISSOR_TEST);
    for (const [x, y, w, h, ...color] of [[0, 50, 150, 150, 1, 0, 0, 1], [150, 50, 150, 150, 0, 1, 0, 1], [0, 0, 300, 50, 0, 0, 1, 1]]) {
        gl.scissor(x, y, w, h); gl.clearColor(...color); gl.clear(gl.COLOR_BUFFER_BIT);
    }
}, 200);
</script>
END

# The innermost calls of each thread that say what it waits for.
stacks() { # process, file
    sample "$1" 1 -file "$2" > /dev/null 2>&1
    awk '/^Call graph/ { on = 1; next } /^Total number/ { on = 0 } on' "$2" \
        | sed -E 's/^[ +!:|]*//; s/  \(in ([^)]*)\).*/ (\1)/' \
        | awk '/^[0-9]+ Thread_/ { show(); name = $0; n = 0; next } { line[n++] = $0 }
            function show(i) { if (name == "") return; print name; for (i = n > 14 ? n - 14 : 0; i < n; i++) print "    " substr(line[i], 1, 170) }
            END { show() }' | head -60
}

# GitHub's Macs with Intel processors have no card for OpenGL. There the system takes up to half a
# minute for the shaders of a new user's first page, and needs seconds for each picture.
[ "$(uname -m)" = arm64 ] && patience=40 || patience=150

# Takes pictures until the page shows, at least for the given time and at most for `patience` seconds.
# Slow machines take a while, but a page that stays blank is a fault.
watch() { # process, name, seconds, how much of the middle must not be in the main colour
    local start=$SECONDS line="" part=0 colours=0 shown="" now
    while :; do
        sleep 2
        kill -0 "$1" 2>/dev/null || return
        screencapture -x "$out/$2.png"
        now=$((SECONDS - start))
        line=$(python3 "$root/packaging/macos/colours.py" "$out/$2.png")
        part=$(sed -n 's/.*, \([0-9]*\) % not.*/\1/p' <<< "$line")
        colours=$(sed -n 's/.* \([0-9]*\) colours.*/\1/p' <<< "$line")
        if [ "${colours:-0}" -gt 1 ] && [ "${part:-0}" -ge "$4" ]; then
            [ -n "$shown" ] || { shown=$now; echo "$2: shown after $now seconds"; }
            [ $now -lt "$3" ] || return
        elif [ -n "$shown" ]; then
            echo "$2: blank again or incomplete after $now seconds: $line"
            shown=""
        fi
        [ $now -lt $patience ] || break
    done
    echo "$2: BLANK or incomplete after $now seconds: $line"
    failed=1
    grep -v 'webrender::device' "$out/$2.log" | tail -15 | cut -c1-300
    for id in "$1" $(pgrep -P "$1"); do
        echo "$2: process $id"
        stacks "$id" "$out/$2.blank-$id.txt"
    done
}

look() { # name, seconds, address, how much must not be in the main colour
    rm -rf "$HOME/Library/Application Support/Sanderling"
    RUST_BACKTRACE=1 RUST_LOG=webrender::device=info "$app/Contents/MacOS/sanderling" "$3" > "$out/$1.log" 2>&1 &
    local id=$!
    watch $id "$1" "$2" "${4:-0}"
    if kill -0 $id 2>/dev/null; then
        footprint -p $id > "$out/$1.memory.txt" 2>/dev/null
        echo "$1: $(grep -m1 -i footprint "$out/$1.memory.txt")"
        # What takes it, for pages that need a lot.
        if [ "$(sed -n 's/.*Footprint: \([0-9]*\) MB.*/\1/p' "$out/$1.memory.txt" | head -1)" -gt 500 ] 2>/dev/null; then
            sed -n 3,20p "$out/$1.memory.txt"
            # The sizes of what the graphics driver holds, and how often each occurs.
            vmmap --wide $id > "$out/$1.regions.txt" 2>/dev/null
            grep '^IOAccelerator' "$out/$1.regions.txt" | grep -o '\[ *[0-9.]*[KMG]' | tr -d '[ ' | sort | uniq -c | sort -rn | head -15
        fi
        echo "$1: still running"
        # As from the menu, so that it closes properly.
        osascript -e 'with timeout of 5 seconds' -e 'tell application id "com.sanderlingbrowser.Sanderling" to quit' -e 'end timeout' 2>> "$out/$1.log"
        for _ in 1 2 3 4 5 6 7 8 9 10; do kill -0 $id 2>/dev/null || break; sleep 0.5; done
        if kill -0 $id 2>/dev/null; then
            echo "$1: did not quit within 5 seconds" | tee -a "$out/$1.log"
            stacks $id "$out/$1.sample.txt"
            for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do kill -0 $id 2>/dev/null || break; sleep 1; done
            kill -0 $id 2>/dev/null && echo "$1: not after 25 seconds either" && kill -9 $id
        fi
    else
        wait $id
        echo "$1: ENDED BY ITSELF with code $?" | tee -a "$out/$1.log"
        failed=1
    fi
}

screencapture -x "$out/desktop.png"
look article 8 "file://$root/pages/article.html"
# Machines without a graphics card for OpenGL draw on the processor: slower, and with more memory.
grep -hoE 'Renderer: .*|renderer.*GL.*' "$out/article.log" | head -3
# The video and the drawing next to it take more than a fifth of the middle. The screens of GitHub's
# Macs with Intel processors are larger, 1920x1080 and not 1024x768: 15 %, and 10 % without the video.
[ "$(uname -m)" = arm64 ] && part=20 || part=13
look video 10 "file://$out/video.html" $part
look wikipedia 12 https://en.wikipedia.org/wiki/Sanderling
look cnn 15 https://www.cnn.com/
look github 12 https://github.com/servo/servo
look webgl 12 https://get.webgl.org/
look ridearoundsf 30 https://ridearoundsf.com/
look youtube 20 'https://www.youtube.com/watch?v=aqz-KE-bpKQ'

# A link from another program, first when the browser does not run, then when it does.
data="$HOME/Library/Application Support/Sanderling"
program="$app/Contents/MacOS/sanderling"
windows() { # how many windows the first process with the name has
    osascript -e 'tell application "System Events" to count windows of (every process whose name is "sanderling")' 2>&1 | head -1
}
# Those of the pages do not count: their parent is a browser.
processes() { ps -axo pid=,ppid=,ucomm= | awk '$3 == "sanderling" { is[$1]; parent[$1] = $2 } END { for (id in is) if (!(parent[id] in is)) n++; print n + 0 }'; }
is() { # what, wanted, found
    if [ "$2" = "$3" ]; then echo "$1: yes"; else echo "$1: NO, $3 instead of $2"; failed=1; fi
}
pkill -x sanderling; sleep 1
rm -rf "$data"
# Without the variable, which `open` does not pass on, this start could count as a user (src/usage.rs).
open --env CI=true -a "$app" https://example.com/ && sleep 8 && screencapture -x "$out/link-first.png"
open -a "$app" https://example.org/ && sleep 5 && screencapture -x "$out/link-second.png"
is "a second link stays in one process" 1 "$(processes)"
# Started by its path, as scripts do.
"$program" https://example.net/ > "$out/handed.log" 2>&1 &
sleep 4
is "a second start hands over its link" 1 "$(processes)"
echo "windows: $(windows)"
# System Events may not press keys on every machine, so this only says how it went.
osascript -e 'tell application id "com.sanderlingbrowser.Sanderling" to activate' \
    -e 'delay 1' -e 'tell application "System Events" to keystroke "n" using command down' 2>&1
sleep 3
echo "windows after Command+N: $(windows)"
osascript -e 'tell application "System Events" to keystroke "n" using {command down, shift down}' 2>&1
sleep 5
echo "windows after Command+Shift+N: $(windows), processes $(processes)"
screencapture -x "$out/private.png"
osascript -e 'with timeout of 5 seconds' -e 'tell application id "com.sanderlingbrowser.Sanderling" to quit' -e 'end timeout' 2>&1
pkill -x sanderling; sleep 2
# One that is in the middle of a picture ends after it.
for _ in $(seq 30); do pgrep -x sanderling > /dev/null || break; sleep 1; done
echo "session kept after quitting: $(ls "$data" | tr '\n' ' ')"
# A private one of its own leaves nothing behind.
rm -rf "$data"
"$program" --private https://example.com/ > "$out/private.log" 2>&1 &
sleep 6
is "a private window opens" 1 "$(processes)"
pkill -x sanderling; sleep 2
echo "left behind by the private window: $(find "$data" -type f 2>/dev/null | head -5 | tr '\n' ' ')"

python3 "$root/packaging/macos/colours.py" "$out"/*.png | tee "$out/colours.txt"
exit $failed
