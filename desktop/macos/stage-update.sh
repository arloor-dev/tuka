#!/bin/sh
# Stage the verified DMG's app without opening Finder or modifying the installed app.
set -eu
dmg=$1
destination=$2
mountpoint=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/tuka-update.XXXXXXXX")
mounted=false
cleanup() {
  if [ "$mounted" = true ]; then
    /usr/bin/hdiutil detach "$mountpoint" || /usr/bin/hdiutil detach -force "$mountpoint" || exit 1
  fi
  if [ -d "$mountpoint" ]; then /bin/rmdir "$mountpoint"; fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
/usr/bin/hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$mountpoint" "$dmg"
mounted=true
app="$mountpoint/Tuka.app"
if [ -L "$app" ] || [ ! -f "$app/Contents/Info.plist" ] || [ ! -f "$app/Contents/MacOS/tuka" ] || [ ! -x "$app/Contents/MacOS/tuka" ]; then
  echo 'DMG 中未找到有效的 Tuka.app' >&2
  exit 1
fi
/usr/bin/ditto "$app" "$destination"
