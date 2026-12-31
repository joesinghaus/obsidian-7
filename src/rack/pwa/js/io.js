// I/O & Rig: MIDI Map, Show Mode, Custom Cab IR A/B uploads, and Tone Lab 4-Tap Capture.

import { ACCENTS, pad2, send, showToast, store, updateSliderFill } from './state.js';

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
  click_toggle: 'IEM Click',
  looper_rec_play: 'Looper Rec/Play',
  looper_stop_clear: 'Looper Stop/Clr',
  looper_undo: 'Looper Undo',
  backing_trigger: 'Backing Track',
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
      'prev_song', 'next_song', 'tap_tempo', 'tuner', 'click_toggle',
      'room_thump', 'wah', 'volume_swell',
    ],
  },
  {
    title: 'Live Wet Looper & Intro (CC)',
    actions: [
      'looper_rec_play', 'looper_stop_clear', 'looper_undo', 'backing_trigger',
    ],
  },
];

const MIDI_CHANNEL_ORDER = ['acoustic', 'clean', 'crunch', 'rhythm', 'lead'];

const FCB_SHORT_LABELS = {
  'Prev Song': '◀ Song',
  'Next Song': 'Song ▶',
  'Stage Tuner': 'Tuner',
  'Tap Tempo': 'Tap',
  'IEM Click': 'Click',
  'Looper Rec/Play': 'Loop R/P',
  'Looper Stop/Clr': 'Loop Stp',
  'Looper Undo': 'Loop Und',
  'Mark V EQ': 'Mark EQ',
  Compressor: 'Comp',
  Harmonizer: 'Harm',
};

let midiLedTimer = null;
let fcbLayoutsCache = [];
let selectedFcbLayout = 'stage_all_in_one';
let selectedFcbBank = 0;

const IO_SUBTABS = ['audio', 'presets', 'midi', 'lab', 'system'];
let activeIoSubtab = 'audio';

export function getActiveIoSubtab() {
  return activeIoSubtab;
}

