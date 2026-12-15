# Skylight

A Linux desktop in a browser tab. The server starts a private X desktop (Xvfb, Openbox,
your applications) for each account, streams the screen to a plain web page over one
WebSocket, and injects keyboard and mouse input back into it. The browser needs nothing
installed: the client is one HTML page, one script and one stylesheet, served by the same
binary.

![Skylight in headless Edge: xterm with typed commands, xclock, an animation window, stats overlay](docs/screenshot.png)

The screenshot is real: headless Microsoft Edge (driven by Playwright) logged in to the
server running in WSL2, typed the commands into the canvas, and the remote xterm ran them
as the session account `sky-demo`. The animation window is `skylight-pattern` (a test
program in this repo); because it keeps a large area changing, hybrid mode switched to
H.264 and the overlay shows `mode video`, 28 fps, about 390 kbit/s.

## What works

All of the following was run and checked by `tests/e2e.sh` (43 checks, 0 failures on the
last run) or in the browser, on Ubuntu 24.04 under WSL2:

- one desktop per account, each with its own Linux user (`sky-<name>`), home directory
  (mode 0700), X display, X authority cookie and cgroup (memory, pids and CPU limits)
- MIT-SHM screen capture with XDAMAGE change notification, 64x64 tile diffing,
  per-tile choice of solid colour, palette PNG or JPEG, and a later lossless/high quality
  pass over JPEG tiles once they stop changing
- H.264 (OpenH264, Baseline profile) decoded in the browser with WebCodecs
- three stream modes, switchable live: `tiles`, `video`, and `hybrid` (tiles normally,
  H.264 while large parts of the screen keep changing)
- adaptive JPEG quality and H.264 bitrate from acknowledgement round trips, acked
  throughput and how often the sender was blocked
- keyboard with keysym mapping (shifted punctuation, Ctrl/Alt combinations, AltGr,
  characters not on the US keymap via spare keycodes), mouse buttons, wheel (including
  horizontal), all through XTEST
- clipboard both ways (XFIXES selection events; the server owns CLIPBOARD and PRIMARY for
  text coming from the browser)
- the remote screen follows the browser window size (RandR on Xvfb)
- audio: PulseAudio per session, captured and encoded to Opus (48 kHz stereo, 20 ms
  frames, 96 kbit/s), played with WebCodecs AudioDecoder and Web Audio
- file upload and download into the session's home directory, performed by helper
  processes running as the session user
- sessions survive reconnects and browser reloads; idle sessions (no viewer) are ended
  after a timeout
- admin page listing sessions with live cgroup memory/pids/CPU numbers and a terminate
  button
- HTTPS with a self-signed certificate generated on first start, or plain HTTP behind a
  reverse proxy
- login with Argon2id password hashes, rate limiting, HttpOnly SameSite=Strict cookie,
  Origin check on the WebSocket, strict Content-Security-Policy

## Measured numbers

Machine: 28-core desktop CPU, 16 GB RAM given to WSL2, Ubuntu 24.04, Linux
6.18-microsoft-standard. Client and server on the same machine (loopback), so these are
encoder/pipeline numbers, not network numbers. Screen 1280x720, frame clock 30 fps,
default settings (JPEG quality 70 with adaptive control, H.264 ceiling 6 Mbit/s). Measured
by `skylight-probe`, a headless WebSocket client that acknowledges every frame like the
browser does, over 10 seconds per row. Source of every number: the `MEASURE` lines that
`tests/e2e.sh` prints.

| Scene | Mode | fps | Mbit/s | KB/frame | server encode ms (median / p90) | What was sent |
|---|---|---|---|---|---|---|
| xterm scrolling `ls -l /usr/bin` in a loop, 120x45 window | tiles | 14.1 | 4.69 | 40.6 | 6.6 / 7.7 | 59 changed tiles/frame: 92% palette PNG, 5% solid, 2% JPEG |
| same | hybrid | 14.6 | 1.80 | 15.0 | 28.9 / 33.1 | switched to H.264 (146 video frames) |
| same | video | 13.4 | 1.73 | 15.8 | 28.6 / 33.3 | H.264 |
| full-screen animation (1280x720 window, every pixel changes every frame) | tiles | 29.9 | 21.95 | 89.6 | 7.0 / 8.2 | JPEG, 12 merged row images per frame |
| same | hybrid | 30.0 | 1.44 | 5.9 | 17.1 / 18.9 | H.264 |
| same | video | 30.0 | 1.43 | 5.8 | 16.3 / 17.9 | H.264 |
| 480x360 animation window on the desktop | tiles | 30.0 | 6.06 | 24.6 | 4.9 / 5.7 | JPEG, 7 merged row images per frame |
| same | hybrid | 30.0 | 0.40 | 1.6 | 10.2 / 11.1 | H.264 |
| same | video | 30.0 | 0.40 | 1.6 | 10.1 / 11.4 | H.264 |

