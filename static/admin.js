'use strict';

const $ = (id) => document.getElementById(id);

function dur(s) {
  if (s < 60) return s + ' s';
  if (s < 3600) return Math.floor(s / 60) + ' min';
  return (s / 3600).toFixed(1) + ' h';
}

function mib(b) {
  return b == null ? '-' : (b / (1 << 20)).toFixed(0) + ' MiB';
}

async function terminate(user) {
  if (!confirm(`Terminate ${user}'s session? Unsaved work in it is lost.`)) return;
  const r = await fetch('/api/admin/terminate', {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-skylight': '1' },
    body: JSON.stringify({ user }),
  });
  if (!r.ok) alert('Failed: ' + r.status);
  refresh();
}

async function refresh() {
  const r = await fetch('/api/admin/sessions');
  if (!r.ok) {
    $('error').textContent = r.status === 403 ? 'This account is not an administrator.' : 'Not signed in.';
    $('error').hidden = false;
    return;
  }
  const d = await r.json();
  $('error').hidden = true;
  $('summary').textContent = `${d.sessions.length} of ${d.max_sessions} sessions in use; sessions with no viewer end after ${dur(d.idle_timeout_s)}.`;
  const tb = $('sessions').querySelector('tbody');
  tb.textContent = '';
  for (const s of d.sessions) {
    const st = s.stats || {};
    const cells = [
      s.user, ':' + s.display, s.viewers, dur(s.age_s), s.viewers ? '-' : dur(s.idle_s),
      mib(st.memory_bytes) + (st.memory_max && st.memory_max !== 'max' ? ' / ' + mib(+st.memory_max) : ''),
      (st.pids == null ? '-' : st.pids) + (st.pids_max ? ' / ' + st.pids_max : ''),
      st.cpu_usec == null ? '-' : (st.cpu_usec / 1e6).toFixed(1) + ' s',
    ];
    const tr = document.createElement('tr');
    for (const c of cells) { const td = document.createElement('td'); td.textContent = c; tr.appendChild(td); }
    const td = document.createElement('td');
    const b = document.createElement('button');
    b.textContent = 'Terminate';
    b.addEventListener('click', () => terminate(s.user));
    td.appendChild(b);
    tr.appendChild(td);
    tb.appendChild(tr);
  }
}

refresh();
setInterval(refresh, 2000);
