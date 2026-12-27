// I/O & Rig: MIDI Map, Show Mode, Custom Cab IR A/B uploads, and Tone Lab 4-Tap Capture.

import { showToast, store } from './state.js';

const MIDI_ACTION_LABELS = {
  wah: 'Wah',
  volume_swell: 'Swell',
  boost: 'Boost',
  mark_eq: 'Mark EQ',
  doubler: 'Doubler',
  chorus: 'Chorus',
  delay: 'Delay',
  reverb: 'Reverb',
  room_thump: 'Room Thump',
  harmonizer: 'Harmonizer',
  phaser: 'Phaser',
  tremolo: 'Tremolo',
  compressor: 'Compressor',
  prev_song: 'Prev Song',
  next_song: 'Next Song',
  tap_tempo: 'Tap Tempo',
  tuner: 'Tuner',
};

const MIDI_LEARN_GROUPS = [
  {
    title: 'FX Stomps (CC)',
    actions: [
      'boost', 'compressor', 'mark_eq', 'delay', 'reverb',
      'harmonizer', 'phaser', 'tremolo', 'chorus', 'doubler',
    ],
  },
  {
    title: 'Rig & Expression (CC)',
    actions: [
      'prev_song', 'next_song', 'tap_tempo', 'tuner',
      'room_thump', 'wah', 'volume_swell',
    ],
  },
];

const MIDI_CHANNEL_ORDER = ['acoustic', 'clean', 'crunch', 'rhythm', 'lead'];

const FCB_SHORT_LABELS = {
  'Prev Song': '◀ Song',
  'Next Song': 'Song ▶',
  'Stage Tuner': 'Tuner',
  'Tap Tempo': 'Tap',
  'Mark V EQ': 'Mark EQ',
  Compressor: 'Comp',
  Harmonizer: 'Harm',
};

let midiLedTimer = null;
let fcbLayoutsCache = [];
let selectedFcbLayout = 'stage_all_in_one';
let selectedFcbBank = 0;

export function switchMidiTab(tab) {
  document.querySelectorAll('[data-midi-tab]').forEach((b) => {
    b.classList.toggle('active', b.dataset.midiTab === tab);
  });
  ['monitor', 'learn', 'fcb'].forEach((t) => {
    const pane = document.getElementById(`midi-pane-${t}`);
    if (pane) pane.classList.toggle('active', t === tab);
  });
  if (tab === 'fcb') refreshFcb1010Info();
}

export function selectFcbBank(bank) {
  selectedFcbBank = bank === 1 ? 1 : 0;
  document.querySelectorAll('[data-fcb-bank]').forEach((b) => {
    b.classList.toggle('active', Number(b.dataset.fcbBank) === selectedFcbBank);
  });
  renderFcbPreview();
}

export function flashMidiLed() {
  const led = document.getElementById('midi-led');
  if (!led) return;
  led.style.background = '#4cd982';
  led.style.boxShadow = '0 0 8px #4cd982';
  if (midiLedTimer) clearTimeout(midiLedTimer);
  midiLedTimer = setTimeout(() => {
    led.style.background = '#475569';
    led.style.boxShadow = 'none';
  }, 240);
}

export function renderMidiMonitor() {
  const feed = document.getElementById('midi-monitor-feed');
  const chip = document.getElementById('midi-last-chip');
  const evs = store.midiEvents || [];

  if (chip) {
    if (!evs.length) {
      chip.style.display = 'none';
    } else {
      const last = evs[evs.length - 1];
      const kind = String(last.kind || '').toUpperCase();
      const act = last.mapped_action
        ? ` → ${MIDI_ACTION_LABELS[last.mapped_action] || last.mapped_action}`
        : '';
      chip.textContent = `${kind} ${last.number}${act}`;
      chip.style.display = 'inline-block';
    }
  }

  if (!feed) return;
  if (!evs.length) {
    feed.innerHTML = 'Waiting for MIDI input... stomp a pedal or move Exp A/B.';
    return;
  }
  const rows = evs.slice().reverse().map((e) => {
    const kind = String(e.kind || '').toUpperCase();
    const valPart = e.value !== null && e.value !== undefined ? ` = ${e.value}` : '';
    const act = e.mapped_action
      ? ` &rarr; <strong style="color:${e.learned ? '#fbbf24' : '#e2e8f0'};">${MIDI_ACTION_LABELS[e.mapped_action] || e.mapped_action}</strong>`
      : ' <span style="color:#64748b;">(unmapped)</span>';
    const badge = e.learned ? ' <span style="color:#fbbf24;font-weight:700;">[LEARNED]</span>' : '';
    return `<div><span style="color:#64748b;">Ch ${e.channel}</span> <code style="color:#7dd3fc;">${kind} ${e.number}${valPart}</code>${act}${badge}</div>`;
  });
  feed.innerHTML = rows.join('');
}