export function switchIoSubtab(sub, { persist = true, refresh = true } = {}) {
  const target = IO_SUBTABS.includes(sub) ? sub : 'audio';
  activeIoSubtab = target;
  document.querySelectorAll('[data-io-sub]').forEach((b) => {
    const active = b.dataset.ioSub === target;
    b.classList.toggle('active', active);
    b.setAttribute('aria-selected', active ? 'true' : 'false');
  });
  IO_SUBTABS.forEach((t) => {
    const pane = document.getElementById(`io-pane-${t}`);
    if (pane) pane.classList.toggle('active', t === target);
  });
  if (persist) {
    try {
      sessionStorage.setItem('obsidian7_io_subtab', target);
    } catch (_) {}
  }
  if (refresh && target === 'lab') refreshRecorder(false);
}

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
  feed.replaceChildren();
  if (!evs.length) {
    feed.textContent = 'Waiting for MIDI input... stomp a pedal or move Exp A/B.';
    return;
  }
  const frag = document.createDocumentFragment();
  evs.slice().reverse().forEach((e) => {
    const row = document.createElement('div');
    const chSpan = document.createElement('span');
    chSpan.style.color = '#64748b';
    chSpan.textContent = `Ch ${e.channel}`;

    const code = document.createElement('code');
    code.style.color = '#7dd3fc';
    const kind = String(e.kind || '').toUpperCase();
    const valPart = e.value !== null && e.value !== undefined ? ` = ${e.value}` : '';
    code.textContent = `${kind} ${e.number}${valPart}`;

    row.append(chSpan, document.createTextNode(' '), code);

    if (e.mapped_action) {
      const actEl = document.createElement('strong');
      actEl.style.color = e.learned ? '#fbbf24' : '#e2e8f0';
      actEl.textContent = MIDI_ACTION_LABELS[e.mapped_action] || String(e.mapped_action);
      row.append(document.createTextNode(' → '), actEl);
    } else {
      const unm = document.createElement('span');
      unm.style.color = '#64748b';
      unm.textContent = '(unmapped)';
      row.append(document.createTextNode(' '), unm);
    }

    if (e.learned) {
      const badge = document.createElement('span');
      badge.style.color = '#fbbf24';
      badge.style.fontWeight = '700';
      badge.textContent = '[LEARNED]';
      row.append(document.createTextNode(' '), badge);
    }

    frag.appendChild(row);
  });
  feed.appendChild(frag);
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

  const buildRow = (label, valTxt, codeClass, armed, onLearn) => {
    const row = document.createElement('div');
    row.className = 'midi-learn-row' + (armed ? ' armed' : '');
    const info = document.createElement('span');
    info.className = 'midi-learn-info';
    const lblEl = document.createElement('span');
    lblEl.className = 'midi-learn-lbl';
    lblEl.textContent = label;
    const codeEl = document.createElement('span');
    codeEl.className = 'midi-learn-code' + (codeClass ? ' ' + codeClass : '');
    codeEl.textContent = valTxt;
    info.append(lblEl, codeEl);

    const btn = document.createElement('button');
    btn.className = 'midi-learn-btn' + (armed ? ' armed' : '');
    btn.textContent = armed ? 'STOMP…' : 'LEARN';
    btn.onclick = onLearn;

    row.append(info, btn);
    return row;
  };

  const buildSection = (title, rowNodes) => {
    const sec = document.createElement('div');
    sec.className = 'midi-learn-sec';
    const hd = document.createElement('div');
    hd.className = 'midi-learn-hd';
    hd.textContent = title;
    const grid = document.createElement('div');
    grid.className = 'midi-learn-grid';
    grid.append(...rowNodes);
    sec.append(hd, grid);
    return sec;
  };

  const chRowNodes = MIDI_CHANNEL_ORDER.map((ch) => {
    const pc = pcByChannel[ch];
    const armed = !!(learn && learn.kind === 'pc' && learn.channel === ch);
    const valTxt = pc !== undefined ? `PC ${pc}` : '--';
    const label = ch.charAt(0).toUpperCase() + ch.slice(1);
    return buildRow(label, valTxt, pc !== undefined ? 'mapped' : '', armed, () => armMidiLearn('pc', ch));
  });

  const ccSecNodes = MIDI_LEARN_GROUPS.map((grp) => {
    const rowNodes = grp.actions.map((act) => {
      const ccs = (ccByAction[act] || []).sort((a, b) => a - b);
      const armed = !!(learn && learn.kind === 'cc' && learn.action === act);
      const valTxt = ccs.length ? `CC ${ccs.join('/')}` : '--';
      const lbl = MIDI_ACTION_LABELS[act] || act;
      return buildRow(lbl, valTxt, ccs.length ? 'mapped-cc' : '', armed, () => armMidiLearn('cc', act));
    });
    return buildSection(grp.title, rowNodes);
  });

  bodyEl.replaceChildren(buildSection('Channels (PC)', chRowNodes), ...ccSecNodes);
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
      sel.replaceChildren();
      if (!ports.length) {
        const opt = document.createElement('option');
        opt.value = '';
        opt.textContent = 'No MIDI OUT ports detected';
        sel.appendChild(opt);
      } else {
        ports.forEach((p) => {
          const opt = document.createElement('option');
          opt.value = p;
          opt.textContent = p;
          sel.appendChild(opt);
        });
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

  const buildTile = (p) => {
    const midiRaw = String(p.midi || '');
    const shortCode = midiRaw.replace(/\s*\(.*\)$/, '');
    const kindClass = midiRaw.startsWith('PC')
      ? 'pc'
      : (midiRaw.includes('127/0') ? 'tog' : 'trig');
    const name = FCB_SHORT_LABELS[p.label] || String(p.label || '');

    const tile = document.createElement('div');
    tile.className = 'fcb-pedal';
    tile.title = `Pedal ${p.pedal}: ${p.label} — ${midiRaw}`;

    const top = document.createElement('div');
    top.className = 'fcb-pedal-top';
    const numEl = document.createElement('span');
    numEl.className = 'fcb-num';
    numEl.textContent = String(p.pedal);
    const dotEl = document.createElement('span');
    dotEl.className = `fcb-dot ${kindClass}`;
    top.append(numEl, dotEl);

    const nameEl = document.createElement('div');
    nameEl.className = 'fcb-name';
    nameEl.textContent = name;

    const codeEl = document.createElement('div');
    codeEl.className = 'fcb-code';
    codeEl.textContent = shortCode;

    tile.append(top, nameEl, codeEl);
    return tile;
  };

  const buildRow = (pedals) => {
    const row = document.createElement('div');
    row.className = 'fcb-row';
    pedals.forEach((p) => row.appendChild(buildTile(p)));
    return row;
  };

  const expA = String(lay.exp_a || '').replace(/,\s*0-127\)/, ')');
  const expB = String(lay.exp_b || '').replace(/,\s*0-127\)/, ')');
  const exprBar = document.createElement('div');
  exprBar.className = 'fcb-expr-bar';
  const expASpan = document.createElement('span');
  expASpan.textContent = `Ch ${lay.midi_channel} • Exp A: ${expA}`;
  const expBSpan = document.createElement('span');
  expBSpan.textContent = `Exp B: ${expB}`;
  exprBar.append(expASpan, expBSpan);

  el.replaceChildren(buildRow(topRow), buildRow(botRow), exprBar);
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
    if (slider.dataset.dragging !== '1') slider.value = capSecs;
    updateSliderFill(slider);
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

  const stagesEl = document.getElementById('tl-stages');
  if (stagesEl) {
    const mkStrong = (txt, color) => {
      const el = document.createElement('strong');
      el.textContent = txt;
      if (color) el.style.color = color;
      return el;
    };
    const glitches = Number(s.final_out.active_zero_glitches || 0);
    stagesEl.replaceChildren(
      mkStrong(`${f1(rep.duration_s)}s @ ${Number(rep.sample_rate || 0)}Hz`),
      document.createTextNode(' • DI '),
      mkStrong(f1(s.raw_di.peak_dbfs)),
      document.createTextNode(' • Pre '),
      mkStrong(f1(s.pre_cab.peak_dbfs)),
      document.createTextNode(' • Post '),
      mkStrong(f1(s.post_cab.peak_dbfs)),
      document.createTextNode(' • Out '),
      mkStrong(`${f1(s.final_out.peak_dbfs)} dBFS`),
      document.createTextNode(' • Lim '),
      mkStrong(`-${f1(rep.peak_limiter_gr_db)} dB`),
      document.createTextNode(' • Glitches '),
      mkStrong(String(glitches), glitches ? '#ef4444' : '#4cd982')
    );
  }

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
  if (bandsEl) {
    bandsEl.replaceChildren();
    vals.forEach((db, idx) => {
      const pct = Math.max(6, Math.min(100, ((db + 42) / 42) * 100));
      const col = idx === 6 && sp.fizz_ratio_db > -13 ? '#f59e0b'
        : idx === 1 && sp.mud_ratio_db > 9 ? '#fb7185'
        : idx >= 6 ? '#60a5fa' : '#4cd982';
      const bar = document.createElement('div');
      bar.title = `${f1(db)} dB`;
      bar.style.height = `${pct}%`;
      bar.style.background = col;
      bar.style.borderRadius = '3px 3px 0 0';
      bar.style.opacity = '0.9';
      bandsEl.appendChild(bar);
    });
  }

  document.getElementById('tl-hints').textContent = (rep.hints || []).join(' • ');
  document.getElementById('tl-path').textContent = rep.files ? `Latest: ${rep.files.latest_dir}` : '';
}

