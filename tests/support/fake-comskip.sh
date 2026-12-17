#!/bin/sh
# A stand-in comskip for the tests (DVR_COMSKIP_PATH): writes its arguments beside the video,
# then acts on the video's name. "fail" exits 1, "slow" outlives the timeout, "clean" finds no
# commercials, and anything else writes an .edl next to the video.
for argument in "$@"; do video="$argument"; done
printf '%s\n' "$@" > "$video.args"
case "$video" in
    *fail*) echo "comskip failed" >&2; exit 1 ;;
    *slow*) sleep 30 ;;
    *clean*) exit 0 ;;
esac
printf '1.00\t120.00\t0\n' > "${video%.*}.edl"
