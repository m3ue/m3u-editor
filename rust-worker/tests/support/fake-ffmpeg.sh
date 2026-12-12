#!/bin/sh
# A stand-in ffmpeg for the DVR tests (DVR_FFMPEG_PATH): joins the files its concat list
# (`-i <list>`) names into the output (the last argument), writing its arguments beside the
# output. A list naming a "broken" segment fails, as ffmpeg would on a segment it can't read.
# `-version` (System Health) prints a version line and writes nothing.
if [ "$1" = "-version" ]; then
    echo "ffmpeg version 7.1-fake Copyright (c) the FFmpeg developers"
    exit 0
fi
list=""
previous=""
for argument in "$@"; do
    [ "$previous" = "-i" ] && list="$argument"
    previous="$argument"
    output="$argument"
done
printf '%s\n' "$@" > "$output.args"
if grep -q broken "$list"; then
    echo "Invalid data found when processing input" >&2
    exit 1
fi
: > "$output"
sed -e "s/^file '//" -e "s/'\$//" "$list" | while IFS= read -r segment || [ -n "$segment" ]; do
    cat "$segment" >> "$output"
done