export async function clearMidiMonitor() {
  store.midiEvents = [];
  renderMidiMonitor();
  try {
    await fetch('/api/midi_monitor/clear', { method: 'POST' });
  } catch (e) {}
}

export async function armMidiLearn(kind, targetKey) {
  const cur = store.midiLearn;
  const isSame = cur && (
    (kind === 'cc' && cur.kind === 'cc' && cur.action === targetKey) ||
    (kind === 'pc' && cur.kind === 'pc' && cur.channel === targetKey)
  );
  const payload = isSame
    ? { target: null }
    : (kind === 'cc' ? { target: { kind: 'cc', action: targetKey } } : { target: { kind: 'pc', channel: targetKey } });
  try {
    const res = await fetch('/api/midi_learn', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    const data = await res.json();
    store.midiLearn = data.learn_target || null;
    renderMidiMap();
    if (store.midiLearn) {
      const lbl = kind === 'cc' ? (MIDI_ACTION_LABELS[targetKey] || targetKey) : targetKey.toUpperCase();
      showToast(`MIDI Learn armed for ${lbl} — stomp a pedal (15s)`);
    } else {
      showToast('MIDI Learn cancelled');
    }
  } catch (e) {
    showToast('MIDI Learn request failed');
  }
}

export function renderMidiMap() {
  const metaEl = document.getElementById('midi-map-meta');
  const bodyEl = document.getElementById('midi-map-body');
  const midiMap = store.midiMap;
  if (!metaEl || !bodyEl || !midiMap) return;

  const chTxt = midiMap.midi_channel ? `Ch ${midiMap.midi_channel}` : 'Omni';
  const thrTxt = `Toggle ≥ ${midiMap.toggle_threshold ?? 64}`;
  const inv = [];
  if (midiMap.invert_wah) inv.push('Inv Wah');
  if (midiMap.invert_swell) inv.push('Inv Swell');
  metaEl.textContent = [chTxt, thrTxt, ...inv].join(' • ');

  const learn = store.midiLearn;
  const ccByAction = {};
  for (const [cc, act] of Object.entries(midiMap.cc || {})) {
    if (!ccByAction[act]) ccByAction[act] = [];
    ccByAction[act].push(Number(cc));
  }
  const pcByChannel = {};
  for (const [pc, ch] of Object.entries(midiMap.program_channels || {})) {
    pcByChannel[String(ch).toLowerCase()] = Number(pc);
  }

  const chRows = MIDI_CHANNEL_ORDER.map((ch) => {
    const pc = pcByChannel[ch];
    const armed = !!(learn && learn.kind === 'pc' && learn.channel === ch);
    const valTxt = pc !== undefined ? `PC ${pc}` : '--';
    const label = ch.charAt(0).toUpperCase() + ch.slice(1);
    return (
      `<div class="midi-learn-row${armed ? ' armed' : ''}">` +
      `<span class="midi-learn-info"><span class="midi-learn-lbl">${label}</span><span class="midi-learn-code${pc !== undefined ? ' mapped' : ''}">${valTxt}</span></span>` +
      `<button class="midi-learn-btn${armed ? ' armed' : ''}" onclick="armMidiLearn('pc','${ch}')">${armed ? 'STOMP…' : 'LEARN'}</button>` +
      `</div>`
    );
  }).join('');

  const ccSections = MIDI_LEARN_GROUPS.map((grp) => {
    const rows = grp.actions.map((act) => {
      const ccs = (ccByAction[act] || []).sort((a, b) => a - b);
      const armed = !!(learn && learn.kind === 'cc' && learn.action === act);
      const valTxt = ccs.length ? `CC ${ccs.join('/')}` : '--';
      const lbl = MIDI_ACTION_LABELS[act] || act;
      return (
        `<div class="midi-learn-row${armed ? ' armed' : ''}">` +
        `<span class="midi-learn-info"><span class="midi-learn-lbl">${lbl}</span><span class="midi-learn-code${ccs.length ? ' mapped-cc' : ''}">${valTxt}</span></span>` +
        `<button class="midi-learn-btn${armed ? ' armed' : ''}" onclick="armMidiLearn('cc','${act}')">${armed ? 'STOMP…' : 'LEARN'}</button>` +
        `</div>`
      );
    }).join('');
    return `<div class="midi-learn-sec"><div class="midi-learn-hd">${grp.title}</div><div class="midi-learn-grid">${rows}</div></div>`;
  }).join('');

  bodyEl.innerHTML =
    `<div class="midi-learn-sec"><div class="midi-learn-hd">Channels (PC)</div><div class="midi-learn-grid">${chRows}</div></div>` +
    ccSections;
}

export async function refreshFcb1010Info() {
  try {
    const res = await fetch('/api/fcb1010/ports');
    const data = await res.json();
    if (!data.ok) return;
    fcbLayoutsCache = data.layouts || [];
    const sel = document.getElementById('fcb-port-select');
    if (sel) {
      const prev = sel.value;
      const ports = data.ports || [];
      if (!ports.length) {
        sel.innerHTML = '<option value="">No MIDI OUT ports detected</option>';
      } else {
        sel.innerHTML = ports
          .map((p) => `<option value="${p.replace(/"/g, '&quot;')}">${p}</option>`)
          .join('');
        if (prev && ports.includes(prev)) sel.value = prev;
      }
    }
    renderFcbPreview();
  } catch (e) {}
}

export function selectFcbLayout(id) {
  selectedFcbLayout = id;
  document.querySelectorAll('[data-fcb-layout]').forEach((b) => {
    b.classList.toggle('active', b.dataset.fcbLayout === id);
  });
  renderFcbPreview();
}

function renderFcbPreview() {
  const el = document.getElementById('fcb-preview');
  if (!el) return;
  const lay = fcbLayoutsCache.find((l) => l.id === selectedFcbLayout) || fcbLayoutsCache[0];
  if (!lay) return;

  const bankPedals = selectedFcbBank === 1 ? lay.bank1 : lay.bank0;
  const topRow = bankPedals.slice(5, 10);
  const botRow = bankPedals.slice(0, 5);

  const renderTile = (p) => {
    const midiRaw = String(p.midi || '');
    const shortCode = midiRaw.replace(/\s*\(.*\)$/, '');
    const kindClass = midiRaw.startsWith('PC')
      ? 'pc'
      : (midiRaw.includes('127/0') ? 'tog' : 'trig');
    const name = FCB_SHORT_LABELS[p.label] || p.label;
    return (
      `<div class="fcb-pedal" title="Pedal ${p.pedal}: ${p.label} — ${midiRaw}">` +
      `<div class="fcb-pedal-top"><span class="fcb-num">${p.pedal}</span><span class="fcb-dot ${kindClass}"></span></div>` +
      `<div class="fcb-name">${name}</div>` +
      `<div class="fcb-code">${shortCode}</div>` +
      `</div>`
    );
  };

  const expA = String(lay.exp_a || '').replace(/,\s*0-127\)/, ')');
  const expB = String(lay.exp_b || '').replace(/,\s*0-127\)/, ')');

  el.innerHTML =
    `<div class="fcb-row">${topRow.map(renderTile).join('')}</div>` +
    `<div class="fcb-row">${botRow.map(renderTile).join('')}</div>` +
    `<div class="fcb-expr-bar">` +
    `<span>Ch ${lay.midi_channel} &bull; Exp A: ${expA}</span>` +
    `<span>Exp B: ${expB}</span>` +
    `</div>`;
}