// ── Always-On 24-bit Audio Recorder & Takes ──
let recorderTransientError = null;
let activePlayingFile = null;
let lastTelemetryEnabled = false;
let lastTelemetryTakeCount = null;
let lastTelemetryRecording = false;
let recorderRefreshTimer = null;
let recorderFetchInFlight = false;
let recorderFetchSeq = 0;
let recorderLatestAppliedSeq = 0;
let recorderPendingRefresh = false;
let recorderPendingForceInputs = false;
let lastTopBadgeSig = '';
let lastCardPillSig = '';

function formatRecDuration(secs) {
  const total = Math.max(0, Math.floor(Number(secs) || 0));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) return `${h}:${pad2(m)}:${pad2(s)}`;
  return `${m}:${pad2(s)}`;
}

function formatRecBytes(bytes) {
  const b = Math.max(0, Number(bytes) || 0);
  if (b >= 1e9) return `${(b / 1e9).toFixed(2)} GB`;
  if (b >= 1e6) return `${(b / 1e6).toFixed(b >= 1e8 ? 0 : 1)} MB`;
  if (b >= 1e3) return `${(b / 1e3).toFixed(1)} KB`;
  return `${Math.round(b)} B`;
}

function formatTakeTimestamp(take) {
  const unix = Number(take.modified_unix || 0);
  if (unix > 0) {
    const d = new Date(unix * 1000);
    if (!Number.isNaN(d.getTime())) {
      const y = d.getFullYear();
      const mo = pad2(d.getMonth() + 1);
      const day = pad2(d.getDate());
      const hh = pad2(d.getHours());
      const mm = pad2(d.getMinutes());
      const ss = pad2(d.getSeconds());
      return `${y}-${mo}-${day} ${hh}:${mm}:${ss}`;
    }
  }
  const m = String(take.filename || '').match(/^rec_(\d{4}-\d{2}-\d{2})_(\d{2})-(\d{2})-(\d{2})/);
  if (m) return `${m[1]} ${m[2]}:${m[3]}:${m[4]}`;
  return String(take.filename || 'take');
}

function renderRecorderLiveStatus(enabled, recordingNow, activeSecs) {
  const dur = formatRecDuration(activeSecs);

  // Topbar compact REC / Armed badge
  const topB = document.getElementById('badge-rec');
  if (topB) {
    const topSig = recordingNow ? `live:${dur}` : (enabled ? 'armed' : 'off');
    if (topSig !== lastTopBadgeSig) {
      lastTopBadgeSig = topSig;
      if (recordingNow) {
        topB.className = 'rec-top-badge live';
        const dot = document.createElement('span');
        dot.className = 'rec-dot';
        topB.replaceChildren(dot, document.createTextNode('REC'));
        topB.title = `Recording take (${dur}) — tap to open Recorder`;
        topB.style.display = 'inline-flex';
      } else if (enabled) {
        topB.className = 'rec-top-badge armed';
        const dot = document.createElement('span');
        dot.className = 'rec-dot';
        topB.replaceChildren(dot);
        topB.title = 'Always-On Recorder Armed — tap to open Recorder';
        topB.style.display = 'inline-flex';
      } else {
        topB.style.display = 'none';
      }
    }
  }

  // Recorder card header pill & toggle button
  const pill = document.getElementById('rec-status-pill');
  const toggleBtn = document.getElementById('btn-rec-toggle');
  const cardSig = recordingNow ? `live:${dur}` : (enabled ? 'armed' : 'off');
  if (cardSig !== lastCardPillSig) {
    lastCardPillSig = cardSig;
    if (pill) {
      if (recordingNow) {
        pill.textContent = `● REC ${dur}`;
        pill.className = 'rec-status-pill live';
      } else if (enabled) {
        pill.textContent = 'ARMED (AUTO)';
        pill.className = 'rec-status-pill armed';
      } else {
        pill.textContent = 'OFF';
        pill.className = 'rec-status-pill';
      }
    }
    if (toggleBtn) {
      toggleBtn.className = 'pill ' + (enabled ? 'ok-on' : '');
      toggleBtn.textContent = 'AUTO-RECORD';
    }
    const subDot = document.getElementById('io-sub-rec-dot');
    if (subDot) {
      subDot.className = 'io-sub-dot' + (recordingNow ? ' live' : (enabled ? ' armed' : ''));
    }
  }
}