The scrolling xterm produced only about 14 screen updates per second in every mode, so
that row is limited by the scrolling program, not by the stream.

Keypress to first updated frame (probe sends a key, waits for the next frame; 30 samples
each, xterm focused):

| Mode | median | p90 | max |
|---|---|---|---|
| tiles | 10.7 ms | 13.9 ms | 47.2 ms |
| hybrid (stays in tiles for typing) | 10.3 ms | 13.1 ms | 48.8 ms |
| video | 14.6 ms | 41.9 ms | 43.4 ms |

This includes xterm's own redraw and the wait for the next slot of the 30 fps frame clock
(up to 33 ms).

Other measured values:

- idle desktop: 0 frames and 0 bytes over 5 seconds after the initial picture (the
  initial full picture of the 1280x720 desktop was 58 KB in 2 frames)
- audio: 440 Hz test tone from PulseAudio `module-sine` arrived as 48.6 Opus packets per
  second (97.9 kbit/s) and decoded back to a tone measured at 440.1 Hz (zero-crossing
  estimate), see the
  `== audio` section of the test output
- browser side (headless Edge, screenshot run, 1440x860 screen, 960x540 animation
  window, numbers from the client's own overlay counters averaged over 8 s): tiles 27 fps
  at 13.6 Mbit/s with 2.0 ms decode+draw per frame; hybrid 28 fps at 0.79 Mbit/s,
  all frames through H.264; video 28 fps at 0.78 Mbit/s with 0.7 ms per frame. The
  headless browser renders without a GPU, so these are lower bounds for a real browser.

What the numbers say: for text, tiles are both sharp and cheap (most changed tiles are
small palette PNGs); for moving pictures the tile codec costs about 15 times the
bandwidth of H.264 at the same frame rate, but needs less than half the server CPU time
per frame. Hybrid mode gets the H.264 bandwidth when it matters and keeps text lossless
otherwise.

## Architecture

```
browser (static/app.js)                       skylight serve (Rust, tokio + axum)
 canvas, WebCodecs, Web Audio   <-- WSS -->    login, cookies, rate limit, static files
        |                                        |
        | JSON: input, acks, settings            | per connection: viewer thread
        | binary: tiles, H.264, Opus, cursor     |   XConn: MIT-SHM capture, XDAMAGE,
                                                 |          XTEST input, XFIXES clipboard
                                                 |          and cursor, RandR resize
                                                 |   tiles.rs / video.rs / adaptive.rs
                                                 |   audio.rs: parec -> Opus
                                                 |
                                                 | SessionManager: one desktop per user,
                                                 |   viewers count, idle reaper
                                                 v
                              sky-<user>: Xvfb :N, Openbox, PulseAudio, apps
                              (own uid/gid, own process groups, own cgroup)
```

Source map:

| File | Purpose |
|---|---|
| `src/main.rs` | CLI: `serve`, `user add`, `user list` |
| `src/server.rs` | HTTP routes, login, WebSocket, admin API, TLS certificate |
| `src/session.rs` | session registry, display allocation, viewer counting, idle reaping |
| `src/desktop.rs` | Linux accounts, cgroups, spawning Xvfb/WM/PulseAudio/apps as the user |
| `src/xconn.rs` | the X11 connection used for capture, input, clipboard, cursor, resize |
| `src/viewer.rs` | per-connection loop: frame clock, flow control, mode switching |
| `src/tiles.rs` | tile diffing, classification and encoding |
| `src/video.rs` | BGRX to I420 conversion and OpenH264 encoding |
| `src/adaptive.rs` | quality and bitrate control |
| `src/audio.rs` | PulseAudio capture and Opus encoding |
| `src/keymap.rs` | browser key names to X keysyms and keycodes |
| `src/files.rs` | upload, download and listing as the session user |
| `src/protocol.rs` | wire format |
| `static/` | browser client and admin page |
| `src/bin/skylight-probe.rs` | headless test client (also does the measurements) |
| `src/bin/skylight-pattern.rs` | animated test window |
| `src/bin/skylight-snap.rs` | dumps a display to PNG |
| `tests/e2e.sh` | end-to-end test against real sessions |

### Why tiles plus JPEG/PNG, and why H.264 as well

Desktop screens are mostly flat colour and text. A tile with one colour is sent as 4
bytes. A tile with up to 48 colours is sent as an indexed PNG (1, 2, 4 or 8 bits per
pixel), which keeps text exact and is small. Everything else is JPEG, with horizontally
adjacent JPEG tiles merged into one image so the ~600 byte JPEG header is paid once per
run instead of once per tile. JPEG tiles that stay unchanged for 400 ms are re-sent at
quality 90, so a photo that was blurry while scrolling sharpens when it stops.

The browser decodes PNG and JPEG natively with `createImageBitmap`, so the tile path works
in any current browser. Its weakness is motion: every frame is coded independently. H.264
codes the difference to the previous frame and is 15 times smaller for the moving test
pattern. It is decoded with WebCodecs (available in Chromium browsers, and according to
their vendors in recent Safari and Firefox; only Edge was tried here); when
`VideoDecoder` is missing, the client offers only the tile mode.

Hybrid mode switches the whole stream: it watches the fraction of tiles that change per
captured frame, enters video when more than 10% changed in at least 5 of the last 10
frames, and goes back to tiles (with one full lossless refresh) after 15 frames with less
than 2% change or 500 ms without any change. Typing never triggers video; a single large
change such as opening a window does not either.

### Flow control and adaptation

Each frame carries a sequence number and the client acknowledges it after drawing. The
server keeps at most 2 frames unacknowledged; when the limit is reached, changes
accumulate and go out as one later frame, diffed against the last frame actually sent.
A slow link therefore gets fewer, larger updates instead of a growing queue.

Once a second `adaptive.rs` compares the smoothed send-to-ack time to the lowest one seen
recently and looks at how often a frame was ready but blocked. If congested it lowers JPEG
quality by 10 and the H.264 bitrate by a quarter; if clear it raises quality by 5 and
bitrate by 10%. PNG tiles are not affected. The client can also fix the quality from the
toolbar.

## Wire protocol

One WebSocket per viewer. Client to server: JSON text messages with a `t` field.

| `t` | Fields | Meaning |
|---|---|---|
| `key` | `down`, `key`, `code`, `altgr` | browser KeyboardEvent values |
| `move` | `x`, `y` | pointer position in screen pixels |
| `btn` | `b`, `down`, `x`, `y` | mouse button (browser numbering) |
| `wheel` | `dx`, `dy`, `x`, `y` | wheel steps |
| `resize` | `w`, `h` | requested screen size |
| `clip` | `text` | put text on the desktop clipboard |
| `ack` | `seq` | frame drawn |
| `ping` | `id` | round trip measurement |
| `settings` | `mode`, `quality` (0 = auto), `audio` | stream settings |
| `keyframe`, `refresh`, `release` | | request an IDR frame, a full tile refresh, release all held keys |

Server to client text messages: `hello` (user, display, size), `pong`, `clip`, `stats`
(once a second: mode, quality, bitrate, ack time, throughput), `error`.

Binary messages, little-endian:

```
FRAME  u8 1 | u32 seq | u16 width | u16 height | u32 encode_us | u16 count | count x tile
tile   u16 x | u16 y | u16 w | u16 h | u8 enc (0 solid, 1 png, 2 jpeg) | u32 len | bytes
CURSOR u8 2 | u16 xhot | u16 yhot | u16 w | u16 h | PNG (RGBA)
VIDEO  u8 3 | u32 seq | u16 width | u16 height | u32 encode_us | u8 keyframe | H.264 Annex B
AUDIO  u8 4 | u64 timestamp_us | Opus packet
```

HTTP API: `POST /api/login`, `POST /api/logout`, `GET /api/me`, `GET /api/files`,
`GET /api/files/download?name=`, `POST /api/files/upload?name=`,
`GET /api/admin/sessions`, `POST /api/admin/terminate`, `GET /healthz`.

## Security model

- The server runs as root because it creates accounts and cgroups and starts each desktop
  as its user. Everything that touches a session (Xvfb, window manager, PulseAudio, apps,
  file transfers) runs as `sky-<name>` after `setgroups`/`setgid`/`setuid`; the child
  checks that it cannot get root back before exec. Core dumps are disabled and open files
  limited per process.
- Each session lives in `/sys/fs/cgroup/skylight/<user>-<display>` with `memory.max`
  (default 2 GiB), `pids.max` (512) and `cpu.max` (200%). The test forks 400 processes in
  a session limited to 256 and checks that the kernel refused the rest. Terminating a
  session uses `cgroup.kill`, so nothing escapes by double-forking.
- X displays listen only on local sockets (`-nolisten tcp`) and require the session's
  random 128-bit MIT-MAGIC-COOKIE. Home directories are 0700; another session's user
  cannot list them (tested).
- File transfers run `find`/`cat`/`sh` as the session user, so permissions are the
  kernel's: a symlink in the home directory pointing at `/etc/shadow` is refused (tested).
  Names with `..`, leading `/`, hidden components or control characters are rejected.
- Passwords are stored as Argon2id PHC strings in a 0600 users file. Unknown users are
  verified against a dummy hash so timing does not reveal which names exist. After 5
  failures in 5 minutes per IP or per username, logins are refused with 429.
- Session tokens are 256-bit random values kept in memory; the cookie is HttpOnly,
  SameSite=Strict, and Secure when TLS is on. State-changing API calls also need an
  `x-skylight: 1` header; the WebSocket handshake must carry an Origin matching the Host.
- Pages are served with `Content-Security-Policy: default-src 'self'` (no inline script),
  `X-Frame-Options: DENY`, `no-referrer` and `no-store`.

What it does not protect against: a user who can run code in their session can use the
local machine's network and see other processes in `ps` (there are no PID or network
namespaces); Xvfb and the apps are not sandboxed beyond the Unix user and cgroup.