export function downloadFcbSysex() {
  window.location.href = `/api/fcb1010/sysex?layout=${encodeURIComponent(selectedFcbLayout)}`;
  showToast('Downloading 2,352-byte FCB1010 .syx');
}

export async function flashFcb1010() {
  const sel = document.getElementById('fcb-port-select');
  const port = sel ? sel.value : '';
  const btn = document.getElementById('btn-fcb-flash');
  const ok = confirm(
    'Flash 2,352-byte SysEx directly to your stock Behringer FCB1010?\n\n' +
    'Make sure:\n' +
    '1. Cable runs Interface MIDI OUT -> FCB1010 MIDI IN.\n' +
    '2. FCB1010 is in Global Config with Pedal 7 (SYSEX RCV) LED lit.\n\n' +
    'After flashing completes, hold DOWN for 3 seconds on the FCB1010 to save.'
  );
  if (!ok) return;
  if (btn) {
    btn.disabled = true;
    btn.textContent = 'FLASHING...';
  }
  try {
    const res = await fetch('/api/fcb1010/flash', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ layout: selectedFcbLayout, port: port || null }),
    });
    const data = await res.json();
    if (data.ok) {
      showToast(`Flashed via ${data.port} — hold DOWN 3s on FCB1010 to save!`);
    } else {
      showToast(`Flash error: ${data.error}`);
    }
  } catch (e) {
    showToast('FCB1010 SysEx flash failed');
  } finally {
    if (btn) {
      btn.disabled = false;
      btn.textContent = 'FLASH FCB1010';
    }
  }
}