function renderRecorderError(status) {
  const errEl = document.getElementById('rec-error-box');
  if (!errEl) return;
  const msgs = [];
  if (recorderTransientError) msgs.push(recorderTransientError);
  else if (status && status.last_error) msgs.push(status.last_error);
  if (status && status.dropped_frames > 0) {
    msgs.push(`Dropped frames: ${status.dropped_frames} (storage write too slow)`);
  }
  if (msgs.length) {
    errEl.textContent = msgs.join(' • ');
    errEl.style.display = 'block';
  } else {
    errEl.style.display = 'none';
    errEl.textContent = '';
  }
}

function renderRecorderTakes() {
  const listEl = document.getElementById('rec-takes-list');
  if (!listEl) return;
  const takes = store.recorderTakes || [];
  listEl.replaceChildren();

  if (!takes.length) {
    const empty = document.createElement('div');
    empty.className = 'rec-empty';
    empty.textContent = 'No recorded takes yet. Enable AUTO-RECORD and play — silence-gated 24-bit WAV takes appear here automatically.';
    listEl.appendChild(empty);
    return;
  }

  takes.forEach((take) => {
    const row = document.createElement('div');
    const isPlayingWet = activePlayingFile === take.filename;
    const isPlayingDi = !!(take.di_filename && activePlayingFile === take.di_filename);
    row.className = 'rec-take-row' + ((isPlayingWet || isPlayingDi) ? ' playing' : '');

    const meta = document.createElement('div');
    meta.className = 'rec-take-meta';

    const left = document.createElement('div');
    left.className = 'rec-take-left';

    const ts = document.createElement('span');
    ts.className = 'rec-take-ts';
    const tsLabel = formatTakeTimestamp(take);
    ts.textContent = tsLabel;

    const ch = String(take.channel || 'rhythm').toLowerCase();
    const chBadge = document.createElement('span');
    chBadge.className = 'rec-ch-badge';
    chBadge.textContent = ch.toUpperCase();
    const chCol = ACCENTS[ch] || '#9aa4b8';
    chBadge.style.borderColor = chCol;
    chBadge.style.color = chCol;

    left.append(ts, chBadge);

    const stats = document.createElement('span');
    stats.className = 'rec-take-stats';
    stats.textContent = `${formatRecDuration(take.duration_secs)} · ${formatRecBytes(take.size_bytes)}`;

    meta.append(left, stats);

    const acts = document.createElement('div');
    acts.className = 'rec-take-acts';

    const playWetBtn = document.createElement('button');
    playWetBtn.type = 'button';
    playWetBtn.className = 'rec-act-btn' + (isPlayingWet ? ' active' : '');
    playWetBtn.textContent = isPlayingWet ? '■ WET' : '▶ WET';
    playWetBtn.title = `Play Wet 24-bit stereo (${take.filename})`;
    playWetBtn.onclick = () => {
      if (isPlayingWet) closeRecorderPlayer();
      else playRecorderTake(take.filename, 'wet', `${tsLabel} · ${ch.toUpperCase()} (WET)`);
    };
    acts.appendChild(playWetBtn);

    if (take.di_filename) {
      const playDiBtn = document.createElement('button');
      playDiBtn.type = 'button';
      playDiBtn.className = 'rec-act-btn' + (isPlayingDi ? ' active-di' : '');
      playDiBtn.textContent = isPlayingDi ? '■ DI' : '▶ DI';
      playDiBtn.title = `Play Dry DI 24-bit mono (${take.di_filename})`;
      playDiBtn.onclick = () => {
        if (isPlayingDi) closeRecorderPlayer();
        else playRecorderTake(take.di_filename, 'di', `${tsLabel} · ${ch.toUpperCase()} (DRY DI)`);
      };
      acts.appendChild(playDiBtn);
    }

    const dlWet = document.createElement('a');
    dlWet.className = 'rec-act-btn';
    dlWet.href = `/api/recordings/${encodeURIComponent(take.filename)}?download=1`;
    dlWet.setAttribute('download', take.filename);
    dlWet.textContent = '↓ WET';
    dlWet.title = `Download Wet WAV (${formatRecBytes(take.size_bytes)})`;
    acts.appendChild(dlWet);

    if (take.di_filename) {
      const dlDi = document.createElement('a');
      dlDi.className = 'rec-act-btn';
      dlDi.href = `/api/recordings/${encodeURIComponent(take.di_filename)}?download=1`;
      dlDi.setAttribute('download', take.di_filename);
      dlDi.textContent = '↓ DI';
      dlDi.title = `Download Dry DI WAV (${formatRecBytes(take.di_size_bytes || 0)})`;
      acts.appendChild(dlDi);
    }

    const delBtn = document.createElement('button');
    delBtn.type = 'button';
    delBtn.className = 'rec-act-btn del';
    delBtn.textContent = '✕';
    delBtn.title = 'Delete take (wet + DI)';
    delBtn.onclick = () => deleteRecorderTake(take.filename, tsLabel);
    acts.appendChild(delBtn);

    row.append(meta, acts);
    listEl.appendChild(row);
  });
}

