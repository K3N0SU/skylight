'use strict';

const $ = (id) => document.getElementById(id);
const canvas = $('canvas');
const ctx = canvas.getContext('2d', { alpha: false, desynchronized: true });
const screenEl = $('screen');

const S = {
  ws: null,
  user: null,
  wantConnected: false,
  retry: 0,
  helloSeen: false,
  chain: Promise.resolve(),
  mode: localStorage.getItem('sky.mode') || 'hybrid',
  quality: localStorage.getItem('sky.quality') || '0',
  fit: localStorage.getItem('sky.fit') !== '0',
  audio: false,
  frames: 0, bytes: 0, decodeMs: 0, decodeN: 0, encodeMs: 0, encodeN: 0,
  rtt: null, server: null, pingId: 0, pingSent: {},
  videoFrames: 0, audioPackets: 0,
  last: { fps: 0, kbps: 0, decode: 0, encode: 0 },
};
window.skylight = S;

async function api(path, opts = {}) {
  opts.headers = Object.assign({ 'x-skylight': '1' }, opts.headers || {});
  opts.credentials = 'same-origin';
  const r = await fetch(path, opts);
  let body = null;
  try { body = await r.json(); } catch (_) {  }
  return { ok: r.ok, status: r.status, body };
}

function toast(msg, ms = 2500) {
  const t = $('toast');
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { t.hidden = true; }, ms);
}

function status(msg) {
  const s = $('status');
  s.textContent = msg || '';
  s.hidden = !msg;
}

function send(obj) {
  if (S.ws && S.ws.readyState === WebSocket.OPEN) S.ws.send(JSON.stringify(obj));
}

function fmtSize(n) {
  if (n < 1024) return n + ' B';
  if (n < 1 << 20) return (n / 1024).toFixed(1) + ' KB';
  return (n / (1 << 20)).toFixed(1) + ' MB';
}

async function start() {
  const me = await api('/api/me');
  if (me.ok) {
    S.user = me.body.user;
    $('who').textContent = me.body.user;
    $('admin-link').hidden = !me.body.admin;
    $('login').hidden = true;
    $('app').hidden = false;
    S.wantConnected = true;
    connect();
    canvas.focus();
  } else {
    $('app').hidden = true;
    $('login').hidden = false;
    $('login-user').focus();
  }
}

$('login').addEventListener('submit', async (e) => {
  e.preventDefault();
  const r = await api('/api/login', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ user: $('login-user').value.trim(), password: $('login-pass').value }),
  });
  if (r.ok) {
    $('login-pass').value = '';
    $('login-error').hidden = true;
    start();
  } else {
    $('login-error').textContent = (r.body && r.body.error) || 'Sign in failed';
    $('login-error').hidden = false;
  }
});

$('btn-logout').addEventListener('click', async () => {
  S.wantConnected = false;
  if (S.ws) S.ws.close();
  await api('/api/logout', { method: 'POST' });
  location.reload();
});

function connect() {
  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  const ws = new WebSocket(`${proto}://${location.host}/ws`);
  ws.binaryType = 'arraybuffer';
  S.ws = ws;
  S.helloSeen = false;
  status(S.retry ? 'Reconnecting...' : 'Starting your desktop...');

  ws.onopen = () => {
    sendSettings();
    if (S.fit) sendResize(true);
  };
  ws.onmessage = (ev) => {
    if (typeof ev.data === 'string') {
      onText(JSON.parse(ev.data));
      return;
    }
    const buf = ev.data;
    S.bytes += buf.byteLength;
    const type = new Uint8Array(buf, 0, 1)[0];
    if (type === 4) { onAudio(buf); return; }
    if (type === 2) { onCursor(buf); return; }
    S.chain = S.chain.then(() => (type === 1 ? drawTiles(buf) : drawVideo(buf))).catch((e) => console.error(e));
  };
  ws.onclose = async () => {
    if (S.ws !== ws) return;
    S.ws = null;
    resetVideo();
    if (!S.wantConnected) return;
    if (!S.helloSeen) {
      const me = await api('/api/me');
      if (me.status === 401) { start(); return; }
    }
    const delay = Math.min(10000, 1000 * 2 ** S.retry);
    S.retry++;
    status(`Connection lost. Reconnecting in ${Math.round(delay / 1000)} s...`);
    setTimeout(() => { if (S.wantConnected && !S.ws) connect(); }, delay);
  };
}

