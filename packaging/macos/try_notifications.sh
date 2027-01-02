#!/bin/sh
# Tries notifications/examples/try_system.rs in an app of its own. Build
# it with the feature `quiet`, as nobody can answer macOS. Only for machines that nobody uses. usage: try_notifications.sh PROGRAM PICTURES
set -u
pictures=$2
mkdir -p "$pictures"
app=$HOME/Applications/NotificationTest.app
mkdir -p "$app/Contents/MacOS"
cp "$1" "$app/Contents/MacOS/sanderling"
here=$(cd "$(dirname "$0")" && pwd)
cp "$here/Info.plist" "$app/Contents/Info.plist"
plutil -replace CFBundleIdentifier -string com.sanderlingbrowser.NotificationTest "$app/Contents/Info.plist"
plutil -replace CFBundleName -string NotificationTest "$app/Contents/Info.plist"
plutil -remove CFBundleURLTypes "$app/Contents/Info.plist"
plutil -remove CFBundleIconFile "$app/Contents/Info.plist"
codesign --force --sign - "$app"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$app"

# GitHub's machines have it switched off, and then nobody asks or shows anything.
if ! pgrep -x NotificationCenter > /dev/null; then
  plist=$(ls /System/Library/LaunchAgents/*otificationcenter* /System/Library/LaunchAgents/*NotificationCenter* 2> /dev/null | head -1)
  echo "Starting $plist"
  launchctl print-disabled "gui/$(id -u)" | grep -i notification
  launchctl enable "gui/$(id -u)/com.apple.notificationcenterui"
  launchctl enable "gui/$(id -u)/com.apple.notificationcenterui.agent"
  sudo launchctl bootstrap "gui/$(id -u)" "$plist" || launchctl load -w "$plist"
  launchctl list | grep -i notification
  sleep 3
  pgrep -x NotificationCenter > /dev/null || open /System/Library/CoreServices/NotificationCenter.app
  sleep 2
fi

open -n --stdout "$pictures/out.txt" --stderr "$pictures/err.txt" "$app"

# The log is easier to get at than the files.
shoot() {
  screencapture -x "$pictures/$1.png"
  sips -Z 1000 -s format jpeg -s formatOptions 50 "$pictures/$1.png" --out "$pictures/$1.jpg" > /dev/null
  echo "PICTURE $1 $(base64 -i "$pictures/$1.jpg" | tr -d '\n')"
}
sleep 6
shoot shown
for i in $(seq 30); do pgrep -f NotificationTest.app > /dev/null || break; sleep 2; done
cat "$pictures/out.txt" "$pictures/err.txt"
grep -q "All is well" "$pictures/out.txt"
