#!/bin/sh

BIN=${BIN:-target/release}
BIN=$(cd "$BIN" && pwd)
STATE=${STATE:-/tmp/sky-e2e}
PORT=${PORT:-18080}
TLS_PORT=${TLS_PORT:-18443}
BASE=127.0.0.1:$PORT
PA=e2ea-password-1
PB=e2eb-password-1
FAILS=0

pass() { echo "PASS $*"; }
fail() { echo "FAIL $*"; FAILS=$((FAILS + 1)); }
check() {
    name=$1; shift
    if "$@"; then pass "$name"; else fail "$name"; fi
}
jget() {
    printf '%s' "$1" | python3 -c "import json,sys; d=json.load(sys.stdin); print($2)"
}
pids_of() {
    uid=$(id -u "$1" 2>/dev/null) || return 0
    for d in /proc/[0-9]*; do
        [ "$(stat -c %u "$d" 2>/dev/null)" = "$uid" ] || continue
        if [ -n "$2" ]; then [ "$(cat "$d/comm" 2>/dev/null)" = "$2" ] || continue; fi
        echo "${d#/proc/}"
    done
}
kill_user() {
    for p in $(pids_of "$1" "$3"); do kill -"${2:-TERM}" "$p" 2>/dev/null; done
}
probe() { "$BIN/skylight-probe" --base $BASE "$@"; }
as_user() {
    u=$1; shift
    h=$(getent passwd "sky-$u" | cut -d: -f6)
    setpriv --reuid="sky-$u" --regid="sky-$u" --init-groups env HOME="$h" DISPLAY=":$(cat "$STATE/display-$u")" XAUTHORITY="$h/.Xauthority" \
        PULSE_SERVER="unix:$h/.skylight-pulse" "$@"
}

stale_servers() {
    for d in /proc/[0-9]*; do
        [ "$(cat "$d/comm" 2>/dev/null)" = skylight ] || continue
        tr '\0' ' ' < "$d/cmdline" 2>/dev/null | grep -Eq -- "--bind 127.0.0.1:($PORT|$TLS_PORT)" && echo "${d#/proc/}"
    done
}

bg_as_user() {
    u=$1; shift
    h=$(getent passwd "sky-$u" | cut -d: -f6)
    setpriv --reuid="sky-$u" --regid="sky-$u" --init-groups env HOME="$h" DISPLAY=":$(cat "$STATE/display-$u")" \
        XAUTHORITY="$h/.Xauthority" "$@" > /dev/null 2>&1 &
    LOAD=$!
}

cleanup() {
    for p in $SERVER_PID $TLS_PID $(stale_servers); do kill "$p" 2>/dev/null; done
    sleep 1
    for u in e2ea e2eb; do
        kill_user "sky-$u" KILL
        userdel "sky-$u" 2>/dev/null
    done
    rm -rf "$STATE"
}

cleanup
mkdir -p "$STATE/bin"
cp "$BIN/skylight-pattern" "$STATE/bin/"
chmod 755 "$STATE" "$STATE/bin"
SKYLIGHT_PASSWORD=$PA "$BIN/skylight" user add e2ea --users "$STATE/users" >/dev/null
SKYLIGHT_PASSWORD=$PB "$BIN/skylight" user add e2eb --users "$STATE/users" >/dev/null

setsid "$BIN/skylight" serve --tls off --bind $BASE --state-dir "$STATE" --admin e2ea \
    --max-sessions 4 --memory-mb 1024 --pids-max 256 --cpu-percent 150 \
    > "$STATE/server.log" 2>&1 < /dev/null &
SERVER_PID=$!
for i in $(seq 50); do curl -fs "http://$BASE/healthz" >/dev/null && break; sleep 0.1; done