function onText(m) {
  switch (m.t) {
    case 'hello':
      S.helloSeen = true;
      S.retry = 0;
      status('');
      $('who').textContent = `${m.user} - display :${m.display}`;
      break;
    case 'pong': {
      const t0 = S.pingSent[m.id];
      if (t0 !== undefined) { S.rtt = performance.now() - t0; delete S.pingSent[m.id]; }
      break;
    }
    case 'clip':
      $('clip-text').value = m.text;
      if (navigator.clipboard && document.hasFocus()) navigator.clipboard.writeText(m.text).catch(() => {});
      toast('Desktop clipboard copied');
      break;
    case 'stats':
      S.server = m;
      break;
    case 'error':
      status(m.msg);
      toast(m.msg, 5000);
      break;
  }
}

setInterval(() => {
  if (!S.ws || S.ws.readyState !== WebSocket.OPEN) return;
  const id = ++S.pingId;
  S.pingSent[id] = performance.now();
  send({ t: 'ping', id });
}, 1000);

function ensureSize(w, h) {
  if (canvas.width !== w || canvas.height !== h) {
    canvas.width = w;
    canvas.height = h;
    layout();
  }
}

function layout() {
  const W = screenEl.clientWidth, H = screenEl.clientHeight;
  if (!canvas.width) return;
  if (S.fit && canvas.width <= W && canvas.height <= H) {
    canvas.style.width = canvas.width + 'px';
    canvas.style.height = canvas.height + 'px';
  } else {
    const s = Math.min(W / canvas.width, H / canvas.height);
    canvas.style.width = Math.floor(canvas.width * s) + 'px';
    canvas.style.height = Math.floor(canvas.height * s) + 'px';
  }
}

const MIME = { 1: 'image/png', 2: 'image/jpeg' };

async function drawTiles(buf) {
  const t0 = performance.now();
  const dv = new DataView(buf);
  const seq = dv.getUint32(1, true);
  const w = dv.getUint16(5, true), h = dv.getUint16(7, true);
  const encUs = dv.getUint32(9, true);
  const n = dv.getUint16(13, true);
  let o = 15;
  const tiles = [];
  for (let i = 0; i < n; i++) {
    const x = dv.getUint16(o, true), y = dv.getUint16(o + 2, true);
    const tw = dv.getUint16(o + 4, true), th = dv.getUint16(o + 6, true);
    const enc = dv.getUint8(o + 8);
    const len = dv.getUint32(o + 9, true);
    o += 13;
    if (enc === 0) {
      tiles.push({ x, y, tw, th, color: `rgb(${dv.getUint8(o)},${dv.getUint8(o + 1)},${dv.getUint8(o + 2)})` });
    } else {
      tiles.push({ x, y, tw, th, img: createImageBitmap(new Blob([new Uint8Array(buf, o, len)], { type: MIME[enc] })) });
    }
    o += len;
  }
  const imgs = await Promise.all(tiles.map((t) => t.img || null));
  ensureSize(w, h);
  for (let i = 0; i < tiles.length; i++) {
    const t = tiles[i];
    if (t.color) { ctx.fillStyle = t.color; ctx.fillRect(t.x, t.y, t.tw, t.th); }
    else { ctx.drawImage(imgs[i], t.x, t.y); imgs[i].close(); }
  }
  send({ t: 'ack', seq });
  S.frames++;
  S.decodeMs += performance.now() - t0; S.decodeN++;
  S.encodeMs += encUs / 1000; S.encodeN++;
}

const V = { decoder: null, codec: null, needKey: true, pending: [] };

function resetVideo() {
  if (V.decoder && V.decoder.state !== 'closed') { try { V.decoder.close(); } catch (_) {  } }
  V.decoder = null;
  V.needKey = true;
  for (const p of V.pending) p.resolve();
  V.pending = [];
}

function codecFromSps(data) {
  for (let i = 0; i + 4 < data.length; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === 7) {
      const h = (b) => b.toString(16).padStart(2, '0');
      return 'avc1.' + h(data[i + 4]) + h(data[i + 5]) + h(data[i + 6]);
    }
  }
  return null;
}

function videoError(e) {
  console.warn('video decoder error', e);
  resetVideo();
  send({ t: 'keyframe' });
}