## Build, run, test

Requirements on the server (Ubuntu 24.04 package names):

```
apt install build-essential pkg-config libopus-dev xvfb openbox xterm xauth \
            x11-xserver-utils pulseaudio pulseaudio-utils
```

Build (tested with Rust 1.100; OpenH264 is compiled from source by its crate):

```
cargo build --release
```

Create a user and start the server (as root, for the per-user accounts and cgroups):

```
sudo ./target/release/skylight user add alice      # password from stdin or SKYLIGHT_PASSWORD
sudo ./target/release/skylight serve --admin alice
```

Open `https://<host>:8443/`. The certificate is generated into the state directory
(`/var/lib/skylight`) on first start; the browser will warn about it. To run behind a
reverse proxy that terminates TLS, use `--tls off --bind 127.0.0.1:8080 --trust-proxy`
and forward WebSocket upgrades on `/ws`. Your own certificate: `--tls files --cert C
--key K`. Other options: `skylight serve --help` (stream mode, frame rate, quality,
limits, idle timeout, apps to start, `--no-isolation` to run sessions as the server's own
user for development).

Tests:

```
cargo test --release --lib          # 67 unit tests: tiles, keymap, auth, sessions,
                                    # protocol, adaptive control, motion detector,
                                    # colour conversion, H.264 output, path validation
sudo BIN=target/release sh tests/e2e.sh   # real sessions, needs the packages above
                                          # plus xclip, curl, python3
```

