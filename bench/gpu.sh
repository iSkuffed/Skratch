#!/bin/sh
# gpu.sh <binary>: Skratch in a headless gamescope (real GPU): CPU idle, playing on the track list, playing on Now playing
B=${BENCH:-$HOME/skratch-bench}; H=$(dirname "$0")
(env -u DISPLAY -u WAYLAND_DISPLAY SKRATCH_DATA_DIR=$B/data gamescope --backend headless -W 1400 -H 900 -w 1400 -h 900 -- dbus-run-session -- $1 > $B/gs.log 2>&1 &)
sleep 8
for p in $(pgrep -x skratch); do grep -qz "SKRATCH_DATA_DIR=$B/data" /proc/$p/environ && S=$p; done
export DISPLAY=$(tr '\0' '\n' < /proc/$S/environ | grep ^DISPLAY= | cut -d= -f2)
xdotool windowfocus $(xdotool search --name Skratch | head -1) 2>/dev/null
echo "== idle"; python3 -I $H/threads.py $S | head -2; awk '/^Pss:/{s+=$2} END{print "PSS MB idle:", s/1024}' /proc/$S/smaps_rollup
xdotool mousemove 77 100 click 1; sleep 2; xdotool mousemove 500 212 click 1; sleep 3
M=$(pgrep -P $S -x mpv)
echo "== playing, All tracks"; python3 -I $H/threads.py $S $M | head -3
xdotool mousemove 88 220 click 1; sleep 3
echo "== playing, Now playing"; python3 -I $H/threads.py $S $M | head -3
awk '/^Pss:/{s+=$2} END{print "PSS MB, Skratch + mpv:", s/1024}' /proc/$S/smaps_rollup /proc/$M/smaps_rollup
kill $S