async function drawVideo(buf) {
  const t0 = performance.now();
  const dv = new DataView(buf);
  const seq = dv.getUint32(1, true);
  const w = dv.getUint16(5, true), h = dv.getUint16(7, true);
  const encUs = dv.getUint32(9, true);
  const key = dv.getUint8(13) === 1;
  const data = new Uint8Array(buf, 14);
  if (typeof VideoDecoder === 'undefined') { send({ t: 'ack', seq }); return; }
  if (key) {
    const codec = codecFromSps(data) || 'avc1.42e01f';
    if (!V.decoder || V.codec !== codec || V.decoder.state === 'closed') {
      resetVideo();
      V.decoder = new VideoDecoder({
        output: (frame) => {
          ensureSize(frame.displayWidth, frame.displayHeight);
          ctx.drawImage(frame, 0, 0);
          frame.close();
          const p = V.pending.shift();
          if (p) p.resolve();
        },
        error: videoError,
      });
      V.decoder.configure({ codec, optimizeForLatency: true, codedWidth: w, codedHeight: h });
      V.codec = codec;
    }
    V.needKey = false;
  }
  if (!V.decoder || V.needKey) { send({ t: 'ack', seq }); send({ t: 'keyframe' }); return; }
  const done = new Promise((resolve) => V.pending.push({ resolve }));
  try {
    V.decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: seq * 33333, data }));
  } catch (e) { videoError(e); }
  const timeout = new Promise((r) => setTimeout(() => r('timeout'), 1000));
  if ((await Promise.race([done, timeout])) === 'timeout') videoError('decode timeout');
  send({ t: 'ack', seq });
  S.frames++; S.videoFrames++;
  S.decodeMs += performance.now() - t0; S.decodeN++;
  S.encodeMs += encUs / 1000; S.encodeN++;
}

function onCursor(buf) {
  const dv = new DataView(buf);
  const xh = dv.getUint16(1, true), yh = dv.getUint16(3, true);
  const blob = new Blob([new Uint8Array(buf, 9)], { type: 'image/png' });
  const r = new FileReader();
  r.onload = () => { canvas.style.cursor = `url(${r.result}) ${xh} ${yh}, default`; };
  r.readAsDataURL(blob);
}

const A = { ctx: null, decoder: null, next: 0 };

function startAudio() {
  if (typeof AudioDecoder === 'undefined') { toast('This browser has no WebCodecs audio decoder'); return false; }
  A.ctx = new AudioContext({ sampleRate: 48000, latencyHint: 'interactive' });
  A.next = 0;
  A.decoder = new AudioDecoder({
    output: (data) => {
      const n = data.numberOfFrames;
      const ab = A.ctx.createBuffer(2, n, 48000);
      for (let c = 0; c < 2; c++) {
        const plane = new Float32Array(n);
        data.copyTo(plane, { planeIndex: c, format: 'f32-planar' });
        ab.copyToChannel(plane, c);
      }
      data.close();
      const src = A.ctx.createBufferSource();
      src.buffer = ab;
      src.connect(A.ctx.destination);
      const now = A.ctx.currentTime;
      if (A.next < now + 0.02 || A.next > now + 0.3) A.next = now + 0.06;
      src.start(A.next);
      A.next += n / 48000;
    },
    error: (e) => console.warn('audio decoder', e),
  });
  A.decoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 2 });
  return true;
}

function stopAudio() {
  if (A.decoder && A.decoder.state !== 'closed') A.decoder.close();
  if (A.ctx) A.ctx.close();
  A.decoder = null; A.ctx = null;
}

function onAudio(buf) {
  S.audioPackets++;
  if (!A.decoder || A.decoder.state !== 'configured') return;
  const dv = new DataView(buf);
  const ts = Number(dv.getBigUint64(1, true));
  A.decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: ts, data: new Uint8Array(buf, 9) }));
}

$('btn-audio').addEventListener('click', () => {
  S.audio = !S.audio;
  if (S.audio && !startAudio()) S.audio = false;
  if (!S.audio) stopAudio();
  $('btn-audio').textContent = S.audio ? 'Audio on' : 'Audio off';
  $('btn-audio').classList.toggle('on', S.audio);
  send({ t: 'settings', audio: S.audio });
});

function sendSettings() {
  send({ t: 'settings', mode: S.mode, quality: parseInt(S.quality, 10), audio: S.audio });
}