export function renderRecorderCard(forceInputs = false) {
  const st = store.recorderStatus;
  if (!st) return;

  renderRecorderLiveStatus(!!st.enabled, !!st.recording_now, st.active_take_secs || 0);

  const diBtn = document.getElementById('btn-rec-di');
  if (diBtn) {
    diBtn.className = 'pill ' + (st.record_dry_di ? 'fx-on' : '');
    diBtn.textContent = st.record_dry_di ? '24-BIT DRY DI: ON' : '24-BIT DRY DI: OFF';
  }

  const dirIn = document.getElementById('rec-dir-input');
  if (dirIn && (forceInputs || document.activeElement !== dirIn)) {
    dirIn.value = st.dir || '';
  }

  const gbIn = document.getElementById('rec-maxgb-input');
  if (gbIn && (forceInputs || document.activeElement !== gbIn)) {
    const gb = Number(st.max_gb || 5.0);
    gbIn.value = Number.isInteger(gb) ? String(gb) : gb.toFixed(1);
  }

  renderRecorderError(st);

  const usedBytes = Number(st.used_bytes || 0);
  const maxGb = Math.max(0.1, Number(st.max_gb || 5.0));
  const maxBytes = maxGb * 1e9;
  const pct = Math.max(0, Math.min(100, (usedBytes / maxBytes) * 100));
  const takeCount = Number(st.take_count ?? (store.recorderTakes || []).length);

  const usageTxt = document.getElementById('rec-usage-txt');
  if (usageTxt) {
    usageTxt.textContent = `${formatRecBytes(usedBytes)} / ${maxGb.toFixed(1)} GB · ${takeCount} ${takeCount === 1 ? 'take' : 'takes'}`;
  }
  const usageFill = document.getElementById('rec-usage-fill');
  if (usageFill) {
    usageFill.style.width = `${pct.toFixed(1)}%`;
    usageFill.className = 'rec-usage-fill' + (pct >= 95 ? ' full' : (pct >= 80 ? ' warn' : ''));
  }

  renderRecorderTakes();
}

export function playRecorderTake(filename, kind, label) {
  const player = document.getElementById('rec-player');
  const audio = document.getElementById('rec-audio');
  const titleEl = document.getElementById('rec-player-title');
  if (!player || !audio) return;

  activePlayingFile = filename;
  if (titleEl) titleEl.textContent = `Playing: ${label || filename}`;
  player.style.display = 'block';
  const url = `/api/recordings/${encodeURIComponent(filename)}`;
  if (audio.getAttribute('src') !== url) {
    audio.src = url;
  }
  audio.play().catch(() => {});
  renderRecorderTakes();
}

export function closeRecorderPlayer() {
  const player = document.getElementById('rec-player');
  const audio = document.getElementById('rec-audio');
  if (audio) {
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
  }
  if (player) player.style.display = 'none';
  activePlayingFile = null;
  renderRecorderTakes();
}

export async function refreshRecorder(forceInputs = false) {
  if (recorderFetchInFlight) {
    recorderPendingRefresh = true;
    if (forceInputs) recorderPendingForceInputs = true;
    return;
  }
  recorderFetchInFlight = true;
  const seq = ++recorderFetchSeq;
  try {
    const res = await fetch('/api/recordings');
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const data = await res.json();
    if (seq >= recorderLatestAppliedSeq && data && data.status) {
      recorderLatestAppliedSeq = seq;
      store.recorderStatus = data.status;
      store.recorderTakes = Array.isArray(data.takes) ? data.takes : [];
      if (!data.status.last_error) recorderTransientError = null;
      lastTelemetryTakeCount = data.status.take_count;
      renderRecorderCard(forceInputs);
    }
  } catch (e) {
    // Non-fatal on transient offline state
  } finally {
    recorderFetchInFlight = false;
    if (recorderPendingRefresh) {
      const nextForce = recorderPendingForceInputs;
      recorderPendingRefresh = false;
      recorderPendingForceInputs = false;
      refreshRecorder(nextForce);
    }
  }
}

async function postRecorderUpdate(payload, { forceInputs = false, toastMsg = null } = {}) {
  try {
    const res = await fetch('/api/recorder', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      recorderTransientError = data.error || `Recorder update failed (HTTP ${res.status})`;
      renderRecorderError(store.recorderStatus);
      showToast(recorderTransientError);
      return false;
    }
    recorderTransientError = null;
    recorderLatestAppliedSeq = ++recorderFetchSeq;
    store.recorderStatus = data;
    renderRecorderCard(forceInputs);
    if (toastMsg) showToast(toastMsg);
    return true;
  } catch (e) {
    recorderTransientError = 'Recorder request failed (network error)';
    renderRecorderError(store.recorderStatus);
    showToast(recorderTransientError);
    return false;
  }
}