export function exportMidiMapJson() {
  window.location.href = '/api/midi_map/export';
  showToast('Exported MIDI map (obsidian7_midi_map.json)');
}

export async function importMidiMapJson(input) {
  if (!input.files || !input.files[0]) return;
  const fd = new FormData();
  fd.append('file', input.files[0]);
  try {
    const res = await fetch('/api/midi_map/import', { method: 'POST', body: fd });
    const data = await res.json();
    if (data.ok) {
      if (data.midi_map) {
        store.midiMap = data.midi_map;
        renderMidiMap();
      }
      showToast('Imported MIDI map (live)');
    } else {
      showToast(`Error: ${data.error}`);
    }
  } catch (e) {
    showToast('MIDI map import failed');
  }
  input.value = '';
}

export async function resetMidiMap() {
  if (!confirm('Reset MIDI map back to default Behringer FCB1010 mapping?')) return;
  try {
    const res = await fetch('/api/midi_map/reset', { method: 'POST' });
    const data = await res.json();
    if (data.ok) {
      if (data.midi_map) {
        store.midiMap = data.midi_map;
        renderMidiMap();
      }
      showToast('MIDI map reset to FCB1010 defaults');
    } else {
      showToast(`Error: ${data.error}`);
    }
  } catch (e) {
    showToast('MIDI map reset failed');
  }
}

export async function triggerShowMode() {
  const ok = confirm(
    'Enable SHOW MODE (Radio Silence)?\n\n' +
    'This shuts off the Raspberry Pi Wi-Fi radio for zero RF interference with your Shure GLX-D+.\n' +
    'Audio, FCB1010 MIDI, and wired Ethernet/USB-C stay active. Power-cycling the rack re-enables Wi-Fi.'
  );
  if (!ok) return;
  try {
    const res = await fetch('/api/radio/silence', { method: 'POST' });
    const data = await res.json();
    showToast(data.message || 'Show Mode enabled');
  } catch (e) {
    showToast('Show Mode command sent');
  }
}

export async function uploadIr(input) {
  if (!input.files || !input.files[0]) return;
  const fd = new FormData();
  fd.append('file', input.files[0]);
  try {
    const res = await fetch('/api/ir', { method: 'POST', body: fd });
    const data = await res.json();
    showToast(data.ok ? `Loaded IR A: ${data.name}` : `Error: ${data.error}`);
  } catch (e) {
    showToast('Upload failed');
  }
  input.value = '';
}

export async function uploadIrB(input) {
  if (!input.files || !input.files[0]) return;
  const fd = new FormData();
  fd.append('file', input.files[0]);
  try {
    const res = await fetch('/api/ir_b', { method: 'POST', body: fd });
    const data = await res.json();
    showToast(data.ok ? `Loaded IR B: ${data.name}` : `Error: ${data.error}`);
  } catch (e) {
    showToast('Upload B failed');
  }
  input.value = '';
}

// ── Tone Lab 4-Tap Capture & Re-amp ──
const CAP_LS_SECS = 'o7_cap_secs';
const CAP_LS_COUNTIN = 'o7_cap_countin';
const CAP_LS_BEEP = 'o7_cap_beep';

function loadCapPref(key, fallback) {
  try {
    const v = localStorage.getItem(key);
    return v === null ? fallback : v;
  } catch (e) {
    return fallback;
  }
}

function saveCapPref(key, val) {
  try { localStorage.setItem(key, String(val)); } catch (e) {}
}