$('mode').value = S.mode;
$('quality').value = S.quality;
$('fit').checked = S.fit;
if (typeof VideoDecoder === 'undefined') {
  for (const o of $('mode').options) if (o.value !== 'tiles') o.disabled = true;
  S.mode = 'tiles';
  $('mode').value = 'tiles';
}
$('mode').addEventListener('change', () => { S.mode = $('mode').value; localStorage.setItem('sky.mode', S.mode); sendSettings(); canvas.focus(); });
$('quality').addEventListener('change', () => { S.quality = $('quality').value; localStorage.setItem('sky.quality', S.quality); sendSettings(); canvas.focus(); });
$('fit').addEventListener('change', () => {
  S.fit = $('fit').checked;
  localStorage.setItem('sky.fit', S.fit ? '1' : '0');
  if (S.fit) sendResize(true);
  layout();
  canvas.focus();
});

let resizeTimer = null;
function sendResize(now) {
  clearTimeout(resizeTimer);
  const go = () => send({ t: 'resize', w: screenEl.clientWidth, h: screenEl.clientHeight });
  if (now) go(); else resizeTimer = setTimeout(go, 250);
}
new ResizeObserver(() => { layout(); if (S.fit) sendResize(false); }).observe(screenEl);

$('btn-full').addEventListener('click', async () => {
  if (document.fullscreenElement) { await document.exitFullscreen(); return; }
  await $('app').requestFullscreen();
  if (navigator.keyboard && navigator.keyboard.lock) navigator.keyboard.lock().catch(() => {});
  canvas.focus();
});

$('btn-stats').addEventListener('click', () => { $('stats').hidden = !$('stats').hidden; $('btn-stats').classList.toggle('on', !$('stats').hidden); });

setInterval(() => {
  S.last = {
    fps: S.frames,
    kbps: Math.round(S.bytes * 8 / 1000),
    decode: S.decodeN ? S.decodeMs / S.decodeN : 0,
    encode: S.encodeN ? S.encodeMs / S.encodeN : 0,
    video: S.videoFrames,
    audio: S.audioPackets,
  };
  S.frames = 0; S.bytes = 0; S.decodeMs = 0; S.decodeN = 0; S.encodeMs = 0; S.encodeN = 0; S.videoFrames = 0; S.audioPackets = 0;
  const sv = S.server || {};
  $('stats').textContent = [
    `fps        ${S.last.fps}${S.last.video ? ` (${S.last.video} video)` : ''}`,
    `bandwidth  ${S.last.kbps} kbit/s`,
    `rtt        ${S.rtt == null ? '-' : S.rtt.toFixed(1) + ' ms'}`,
    `decode     ${S.last.decode.toFixed(1)} ms/frame`,
    `encode     ${S.last.encode.toFixed(1)} ms/frame (server)`,
    `mode       ${sv.mode || '-'}`,
    `quality    ${sv.quality || '-'}${sv.adaptive ? ' (auto)' : ''}  h264 ${sv.bitrate_kbps || '-'} kbit/s`,
    `ack        ${sv.ack_ms != null ? sv.ack_ms + ' ms' : '-'}`,
    `screen     ${canvas.width}x${canvas.height}`,
    `audio      ${S.audio ? S.last.audio + ' pkt/s' : 'off'}`,
  ].join('\n');
}, 1000);

function pos(e) {
  const r = canvas.getBoundingClientRect();
  return {
    x: Math.round((e.clientX - r.left) * canvas.width / r.width),
    y: Math.round((e.clientY - r.top) * canvas.height / r.height),
  };
}

let moveQueued = null;
canvas.addEventListener('mousemove', (e) => {
  const first = !moveQueued;
  moveQueued = pos(e);
  if (first) requestAnimationFrame(() => { send({ t: 'move', ...moveQueued }); moveQueued = null; });
});
canvas.addEventListener('mousedown', (e) => { canvas.focus(); e.preventDefault(); send({ t: 'btn', b: e.button, down: true, ...pos(e) }); });
canvas.addEventListener('mouseup', (e) => { e.preventDefault(); send({ t: 'btn', b: e.button, down: false, ...pos(e) }); });
canvas.addEventListener('contextmenu', (e) => e.preventDefault());
let wheelX = 0, wheelY = 0;
canvas.addEventListener('wheel', (e) => {
  e.preventDefault();
  const unit = e.deltaMode === 1 ? 1 : e.deltaMode === 2 ? 0.1 : 50;
  wheelX += e.deltaX / unit; wheelY += e.deltaY / unit;
  const dx = Math.trunc(wheelX), dy = Math.trunc(wheelY);
  if (dx || dy) { wheelX -= dx; wheelY -= dy; send({ t: 'wheel', dx, dy, ...pos(e) }); }
}, { passive: false });