export async function toggleRecorderEnabled() {
  const cur = store.recorderStatus ? !!store.recorderStatus.enabled : lastTelemetryEnabled;
  const ok = await postRecorderUpdate({ enabled: !cur });
  if (ok) refreshRecorder(false);
}

export async function toggleRecorderDryDi() {
  const cur = store.recorderStatus ? !!store.recorderStatus.record_dry_di : true;
  await postRecorderUpdate(
    { record_dry_di: !cur },
    { toastMsg: !cur ? '24-bit Dry DI recording ON' : '24-bit Dry DI recording OFF' }
  );
}

export async function applyRecorderConfig() {
  const dirIn = document.getElementById('rec-dir-input');
  const gbIn = document.getElementById('rec-maxgb-input');
  const dir = dirIn ? dirIn.value.trim() : '';
  const maxGb = gbIn ? parseFloat(gbIn.value) : NaN;
  if (!dir) {
    recorderTransientError = 'Recording folder path cannot be empty';
    renderRecorderError(store.recorderStatus);
    showToast(recorderTransientError);
    return;
  }
  if (!Number.isFinite(maxGb) || maxGb < 0.1) {
    recorderTransientError = 'Max GB must be at least 0.1';
    renderRecorderError(store.recorderStatus);
    showToast(recorderTransientError);
    return;
  }
  const ok = await postRecorderUpdate(
    { dir, max_gb: maxGb },
    { forceInputs: true, toastMsg: 'Recorder folder & quota saved' }
  );
  if (ok) refreshRecorder(true);
}

