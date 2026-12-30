// Shared reactive state store, WebSocket transport, and common UI helpers.

export const store = {
  params: {},
  presets: [],
  setlist: {
    song_mode_enabled: true,
    active_song_idx: 0,
    active_scene_idx: 0,
    songs: [],
  },
  midiMap: null,
  midiLearn: null,
  midiEvents: [],
  recorderStatus: null,
  recorderTakes: [],
};

export const KEY_LABELS = ['C', 'C#', 'D', 'Eb', 'E', 'F', 'F#', 'G', 'Ab', 'A', 'Bb', 'B'];

export const SCALE_LABELS = {
  nat_min: 'Nat Min',
  harm_min: 'Harm Min',
  phrygian: 'Phrygian',
  phryg_dom: 'Phryg Dom',
  dorian: 'Dorian',
  major: 'Major',
};

export const ACCENTS = {
  acoustic: '#d8a354',
  clean: '#38c9e0',
  crunch: '#8ed44c',
  rhythm: '#e82436',
  lead: '#f59326',
};

let ws = null;
let stateRenderer = null;

export function setStateRenderer(fn) {
  stateRenderer = fn;
}

export function connectWs({ onState, onTelemetry, onNotice, onMidiActivity }) {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  ws = new WebSocket(`${proto}//${location.host}/ws`);
  ws.onopen = () => {
    const cd = document.getElementById('conn-dot');
    if (cd) cd.classList.add('ok');
    const hd = document.getElementById('hud-conn-dot');
    if (hd) hd.classList.add('ok');
  };
  ws.onclose = () => {
    const cd = document.getElementById('conn-dot');
    if (cd) cd.classList.remove('ok');
    const hd = document.getElementById('hud-conn-dot');
    if (hd) hd.classList.remove('ok');
    setTimeout(() => connectWs({ onState, onTelemetry, onNotice, onMidiActivity }), 1200);
  };
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.type === 'state') {
      store.params = msg.params;
      store.presets = msg.presets || [];
      if (msg.setlist) store.setlist = msg.setlist;
      if (msg.midi_map) store.midiMap = msg.midi_map;
      store.midiLearn = msg.midi_learn || null;
      if (onState) onState(msg);
    } else if (msg.type === 'telemetry') {
      if (onTelemetry) onTelemetry(msg);
    } else if (msg.type === 'midi_activity') {
      store.midiEvents.push(msg);
      if (store.midiEvents.length > 24) store.midiEvents.shift();
      if (onMidiActivity) onMidiActivity(msg);
    } else if (msg.type === 'notice') {
      if (onNotice) onNotice(msg.message);
    }
  };
}

export function send(obj) {
  if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(obj));
}

export function patch(values) {
  Object.assign(store.params, values);
  if (stateRenderer) stateRenderer();
  send({ cmd: 'patch', values });
}

export function updateSliderFill(el) {
  if (!el) return;
  const min = parseFloat(el.min || '0');
  const max = parseFloat(el.max || '100');
  const val = parseFloat(el.value || '0');
  const pct = max > min ? Math.max(0, Math.min(100, ((val - min) / (max - min)) * 100)) : 0;
  el.style.setProperty('--pct', pct.toFixed(1) + '%');
}

export function initSliderFills() {
  document.querySelectorAll('input[type="range"]').forEach((el) => {
    updateSliderFill(el);
    el.addEventListener('input', () => updateSliderFill(el));
  });
}

export function setSlider(id, val, fmt) {
  const el = document.getElementById('s-' + id);
  if (el) {
    if (document.activeElement !== el) el.value = val;
    updateSliderFill(el);
  }
  const v = document.getElementById('v-' + id);
  if (v) v.textContent = fmt;
}

export function setFxBtn(id, on, cls) {
  const b = document.getElementById(id);
  if (!b) return;
  b.textContent = on ? 'ON' : 'OFF';
  b.className = 'pill ' + (on ? cls : '');
}

export function peakPct(lin) {
  const db = 20 * Math.log10(Math.max(lin, 1e-5));
  return Math.max(0, Math.min(100, ((db + 48) / 48) * 100));
}

export function calcDelayMs(sync, bpm, freeMs) {
  const b = Math.max(40, Math.min(260, bpm || 120));
  const q = 60000 / b;
  let ms = freeMs || 380;
  if (sync === '1/4') ms = q;
  else if (sync === '1/8d') ms = q * 0.75;
  else if (sync === '1/8') ms = q * 0.5;
  else if (sync === '1/4t') ms = q * (2 / 3);
  return Math.max(60, Math.min(950, ms));
}

export function pad2(n) {
  return String(n).padStart(2, '0');
}

let toastTimer = null;
export function showToast(msg) {
  const t = document.getElementById('toast');
  if (!t) return;
  t.textContent = msg;
  t.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.remove('show'), 2200);
}