let pendingPaste = null;
function flushPaste() {
  if (!pendingPaste) return;
  const p = pendingPaste;
  pendingPaste = null;
  clearTimeout(p.timer);
  send({ t: 'key', down: true, key: p.key, code: p.code });
}
canvas.addEventListener('keydown', (e) => {
  if ((e.ctrlKey || e.metaKey) && (e.key === 'v' || e.key === 'V') && !e.altKey) {
    pendingPaste = { key: e.key, code: e.code, timer: setTimeout(flushPaste, 150) };
    return;
  }
  e.preventDefault();
  send({ t: 'key', down: true, key: e.key, code: e.code, altgr: !!(e.getModifierState && e.getModifierState('AltGraph')) });
});
canvas.addEventListener('keyup', (e) => {
  e.preventDefault();
  if (pendingPaste && pendingPaste.code === e.code) flushPaste();
  send({ t: 'key', down: false, key: e.key, code: e.code });
});
document.addEventListener('paste', (e) => {
  if (document.activeElement !== canvas) return;
  const text = e.clipboardData && e.clipboardData.getData('text/plain');
  if (text) send({ t: 'clip', text });
  e.preventDefault();
  flushPaste();
});
canvas.addEventListener('blur', () => send({ t: 'release' }));

function togglePanel(id) {
  for (const p of ['panel-clip', 'panel-files']) if (p !== id) $(p).hidden = true;
  $(id).hidden = !$(id).hidden;
  if (id === 'panel-files' && !$(id).hidden) loadFiles();
}
$('btn-clip').addEventListener('click', () => togglePanel('panel-clip'));
$('btn-files').addEventListener('click', () => togglePanel('panel-files'));
for (const b of document.querySelectorAll('.panel .close')) b.addEventListener('click', () => { b.closest('.panel').hidden = true; canvas.focus(); });
$('clip-send').addEventListener('click', () => { send({ t: 'clip', text: $('clip-text').value }); toast('Sent to the desktop clipboard'); });

async function loadFiles() {
  const r = await api('/api/files');
  const tb = $('files').querySelector('tbody');
  tb.textContent = '';
  if (!r.ok) { $('upload-status').textContent = (r.body && r.body.error) || 'Could not list files'; return; }
  for (const f of r.body.files) {
    const tr = document.createElement('tr');
    const a = document.createElement('a');
    a.href = '/api/files/download?name=' + encodeURIComponent(f.name);
    a.textContent = f.name;
    a.setAttribute('download', f.name.split('/').pop());
    const td1 = document.createElement('td'); td1.appendChild(a);
    const td2 = document.createElement('td'); td2.className = 'num'; td2.textContent = fmtSize(f.size);
    const td3 = document.createElement('td'); td3.textContent = new Date(f.mtime * 1000).toLocaleString();
    tr.append(td1, td2, td3);
    tb.appendChild(tr);
  }
}
$('files-refresh').addEventListener('click', loadFiles);

async function uploadFiles(files) {
  for (const f of files) {
    $('upload-status').textContent = `Uploading ${f.name} (${fmtSize(f.size)})...`;
    const r = await api('/api/files/upload?name=' + encodeURIComponent(f.name), { method: 'POST', body: f });
    const msg = r.ok ? `Saved ~/${r.body.saved}` : `${f.name}: ${(r.body && r.body.error) || r.status}`;
    $('upload-status').textContent = msg;
    toast(msg);
  }
  if (!$('panel-files').hidden) loadFiles();
}
$('upload').addEventListener('change', () => { uploadFiles([...$('upload').files]); $('upload').value = ''; });
screenEl.addEventListener('dragover', (e) => { e.preventDefault(); screenEl.classList.add('drop'); });
screenEl.addEventListener('dragleave', () => screenEl.classList.remove('drop'));
screenEl.addEventListener('drop', (e) => {
  e.preventDefault();
  screenEl.classList.remove('drop');
  if (e.dataTransfer.files.length) uploadFiles([...e.dataTransfer.files]);
});

start();