let capSecs = Math.max(2, Math.min(30, parseInt(loadCapPref(CAP_LS_SECS, '10'), 10) || 10));
let capCountIn = [0, 3, 5].includes(parseInt(loadCapPref(CAP_LS_COUNTIN, '3'), 10))
  ? parseInt(loadCapPref(CAP_LS_COUNTIN, '3'), 10)
  : 3;
let capBeep = loadCapPref(CAP_LS_BEEP, '1') !== '0';
let capPhase = 'idle'; // 'idle' | 'countin' | 'recording' | 'analyzing'
let capTimer = null;
let capAudioCtx = null;

function ensureCapAudioCtx() {
  if (!capBeep) return null;
  try {
    const AC = window.AudioContext || window.webkitAudioContext;
    if (!AC) return null;
    if (!capAudioCtx) capAudioCtx = new AC();
    if (capAudioCtx.state === 'suspended') capAudioCtx.resume().catch(() => {});
    return capAudioCtx;
  } catch (e) {
    return null;
  }
}

function playCapPip(freqHz, durMs, gainPeak, delaySec) {
  if (!capBeep) return;
  const ctx = ensureCapAudioCtx();
  if (!ctx) return;
  try {
    const t0 = ctx.currentTime + (delaySec || 0);
    const dur = Math.max(0.015, (durMs || 25) / 1000);
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = 'sine';
    osc.frequency.setValueAtTime(freqHz, t0);
    gain.gain.setValueAtTime(0.0001, t0);
    gain.gain.linearRampToValueAtTime(gainPeak || 0.18, t0 + 0.003);
    gain.gain.exponentialRampToValueAtTime(0.0001, t0 + dur);
    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start(t0);
    osc.stop(t0 + dur + 0.01);
  } catch (e) {}
}

function playCapDoneBlip() {
  if (!capBeep) return;
  playCapPip(880, 35, 0.14, 0.0);
  playCapPip(1174.66, 55, 0.15, 0.09);
}

export function setCapSecs(val) {
  if (capPhase !== 'idle') return;
  const n = Math.max(2, Math.min(30, parseInt(val, 10) || 10));
  capSecs = n;
  saveCapPref(CAP_LS_SECS, n);
  renderCaptureControls();
}

export function setCapCountIn(secs) {
  if (capPhase !== 'idle') return;
  const n = [0, 3, 5].includes(secs) ? secs : 3;
  capCountIn = n;
  saveCapPref(CAP_LS_COUNTIN, n);
  renderCaptureControls();
}

export function toggleCapBeep() {
  capBeep = !capBeep;
  saveCapPref(CAP_LS_BEEP, capBeep ? '1' : '0');
  renderCaptureControls();
  if (capBeep) playCapPip(1046.5, 25, 0.14, 0);
}

export function renderCaptureControls() {
  const busy = capPhase !== 'idle';
  const slider = document.getElementById('s-cap-secs');
  if (slider) {
    if (document.activeElement !== slider) slider.value = capSecs;
    slider.disabled = busy;
  }
  const valEl = document.getElementById('v-cap-secs');
  if (valEl) valEl.textContent = `${capSecs} s`;

  document.querySelectorAll('[data-ci]').forEach((b) => {
    const v = parseInt(b.dataset.ci, 10);
    b.className = 'pill ' + (v === capCountIn ? 'warn-on' : '');
    b.disabled = busy;
  });

  const beepBtn = document.getElementById('btn-cap-beep');
  if (beepBtn) {
    beepBtn.textContent = capBeep ? 'BEEP ON' : 'BEEP OFF';
    beepBtn.className = 'pill ' + (capBeep ? 'ok-on' : '');
  }

  const btn = document.getElementById('btn-capture');
  if (btn && !busy) {
    btn.disabled = false;
    btn.className = 'pill fx-on';
    btn.textContent = `CAPTURE ${capSecs}s`;
  }
}

function setCapBanner(mode, title, sub, pct) {
  const banner = document.getElementById('cap-banner');
  if (!banner) return;
  if (!mode) {
    banner.className = 'cap-banner';
    return;
  }
  banner.className = `cap-banner show ${mode}`;
  const tEl = document.getElementById('cap-banner-txt');
  if (tEl) tEl.textContent = title;
  const sEl = document.getElementById('cap-banner-sub');
  if (sEl) sEl.textContent = sub || '';
  const fEl = document.getElementById('cap-progress-fill');
  if (fEl && typeof pct === 'number') {
    fEl.style.width = Math.max(0, Math.min(100, pct)) + '%';
  }
}