echo "== session start, typing into xterm"
OUT=$(probe --user e2ea --password $PA --seconds 3 stream)
check "first connection receives frames" [ "$(jget "$OUT" 'd["initial_frames"] > 0')" = True ]
OUT=$(probe --user e2ea --password $PA e2e --text "echo started >/dev/null
")
DISPLAY_A=$(jget "$OUT" 'd["hello"]["display"]')
echo "$DISPLAY_A" > "$STATE/display-e2ea"
check "hello names a display" [ -n "$DISPLAY_A" ]
MARK=/tmp/skylight-e2e-mark-$$
rm -f $MARK
OUT=$(probe --user e2ea --password $PA e2e --text "touch $MARK
")
echo "$OUT"
check "screen changed after typing" [ "$(jget "$OUT" 'd["frames_after_typing"] > 0')" = True ]
sleep 0.5
check "typed command created the file" [ -f $MARK ]
check "file is owned by the session account" [ "$(stat -c %U $MARK 2>/dev/null)" = sky-e2ea ]
rm -f $MARK

echo "== shift / punctuation mapping"
OUT=$(probe --user e2ea --password $PA e2e --text "echo 'A-Z_~!@#\$%^&*()+{}|:\"<>?' > ~/keys.txt
")
sleep 0.5
H_A=$(getent passwd sky-e2ea | cut -d: -f6)
check "shifted characters arrive intact" [ "$(cat "$H_A/keys.txt" 2>/dev/null)" = 'A-Z_~!@#$%^&*()+{}|:"<>?' ]

echo "== reconnect keeps the session"
PID1=$(pids_of sky-e2ea Xvfb)
OUT=$(probe --user e2ea --password $PA --seconds 1 stream)
PID2=$(pids_of sky-e2ea Xvfb)
R=1; [ -n "$PID1" ] && [ "$PID1" = "$PID2" ] && R=0
check "same Xvfb process after reconnect ($PID1)" [ $R = 0 ]

echo "== resize"
OUT=$(probe --user e2ea --password $PA resize --size 1600x900)
echo "$OUT"
check "frames arrive at 1600x900" [ "$(jget "$OUT" 'd["ok"]')" = True ]
probe --user e2ea --password $PA resize --size 1280x720 >/dev/null

echo "== clipboard"
(sleep 3.5; as_user e2ea timeout 3 xclip -o -selection clipboard > "$STATE/clip.out" 2>&1) &
BG=$!
OUT=$(probe --user e2ea --password $PA clip --seconds 6 --text "from-browser-$$")
wait $BG
GOT=$(cat "$STATE/clip.out")
echo "  xclip read: $GOT"
check "browser -> desktop clipboard" [ "$GOT" = "from-browser-$$" ]
(sleep 1.5; printf 'from-desktop-%s' $$ | as_user e2ea timeout 5 xclip -i -selection clipboard -loops 1) &
BG=$!
OUT=$(probe --user e2ea --password $PA clip --seconds 4 --text "")
check "desktop -> browser clipboard" [ "$(jget "$OUT" '"from-desktop-'$$'" in d["clipboard_from_session"]')" = True ]
wait $BG

echo "== files"
JAR=$STATE/jar
curl -s -c $JAR -H 'content-type: application/json' -d "{\"user\":\"e2ea\",\"password\":\"$PA\"}" "http://$BASE/api/login" >/dev/null
head -c 3000000 /dev/urandom > "$STATE/blob"
R=$(curl -s -b $JAR -H 'x-skylight: 1' --data-binary @"$STATE/blob" "http://$BASE/api/files/upload?name=blob.bin")
echo "$R"
check "upload saved" [ -f "$H_A/Uploads/blob.bin" ]
check "upload owned by session account" [ "$(stat -c %U "$H_A/Uploads/blob.bin")" = sky-e2ea ]
curl -s -b $JAR "http://$BASE/api/files/download?name=Uploads/blob.bin" -o "$STATE/blob.back"
check "download matches upload" cmp -s "$STATE/blob" "$STATE/blob.back"
check "listing shows the file" sh -c "curl -s -b $JAR http://$BASE/api/files | grep -q Uploads/blob.bin"
check "upload without x-skylight header refused" [ "$(curl -s -o /dev/null -w %{http_code} -b $JAR --data-binary x "http://$BASE/api/files/upload?name=x")" = 403 ]
check "path traversal refused" [ "$(curl -s -o /dev/null -w %{http_code} -b $JAR "http://$BASE/api/files/download?name=../../../etc/passwd")" = 400 ]
as_user e2ea ln -sf /etc/shadow "$H_A/shadow-link"
check "symlink to /etc/shadow not readable" [ "$(curl -s -o /dev/null -w %{http_code} -b $JAR "http://$BASE/api/files/download?name=shadow-link")" = 404 ]
check "files API needs login" [ "$(curl -s -o /dev/null -w %{http_code} "http://$BASE/api/files")" = 401 ]

echo "== second user, isolation"
OUT=$(probe --user e2eb --password $PB --seconds 2 stream)
OUT=$(probe --user e2eb --password $PB e2e --text "id > ~/id.txt; ls $H_A > ~/peek.txt 2>&1
")
H_B=$(getent passwd sky-e2eb | cut -d: -f6)
DISPLAY_B=$(jget "$OUT" 'd["hello"]["display"]')
echo "$DISPLAY_B" > "$STATE/display-e2eb"
sleep 0.5
check "users get different displays ($DISPLAY_A, $DISPLAY_B)" [ "$DISPLAY_A" != "$DISPLAY_B" ]
check "users get different uids" [ "$(id -u sky-e2ea)" != "$(id -u sky-e2eb)" ]
R=1; [ "$(stat -c %a "$H_A")" = 700 ] && [ "$(stat -c %a "$H_B")" = 700 ] && R=0
check "home directories are 0700" [ $R = 0 ]
check "user b runs as sky-e2eb" grep -q 'sky-e2eb' "$H_B/id.txt"
check "user b cannot list user a's home" grep -q 'Permission denied' "$H_B/peek.txt"
CG=/sys/fs/cgroup/skylight/e2ea-$DISPLAY_A
check "cgroup memory.max = 1 GiB" [ "$(cat $CG/memory.max)" = 1073741824 ]
check "cgroup pids.max = 256" [ "$(cat $CG/pids.max)" = 256 ]
check "cgroup cpu.max = 150%" [ "$(cat $CG/cpu.max)" = "150000 100000" ]
check "session processes are in the cgroup" grep -q "$(pids_of sky-e2ea Xvfb)" $CG/cgroup.procs
setpriv --reuid=sky-e2ea --regid=sky-e2ea --init-groups sh -c 'sleep 1; for i in $(seq 400); do sleep 20 & done 2>/dev/null; sleep 3' &
SP=$!
echo $SP > $CG/cgroup.procs
sleep 3
NS=$(pids_of sky-e2ea sleep | wc -l)
echo "  sleeps started: $NS, pids.current: $(cat $CG/pids.current), pids.events: $(cat $CG/pids.events)"
R=1; [ "$NS" -lt 400 ] && [ "$(cat $CG/pids.current)" -le 256 ] && R=0
check "fork bomb capped by pids.max" [ $R = 0 ]
kill_user sky-e2ea TERM sleep; wait $SP 2>/dev/null

echo "== admin"
JB=$STATE/jarb
curl -s -c $JB -H 'content-type: application/json' -d "{\"user\":\"e2eb\",\"password\":\"$PB\"}" "http://$BASE/api/login" >/dev/null
check "non-admin gets 403" [ "$(curl -s -o /dev/null -w %{http_code} -b $JB "http://$BASE/api/admin/sessions")" = 403 ]
R=$(curl -s -b $JAR "http://$BASE/api/admin/sessions")
echo "$R" | python3 -c "import json,sys; d=json.load(sys.stdin); [print(' ', s['user'], ':'+str(s['display']), s['stats']) for s in d['sessions']]"
check "admin sees both sessions" [ "$(jget "$R" 'len(d["sessions"])')" = 2 ]
check "admin sees cgroup memory" [ "$(jget "$R" 'all(s["stats"]["memory_bytes"] > 0 for s in d["sessions"])')" = True ]
R=$(curl -s -b $JAR -H 'x-skylight: 1' -H 'content-type: application/json' -d '{"user":"e2eb"}' "http://$BASE/api/admin/terminate")
sleep 1
check "admin terminate ends user b's processes" [ -z "$(pids_of sky-e2eb)" ]
check "terminated session's cgroup removed" [ ! -d /sys/fs/cgroup/skylight/e2eb-$DISPLAY_B ]

echo "== audio"
as_user e2ea pactl load-module module-sine sink=skylight frequency=440 >/dev/null
OUT=$(probe --user e2ea --password $PA audio --seconds 3)
echo "$OUT"
check "opus audio received and decodes to ~440 Hz" [ "$(jget "$OUT" 'd["packets"] > 100 and abs(d["estimated_hz"] - 440) < 15')" = True ]
as_user e2ea pactl unload-module module-sine 2>/dev/null

echo "== measurements (display :$DISPLAY_A, 1280x720)"
measure() {
    o=$(probe --user e2ea --password $PA --settings "{\"t\":\"settings\",\"mode\":\"$2\"}" --seconds $3 stream)
    echo "MEASURE $1 mode=$2 $o"
}
latency() {
    o=$(probe --user e2ea --password $PA --settings "{\"t\":\"settings\",\"mode\":\"$1\"}" --samples 30 latency)
    echo "MEASURE latency mode=$1 $o"
}
for m in tiles hybrid video; do latency $m; done
measure idle tiles 5

bg_as_user e2ea xterm -geometry 120x45+600+20 -e sh -c 'while :; do ls -l /usr/bin; done'
sleep 2
for m in tiles hybrid video; do measure scrolling-text $m 10; done
kill $LOAD; sleep 1

bg_as_user e2ea "$STATE/bin/skylight-pattern" 1280 720 30
sleep 2
for m in tiles hybrid video; do measure fullscreen-motion $m 10; done
kill $LOAD; sleep 1

bg_as_user e2ea "$STATE/bin/skylight-pattern" 480 360 30
sleep 2
for m in tiles hybrid video; do measure small-video-window $m 10; done
kill $LOAD; sleep 1

echo "== login hardening"
for i in 1 2 3 4 5; do curl -s -o /dev/null -H 'content-type: application/json' -d '{"user":"e2eb","password":"wrong-pass"}' "http://$BASE/api/login"; done
check "6th bad login is rate limited" [ "$(curl -s -o /dev/null -w %{http_code} -H 'content-type: application/json' -d '{"user":"e2eb","password":"wrong-pass"}' "http://$BASE/api/login")" = 429 ]
check "websocket from another origin refused" [ "$(curl -s -o /dev/null -w %{http_code} -b $JAR -H 'Origin: http://evil.example' -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' "http://$BASE/ws")" = 403 ]

echo "== HTTPS with generated certificate"
setsid "$BIN/skylight" serve --tls self-signed --bind 127.0.0.1:$TLS_PORT --state-dir "$STATE" > "$STATE/tls.log" 2>&1 < /dev/null &
TLS_PID=$!
for i in $(seq 50); do curl -kfs "https://127.0.0.1:$TLS_PORT/healthz" >/dev/null && break; sleep 0.1; done
check "https /healthz" sh -c "curl -kfs https://127.0.0.1:$TLS_PORT/healthz | grep -q ok"
check "certificate key is 0600" [ "$(stat -c %a "$STATE/key.pem")" = 600 ]
check "login cookie is Secure under TLS" sh -c "curl -ks -D - -o /dev/null -H 'content-type: application/json' -d '{\"user\":\"e2ea\",\"password\":\"$PA\"}' https://127.0.0.1:$TLS_PORT/api/login | grep -i set-cookie | grep -q Secure"
check "CSP header present" sh -c "curl -ks -D - -o /dev/null https://127.0.0.1:$TLS_PORT/ | grep -qi content-security-policy"

echo "== idle timeout"
kill $TLS_PID $SERVER_PID
sleep 1
check "server shutdown ends sessions" [ -z "$(pids_of sky-e2ea)" ]
setsid "$BIN/skylight" serve --tls off --bind $BASE --state-dir "$STATE" --idle-timeout 5 > "$STATE/server2.log" 2>&1 < /dev/null &
SERVER_PID=$!
for i in $(seq 50); do curl -fs "http://$BASE/healthz" >/dev/null && break; sleep 0.1; done
probe --user e2ea --password $PA --seconds 1 stream >/dev/null
check "session running after disconnect" [ -n "$(pids_of sky-e2ea Xvfb)" ]
sleep 18
check "session reaped after idle timeout" [ -z "$(pids_of sky-e2ea Xvfb)" ]

cleanup
echo "== $FAILS failures"
[ $FAILS -eq 0 ]
