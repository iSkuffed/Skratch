#!/bin/sh
# Makes the benchmark library: 200 artists x 10 albums x 10 tracks = 20,000 tagged 3-second MP3s,
# with a 600x600 cover.jpg in every album folder. Needs ffmpeg; takes a few minutes, about 1 GB.
set -e
BENCH=${BENCH:-$HOME/skratch-bench}
mkdir -p "$BENCH/music"
ffmpeg -loglevel error -y -f lavfi -i "sine=frequency=330:duration=3" -ac 1 -b:a 64k "$BENCH/base.mp3"
artist() {
  a=$1
  for b in 0 1 2 3 4 5 6 7 8 9; do
    d="$BENCH/music/Artist $a/Album $a-$b"; mkdir -p "$d"
    c=$(printf '%02x%02x%02x' $(( (a*37+b*11)%256 )) $(( (a*91+b*53)%256 )) $(( (a*13+b*197)%256 )))
    ffmpeg -loglevel error -y -f lavfi -i "color=c=0x$c:s=600x600,noise=alls=40:allf=t" -frames:v 1 -q:v 4 "$d/cover.jpg"
    for t in 0 1 2 3 4 5 6 7 8 9; do
      ffmpeg -loglevel error -y -i "$BENCH/base.mp3" -c copy -id3v2_version 3 \
        -metadata artist="Artist $a" -metadata album_artist="Artist $a" -metadata album="Album $a-$b" \
        -metadata title="Song $t of album $a-$b" -metadata track="$((t+1))/10" \
        -metadata date="$((1970 + (a+b)%55))" -metadata genre="Genre $((a%20))" "$d/$((t+1)) Song $t.mp3"
    done
  done
}
for a in $(seq 0 199); do artist "$a" & [ $((a % 8)) -eq 7 ] && wait; done
wait
find "$BENCH/music" -name '*.mp3' | wc -l