export function cancelCountIn() {
  if (capTimer) { clearInterval(capTimer); capTimer = null; }
  capPhase = 'idle';
  setCapBanner(null);
  renderCaptureControls();
  showToast('Capture count-in cancelled');
}

async function startCaptureRecording() {
  if (capTimer) { clearInterval(capTimer); capTimer = null; }
  capPhase = 'recording';
  const secs = capSecs;
  let rem = secs;
  renderCaptureControls();

  const btn = document.getElementById('btn-capture');
  if (btn) {
    btn.disabled = true;
    btn.className = 'pill rec-on';
    btn.textContent = `● REC ${rem}s...`;
  }
  setCapBanner('recording', `● REC ${rem}s...`, `Capturing 4-tap audio (${secs}s)`, 0);

  capTimer = setInterval(() => {
    rem = Math.max(0, rem - 1);
    const pct = ((secs - rem) / secs) * 100;
    if (rem > 0) {
      if (btn) btn.textContent = `● REC ${rem}s...`;
      setCapBanner('recording', `● REC ${rem}s...`, `Capturing 4-tap audio (${secs}s)`, pct);
    } else {
      clearInterval(capTimer);
      capTimer = null;
      capPhase = 'analyzing';
      if (btn) {
        btn.className = 'pill fx-on';
        btn.textContent = 'ANALYZING...';
      }
      setCapBanner('analyzing', 'ANALYZING...', 'Computing 8-band spectra & stage metrics', 100);
    }
  }, 1000);

  try {
    const res = await fetch(`/api/capture?secs=${secs}`, { method: 'POST' });
    const rep = await res.json();
    if (rep.ok) {
      renderToneLabReport(rep);
      playCapDoneBlip();
    } else {
      showToast('Capture error: ' + (rep.error || 'unknown'));
    }
  } catch (e) {
    showToast('Capture request failed');
  } finally {
    if (capTimer) { clearInterval(capTimer); capTimer = null; }
    capPhase = 'idle';
    setCapBanner(null);
    renderCaptureControls();
  }
}

export function run4TapCapture() {
  if (capPhase === 'countin') {
    cancelCountIn();
    return;
  }
  if (capPhase === 'recording' || capPhase === 'analyzing') return;

  ensureCapAudioCtx();

  if (capCountIn > 0) {
    capPhase = 'countin';
    const total = capCountIn;
    let rem = total;
    renderCaptureControls();

    const btn = document.getElementById('btn-capture');
    const updateCountInUi = () => {
      if (btn) {
        btn.disabled = false;
        btn.className = 'pill warn-on';
        btn.textContent = `CANCEL (${rem}s)`;
      }
      const pct = ((total - rem + 1) / total) * 100;
      setCapBanner('countin', `GET READY ${rem}...`, 'Hands on guitar • tap button to cancel', pct);
    };

    updateCountInUi();
    playCapPip(880, 25, 0.18, 0);

    capTimer = setInterval(() => {
      rem -= 1;
      if (rem > 0) {
        updateCountInUi();
        playCapPip(880, 25, 0.18, 0);
      } else {
        clearInterval(capTimer);
        capTimer = null;
        playCapPip(1320, 40, 0.24, 0);
        startCaptureRecording();
      }
    }, 1000);
  } else {
    playCapPip(1320, 40, 0.24, 0);
    startCaptureRecording();
  }
}

export async function toggleReampDi() {
  try {
    const res = await fetch('/api/reamp', { method: 'POST' });
    const data = await res.json();
    if (!data.ok) showToast(data.error || 'Capture a DI first');
  } catch (e) {
    showToast('Re-amp toggle failed');
  }
}