`tests/e2e.sh` creates two test accounts, starts the server, and checks: frames arrive;
text typed through the protocol runs in the remote xterm and creates a file owned by the
session user; shifted punctuation arrives intact; reconnect keeps the same Xvfb; resize;
clipboard in both directions; upload/download round trip of 3 MB, refusal of path
traversal, symlinks and missing CSRF header; per-user isolation and cgroup limits; the
fork limit; admin listing and terminate; Opus audio decoding back to a 440 Hz tone; rate
limiting; cross-origin WebSocket refusal; HTTPS, key file mode, Secure cookie, CSP;
shutdown and idle reaping. Then it prints the measurements above.

A `Dockerfile` is included but was not tested: Docker was not available on the machine
this was written on.

## Limitations

- Hybrid mode switches the whole screen between tiles and video. It does not yet send a
  video region and lossless tiles at the same time, so text on screen goes through H.264
  while something else is moving.
- One viewer per session is the tested case. A second browser on the same session gets
  its own capture loop; that was not tested.
- Text sent from the browser to the desktop clipboard is owned by the viewer's X
  connection, so it is gone after the browser disconnects.
- Clipboard is plain text only, up to 256 KB; large INCR transfers are ignored.
- H.264 encoding runs on the CPU (OpenH264, one thread per viewer): 16 to 29 ms per
  1280x720 frame here, so about half to most of a core per active video viewer at 30 fps.
  For the scrolling text it is close to the 33 ms frame budget.
- Audio latency was not measured; the client keeps 40 to 300 ms of buffer.
- No PID or network namespace per session (see security model).
- Measured only over loopback in WSL2. No numbers for a real LAN or WAN link.
- Not tested in Firefox or Safari; the screenshot and browser numbers come from headless
  Edge 159.

## License

MIT