export async function deleteRecorderTake(filename, label) {
  if (!confirm(`Delete recorded take "${label || filename}" (and paired Dry DI)?`)) return;
  try {
    const res = await fetch(`/api/recordings/${encodeURIComponent(filename)}`, {
      method: 'DELETE',
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      const err = data.error || `Delete failed (HTTP ${res.status})`;
      recorderTransientError = err;
      renderRecorderError(store.recorderStatus);
      showToast(err);
      return;
    }
    const base = filename.endsWith('.wav') ? filename.slice(0, -4) : filename;
    if (activePlayingFile === filename || activePlayingFile === `${base}_di.wav`) {
      closeRecorderPlayer();
    }
    recorderTransientError = null;
    recorderLatestAppliedSeq = ++recorderFetchSeq;
    if (data.status) store.recorderStatus = data.status;
    if (Array.isArray(data.takes)) store.recorderTakes = data.takes;
    if (store.recorderStatus) lastTelemetryTakeCount = store.recorderStatus.take_count;
    renderRecorderCard(false);
    showToast('Deleted recorded take');
  } catch (e) {
    showToast('Failed to delete take');
  }
}

function scheduleRecorderRefresh() {
  if (recorderRefreshTimer) clearTimeout(recorderRefreshTimer);
  recorderRefreshTimer = setTimeout(() => {
    recorderRefreshTimer = null;
    refreshRecorder(false);
  }, 220);
}

export function syncRecorderTelemetry(t) {
  if (typeof t.recorder_enabled !== 'boolean') return;
  const enabled = t.recorder_enabled;
  const recordingNow = !!t.recorder_recording;
  const activeSecs = t.recorder_active_secs || 0;
  const takeCount = typeof t.recorder_take_count === 'number' ? t.recorder_take_count : null;

  if (store.recorderStatus) {
    store.recorderStatus.enabled = enabled;
    store.recorderStatus.recording_now = recordingNow;
    store.recorderStatus.active_take_secs = activeSecs;
    if (takeCount !== null) store.recorderStatus.take_count = takeCount;
  }

  renderRecorderLiveStatus(enabled, recordingNow, activeSecs);

  const takeCountChanged =
    takeCount !== null &&
    lastTelemetryTakeCount !== null &&
    takeCount !== lastTelemetryTakeCount;
  const justFinishedTake = lastTelemetryRecording && !recordingNow;

  if (takeCount !== null) lastTelemetryTakeCount = takeCount;
  lastTelemetryEnabled = enabled;
  lastTelemetryRecording = recordingNow;

  if (takeCountChanged || justFinishedTake) {
    scheduleRecorderRefresh();
  }
}

// =========================================================================
// DI AUTO-CALIBRATION WIZARD (3-2-1 COUNT-IN + 3s PEAK LISTEN + GLOBAL APPLY)
// =========================================================================
let diCalPhase = 'idle'; // 'idle' | 'countin' | 'listening'
let diCalTimer = null;
let diCalHideTimer = null;
let diCalMaxPeak = 0;
let diCalListenStartMs = 0;

function setDiCalBanner(mode, title, sub, pct) {
  const banner = document.getElementById('di-cal-banner');
  if (!banner) return;
  if (!mode) {
    banner.className = 'cap-banner';
    return;
  }
  banner.className = `cap-banner show ${mode}`;
  const tEl = document.getElementById('di-cal-banner-txt');
  if (tEl) tEl.textContent = title;
  const sEl = document.getElementById('di-cal-banner-sub');
  if (sEl) sEl.textContent = sub || '';
  const fEl = document.getElementById('di-cal-progress-fill');
  if (fEl && typeof pct === 'number') {
    fEl.style.width = Math.max(0, Math.min(100, pct)) + '%';
  }
}

function resetDiCalBtn() {
  const btn = document.getElementById('btn-di-cal');
  if (btn) {
    btn.className = 'pill fx-on';
    btn.textContent = 'AUTO-CALIBRATE';
    btn.disabled = false;
  }
}

export function feedDiCalibrationTelemetry(inPeak, inPeakHold) {
  if (diCalPhase !== 'listening') return;
  const inst = Number(inPeak) || 0;
  // Wait 180 ms after reset_peak_hold before trusting in_peak_hold so pre-calibration peaks don't leak in
  const hold = (performance.now() - diCalListenStartMs) > 180 ? (Number(inPeakHold) || 0) : 0;
  const v = Math.max(inst, hold);
  if (v > diCalMaxPeak) diCalMaxPeak = v;
}

export function cancelDiCalibration() {
  if (diCalTimer) { clearInterval(diCalTimer); diCalTimer = null; }
  diCalPhase = 'idle';
  diCalMaxPeak = 0;
  setDiCalBanner(null);
  resetDiCalBtn();
}

async function finishDiCalibration() {
  if (diCalTimer) { clearInterval(diCalTimer); diCalTimer = null; }
  const peak = diCalMaxPeak;
  diCalPhase = 'idle';
  resetDiCalBtn();

  if (peak < 0.004) {
    setDiCalBanner(
      'countin',
      'NO GUITAR SIGNAL DETECTED',
      'Peak below -48 dBFS — check guitar volume, cable, or interface gain',
      0,
    );
    showToast('No guitar signal detected during calibration');
    if (diCalHideTimer) clearTimeout(diCalHideTimer);
    diCalHideTimer = setTimeout(() => setDiCalBanner(null), 5500);
    return;
  }

  const peakDb = 20 * Math.log10(Math.max(peak, 1e-5));
  const curTrim = Number(store.params.input_db || 0);
  const rawDb = peakDb - curTrim;
  // Target -9.0 dBFS (dead center of -12..-6 dBFS calibration sweet spot)
  const targetTrim = Math.max(-18.0, Math.min(18.0, Math.round((-9.0 - rawDb) * 2) / 2));
  const adcHot = peak >= 0.995;

  try {
    const res = await fetch('/api/input/apply_global', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ input_db: targetTrim }),
    });
    const d = await res.json();
    if (d && d.ok) {
      playCapDoneBlip();
      const trimTxt = `${d.input_db >= 0 ? '+' : ''}${Number(d.input_db).toFixed(1)} dB`;
      const warn = adcHot ? ' • ADC HOT: lower interface gain knob slightly' : '';
      setDiCalBanner(
        adcHot ? 'countin' : 'ok',
        `CALIBRATED → ${trimTxt} (GLOBAL)`,
        `Peak ${peakDb.toFixed(1)} dBFS • stamped ${d.presets_updated} presets & ${d.scenes_updated} scenes${warn}`,
        100,
      );
      if (diCalHideTimer) clearTimeout(diCalHideTimer);
      diCalHideTimer = setTimeout(() => setDiCalBanner(null), 8000);
    } else {
      showToast('Calibration failed: ' + ((d && d.error) || 'unknown'));
      setDiCalBanner(null);
    }
  } catch (_) {
    showToast('Calibration request failed');
    setDiCalBanner(null);
  }
}

export function runDiCalibration() {
  if (diCalPhase !== 'idle') {
    cancelDiCalibration();
    showToast('DI calibration cancelled');
    return;
  }
  if (diCalHideTimer) { clearTimeout(diCalHideTimer); diCalHideTimer = null; }
  ensureCapAudioCtx();

  const btn = document.getElementById('btn-di-cal');
  diCalPhase = 'countin';
  let rem = 3;

  const updateCountIn = () => {
    if (btn) {
      btn.className = 'pill warn-on';
      btn.textContent = `CANCEL (${rem}s)`;
    }
    setDiCalBanner(
      'countin',
      `GET READY ${rem}...`,
      'Grab guitar & pick — prepare to chug your loudest low B',
      ((3 - rem + 1) / 3) * 100,
    );
  };

  updateCountIn();
  playCapPip(880, 25, 0.18, 0);

  diCalTimer = setInterval(() => {
    rem -= 1;
    if (rem > 0) {
      updateCountIn();
      playCapPip(880, 25, 0.18, 0);
    } else {
      clearInterval(diCalTimer);
      diCalTimer = null;
      playCapPip(1320, 40, 0.24, 0);

      // Phase 2: 3-second peak listening window (reset RT 48 kHz peak-hold for sample-accurate detection)
      send({ cmd: 'reset_peak_hold' });
      diCalPhase = 'listening';
      diCalMaxPeak = 0;
      const started = performance.now();
      diCalListenStartMs = started;
      const listenMs = 3000;
      if (btn) {
        btn.className = 'pill rec-on';
        btn.textContent = 'CANCEL';
      }
      setDiCalBanner('recording', 'CHUG HARDEST LOW-B (3.0s)...', 'Listening for peak DI level...', 0);

      diCalTimer = setInterval(() => {
        const elapsed = performance.now() - started;
        const left = Math.max(0, (listenMs - elapsed) / 1000);
        const pct = Math.min(100, (elapsed / listenMs) * 100);
        const pkTxt = diCalMaxPeak > 0.004
          ? `Peak ${(20 * Math.log10(diCalMaxPeak)).toFixed(1)} dBFS`
          : 'Waiting for guitar signal...';
        if (elapsed >= listenMs) {
          finishDiCalibration();
        } else {
          setDiCalBanner('recording', `CHUG HARDEST LOW-B (${left.toFixed(1)}s)...`, pkTxt, pct);
        }
      }, 100);
    }
  }, 1000);
}