export async function toggleTelemetryLog() {
  try {
    const res = await fetch('/api/telemetry_log', { method: 'POST' });
    const data = await res.json();
    if (data.ok && data.status) {
      const btn = document.getElementById('btn-tlog');
      const pathEl = document.getElementById('diag-tlog-path');
      if (btn) {
        btn.classList.toggle('ok-on', !!data.status.enabled);
        btn.textContent = data.status.enabled ? 'LOG: ON' : 'LOG: OFF';
      }
      if (pathEl) {
        if (data.status.enabled) {
          pathEl.style.display = 'block';
          pathEl.textContent = `Logging JSONL -> ${data.status.file_pattern}`;
        } else {
          pathEl.style.display = 'none';
          pathEl.textContent = '';
        }
      }
      showToast(
        data.status.enabled
          ? `Telemetry log ON (${data.status.log_dir})`
          : `Telemetry log OFF (${data.status.windows_logged} windows)`
      );
    } else {
      showToast(data.error || 'Telemetry log toggle failed');
    }
  } catch (e) {
    showToast('Telemetry log toggle failed');
  }
}

let lastToneLabReport = null;
let toneLabTap = 'final_out';
const TL_TAP_LABELS = {
  raw_di: 'RAW DI (PRE-AMP)',
  pre_cab: 'PRE-CAB (AMP + EQ)',
  post_cab: 'POST-CAB (CAB + POLISH)',
  final_out: 'FINAL OUT (POST-CAB + FX)',
};

export function setToneLabTap(tap) {
  toneLabTap = tap;
  if (lastToneLabReport) renderToneLabReport(lastToneLabReport);
}

export function renderToneLabReport(rep) {
  if (!rep || !rep.stages || !rep.spectra) return;
  lastToneLabReport = rep;
  const box = document.getElementById('tone-lab-report');
  if (!box) return;
  box.style.display = 'block';
  const s = rep.stages;
  const tapKey = rep.spectra[toneLabTap] ? toneLabTap : 'final_out';
  const sp = rep.spectra[tapKey];
  const f1 = (v) => Number(v || 0).toFixed(1);
  const fs1 = (v) => { const n = Number(v || 0); return (n >= 0 ? '+' : '') + n.toFixed(1); };

  document.getElementById('tl-stages').innerHTML =
    `<strong>${f1(rep.duration_s)}s @ ${rep.sample_rate}Hz</strong> • ` +
    `DI <strong>${f1(s.raw_di.peak_dbfs)}</strong> • Pre <strong>${f1(s.pre_cab.peak_dbfs)}</strong> • ` +
    `Post <strong>${f1(s.post_cab.peak_dbfs)}</strong> • Out <strong>${f1(s.final_out.peak_dbfs)} dBFS</strong> • ` +
    `Lim <strong>-${f1(rep.peak_limiter_gr_db)} dB</strong> • ` +
    `Glitches <strong style="color:${s.final_out.active_zero_glitches ? '#ef4444' : '#4cd982'}">${s.final_out.active_zero_glitches}</strong>`;

  const lblEl = document.getElementById('tl-spec-lbl');
  if (lblEl) lblEl.textContent = `SPECTRUM: ${TL_TAP_LABELS[tapKey] || tapKey}`;
  document.querySelectorAll('[data-tl-tap]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.tlTap === tapKey ? 'fx-on' : '');
  });
  const metaEl = document.getElementById('tl-spec-meta');
  if (metaEl) {
    metaEl.textContent = `Centroid ${Math.round(sp.spectral_centroid_hz || 0)} Hz • Fizz ${fs1(sp.fizz_ratio_db)} dB • Mud ${fs1(sp.mud_ratio_db)} dB`;
  }

  const vals = [
    sp.sub_60_120_db, sp.chug_120_250_db, sp.low_mid_250_500_db, sp.mid_500_1200_db,
    sp.upper_mid_1200_2800_db, sp.pres_2800_6000_db, sp.fizz_6000_12000_db, sp.air_12000_20000_db,
  ];
  const bandsEl = document.getElementById('tl-bands');
  bandsEl.innerHTML = vals.map((db, idx) => {
    const pct = Math.max(6, Math.min(100, ((db + 42) / 42) * 100));
    const col = idx === 6 && sp.fizz_ratio_db > -13 ? '#f59e0b'
      : idx === 1 && sp.mud_ratio_db > 9 ? '#fb7185'
      : idx >= 6 ? '#60a5fa' : '#4cd982';
    return `<div title="${f1(db)} dB" style="height:${pct}%;background:${col};border-radius:3px 3px 0 0;opacity:0.9;"></div>`;
  }).join('');

  document.getElementById('tl-hints').textContent = (rep.hints || []).join(' • ');
  document.getElementById('tl-path').textContent = rep.files ? `Latest: ${rep.files.latest_dir}` : '';
}