export async function applyInputDbAll() {
  const cur = Number(store.params.input_db || 0);
  try {
    const res = await fetch('/api/input/apply_global', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ input_db: cur }),
    });
    const d = await res.json();
    if (!d || !d.ok) {
      showToast('Apply failed: ' + ((d && d.error) || 'unknown'));
    }
  } catch (_) {
    showToast('Failed to apply global input trim');
  }
}

// =========================================================================
// CONFIRMED PI POWER CONTROLS & RIG BACKUP (.ZIP)
// =========================================================================
let pendingModalAction = null;

function openConfirmModal({ title, body, okLabel, okClass, onConfirm }) {
  const modal = document.getElementById('sys-confirm-modal');
  const titleEl = document.getElementById('sys-modal-title');
  const bodyEl = document.getElementById('sys-modal-body');
  const okBtn = document.getElementById('sys-modal-ok');
  if (!modal || !titleEl || !bodyEl || !okBtn) return;

  pendingModalAction = onConfirm;
  titleEl.textContent = title;
  bodyEl.textContent = body;
  okBtn.textContent = okLabel || 'CONFIRM';
  okBtn.className = 'pill ' + (okClass || 'mute-on');
  okBtn.disabled = false;
  modal.style.display = 'flex';
}

export function closeConfirmModal() {
  const modal = document.getElementById('sys-confirm-modal');
  if (modal) modal.style.display = 'none';
  pendingModalAction = null;
  const fileIn = document.getElementById('rig-backup-input');
  if (fileIn) fileIn.value = '';
}

export async function confirmModalAction() {
  const fn = pendingModalAction;
  const okBtn = document.getElementById('sys-modal-ok');
  if (!fn) {
    closeConfirmModal();
    return;
  }
  if (okBtn) okBtn.disabled = true;
  try {
    await fn();
  } finally {
    closeConfirmModal();
  }
}

window.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && pendingModalAction) closeConfirmModal();
});

export function promptSystemPower(action) {
  const isPoweroff = action === 'poweroff';
  openConfirmModal({
    title: isPoweroff ? 'CONFIRM SAFE SHUTDOWN' : 'CONFIRM PI REBOOT',
    body: isPoweroff
      ? 'Cleanly shut down the Raspberry Pi 5? Audio will stop and the UI will disconnect. Wait ~5 seconds until the green LED stops blinking (solid red) before unplugging power.'
      : 'Cleanly reboot the Raspberry Pi 5? Audio will pause for ~15 seconds and the UI will reconnect automatically once back online.',
    okLabel: isPoweroff ? 'SHUTDOWN PI' : 'REBOOT PI',
    okClass: isPoweroff ? 'mute-on' : 'warn-on',
    onConfirm: async () => {
      try {
        const res = await fetch('/api/system/power', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ action, confirm: true }),
        });
        const d = await res.json();
        showToast((d && (d.message || d.error)) || 'Power command sent');
      } catch (_) {
        showToast('Failed to send power command');
      }
    },
  });
}

export function exportRigBackup() {
  const a = document.createElement('a');
  a.href = '/api/backup/export';
  a.download = 'obsidian-7-rig-backup.zip';
  document.body.appendChild(a);
  a.click();
  a.remove();
  showToast('Downloading rig backup .zip...');
}

export function promptRestoreRigBackup(input) {
  const file = input && input.files && input.files[0];
  if (!file) return;
  openConfirmModal({
    title: 'RESTORE RIG BACKUP',
    body: `Restore "${file.name}"? This replaces your current presets, setlist, MIDI map, active state, and custom cab IRs on this rack.`,
    okLabel: 'RESTORE RIG',
    okClass: 'ok-on',
    onConfirm: async () => {
      try {
        const res = await fetch('/api/backup/import', {
          method: 'POST',
          headers: { 'Content-Type': 'application/zip' },
          body: file,
        });
        const d = await res.json();
        if (d && d.ok) {
          showToast(`Restored ${d.presets_count} presets, ${d.songs_count} songs, ${d.irs_count} IRs`);
        } else {
          showToast('Restore failed: ' + ((d && d.error) || 'invalid backup'));
        }
      } catch (_) {
        showToast('Backup restore request failed');
      }
    },
  });
}
