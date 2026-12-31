// Zero-scroll Stage HUD (portrait & landscape), inline HUD tuner, and Screen Wake Lock.

import {
  ACCENTS,
  KEY_LABELS,
  SCALE_LABELS,
  calcDelayMs,
  pad2,
  patch,
  peakPct,
  send,
  showToast,
  store,
} from './state.js';

const WAKE_MODES = ['hud', 'on', 'off'];
let wakeLockMode = (() => {
  try {
    const saved = localStorage.getItem('obsidian7_wake_lock');
    return WAKE_MODES.includes(saved) ? saved : 'hud';
  } catch (_) {
    return 'hud';
  }
})();
let wakeLockSentinel = null;
let wakeLockPending = false;
let wakeLockBlockedReason = '';

function wakeLockDesired() {
  if (wakeLockMode === 'on') return true;
  if (wakeLockMode === 'hud') return document.body.classList.contains('hud-mode');
  return false;
}

export function renderWakeLockUi() {
  const btn = document.getElementById('btn-wake-lock');
  const st = document.getElementById('wake-lock-status');
  const labels = { hud: 'AWAKE: HUD', on: 'AWAKE: ON', off: 'AWAKE: OFF' };
  const active = !!wakeLockSentinel;
  if (btn) {
    btn.textContent = labels[wakeLockMode] || 'AWAKE: HUD';
    btn.className = 'pill ' + (active ? 'ok-on' : (wakeLockMode === 'on' ? 'fx-on' : ''));
  }
  if (st) {
    st.replaceChildren();
    if (!('wakeLock' in navigator)) {
      const span = document.createElement('span');
      span.style.color = 'var(--muted)';
      span.textContent = 'requires HTTPS or localhost';
      st.append(document.createTextNode('Screen Wake Lock: '), span);
    } else if (active) {
      const strong = document.createElement('strong');
      strong.style.color = 'var(--ok)';
      strong.textContent = 'ACTIVE';
      st.append(document.createTextNode('Screen Wake Lock: '), strong);
    } else if (wakeLockMode === 'off') {
      st.textContent = 'Screen Wake Lock: OFF';
    } else if (wakeLockBlockedReason) {
      const span = document.createElement('span');
      span.style.color = 'var(--eq)';
      span.textContent = wakeLockBlockedReason;
      st.append(document.createTextNode('Screen Wake Lock: '), span);
    } else {
      st.textContent = wakeLockMode === 'hud'
        ? 'Screen Wake Lock: Standby (auto-activates in HUD mode)'
        : 'Screen Wake Lock: Standby';
    }
  }
}

export async function syncWakeLock() {
  const want = wakeLockDesired();
  if (!want || document.visibilityState !== 'visible') {
    if (wakeLockSentinel) {
      const s = wakeLockSentinel;
      wakeLockSentinel = null;
      try { await s.release(); } catch (_) {}
    }
    wakeLockBlockedReason = '';
    renderWakeLockUi();
    return;
  }
  if (!('wakeLock' in navigator)) {
    renderWakeLockUi();
    return;
  }
  if (wakeLockSentinel || wakeLockPending) {
    renderWakeLockUi();
    return;
  }
  wakeLockPending = true;
  try {
    const s = await navigator.wakeLock.request('screen');
    wakeLockPending = false;
    if (!wakeLockDesired() || document.visibilityState !== 'visible') {
      try { await s.release(); } catch (_) {}
      renderWakeLockUi();
      return;
    }
    wakeLockSentinel = s;
    wakeLockBlockedReason = '';
    s.addEventListener('release', () => {
      if (wakeLockSentinel === s) wakeLockSentinel = null;
      renderWakeLockUi();
    });
  } catch (_) {
    wakeLockPending = false;
    wakeLockBlockedReason = 'Tap screen once to activate';
  }
  renderWakeLockUi();
}

export function cycleWakeLockMode() {
  const idx = WAKE_MODES.indexOf(wakeLockMode);
  wakeLockMode = WAKE_MODES[(idx + 1) % WAKE_MODES.length];
  try { localStorage.setItem('obsidian7_wake_lock', wakeLockMode); } catch (_) {}
  const desc = wakeLockMode === 'hud'
    ? 'Screen Keep-Awake: Auto in HUD'
    : wakeLockMode === 'on'
      ? 'Screen Keep-Awake: Always ON'
      : 'Screen Keep-Awake: OFF';
  showToast(desc);
  syncWakeLock();
}

export function initWakeLockListeners() {
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') syncWakeLock();
  });
  window.addEventListener('pointerdown', () => {
    if (wakeLockDesired() && !wakeLockSentinel && !wakeLockPending) syncWakeLock();
  }, { passive: true });
}

export function toggleHudMode(force) {
  const on = typeof force === 'boolean' ? force : !document.body.classList.contains('hud-mode');
  document.body.classList.toggle('hud-mode', on);
  const b = document.getElementById('btn-hud-top');
  if (b) b.className = 'pill ' + (on ? 'fx-on' : '');
  if (on) renderHudState();
  syncWakeLock();
}

export function setHudLed(id, on, label) {
  const el = document.querySelector(`#hud-chain [data-led="${id}"]`);
  if (!el) return;
  el.classList.toggle('on', !!on);
  if (label) {
    let dot = el.querySelector('.dot');
    if (!dot) {
      dot = document.createElement('span');
      dot.className = 'dot';
    }
    el.replaceChildren(dot, document.createTextNode(String(label)));
  }
}

export function renderHudState() {
  const p = store.params;
  if (!p.channel) return;
  const hud = document.getElementById('rack-hud');
  if (!hud) return;

  const tOn = !!p.tuner_enabled;
  const tMute = p.tuner_mute !== false;
  hud.classList.toggle('tuner-open', tOn);
  const htBtn = document.getElementById('hud-btn-tuner');
  if (htBtn) htBtn.className = 'pill ' + (tOn ? 'ok-on' : '');
  const hcBtn = document.getElementById('hud-btn-click');
  const hcMeter = document.getElementById('hud-click-meter');
  const hcDot = document.getElementById('hud-click-dot');
  if (hcBtn) {
    hcBtn.classList.toggle('warn-on', !!p.click_enabled);
    hcBtn.setAttribute('aria-pressed', p.click_enabled ? 'true' : 'false');
  }
  if (hcMeter) {
    hcMeter.textContent = p.click_enabled ? (p.click_meter || '4/4') : '';
  }
  if (hcDot && !p.click_enabled) {
    hcDot.classList.remove('accent-hit', 'beat-hit');
  }
  const htMute = document.getElementById('hud-tuner-mute');
  if (htMute) {
    htMute.textContent = tMute ? 'MUTED' : 'LIVE OUT';
    htMute.className = 'pill ' + (tMute ? 'warn-on' : '');
  }

  const chNames = { acoustic: 'ACOUSTIC', clean: 'CLEAN', crunch: 'CRUNCH', rhythm: 'RHYTHM', lead: 'LEAD' };
  document.getElementById('hud-ch-name').textContent = chNames[p.channel] || p.channel.toUpperCase();

  const cabParts = [];
  if (p.cab_enabled) {
    let cabTxt = (p.active_ir_name || '4x12 V30').replace('Obsidian ', '').replace(' Vintage', '').replace('Greenback 4x12', 'Grnbk');
    if (p.dual_cab_enabled) {
      const bShort = (p.active_ir_b_name || 'Cab B').replace('Obsidian ', '').replace(' Vintage', '').replace('Greenback 4x12', 'Grnbk');
      cabTxt += ` + ${bShort} (${Math.round((p.cab_blend ?? 0.5) * 100)}%)`;
    }
    cabParts.push(cabTxt);
  } else {
    cabParts.push('CAB BYPASS');
  }
  if (p.comp_enabled) {
    cabParts.push('COMP');
  }
  if (p.boost) {
    const bm = { od808: '808', grind33: '33', tc_pre: 'TC', rat_fuzz: 'RAT' }[p.boost_mode] || 'OD';
    cabParts.push(bm);
  }
  const blendActive = !!p.dual_amp_enabled && p.channel !== 'acoustic' && p.channel !== 'clean';
  if (blendActive) {
    const dv = { grind_5150: '5150', recto_modern: 'RECTO', clean_clarity: 'CLN', valvestate_8100: '8100' }[p.dual_amp_voice] || 'BLEND';
    cabParts.push(`+${dv}`);
  }
  document.getElementById('hud-cab-line').textContent = cabParts.join(' • ');

  // 12 Signal Chain LEDs
  const bmLbl = { od808: '808', grind33: '33', tc_pre: 'TC', rat_fuzz: 'RAT' }[p.boost_mode] || 'BOOST';
  setHudLed('gate', (p.gate_thresh_db ?? -56) > -79.5, 'GATE');
  setHudLed('wah', !!p.wah_enabled, 'WAH');
  setHudLed('comp', !!p.comp_enabled, 'COMP');
  setHudLed('boost', !!p.boost, p.boost ? bmLbl : 'BOOST');
  setHudLed('dual', blendActive, 'BLEND');
  setHudLed('eq', !!p.mark_eq_enabled, 'MARK EQ');
  setHudLed('cab', !!p.cab_enabled, p.dual_cab_enabled ? 'CAB A+B' : 'CAB');
  setHudLed('dbl', !!p.doubler_enabled, 'DOUBLER');
  setHudLed('chor', !!p.chorus_enabled, 'CHORUS');
  const dSync = p.delay_sync || 'free';
  setHudLed('dly', !!p.delay_enabled, p.delay_enabled && dSync !== 'free' ? `DLY ${dSync}` : 'DELAY');
  setHudLed('rev', !!p.reverb_enabled, (p.reverb_shimmer || 0) > 0.05 ? 'SHIM' : 'REVERB');
  setHudLed('harm', !!p.harm_enabled, 'HARM');

  // Amp Knob Readout Snapshot
  const setTxt = (id, v) => { const e = document.getElementById(id); if (e) e.textContent = v; };
  setTxt('hk-gain', ((p.gain ?? 0.58) * 10).toFixed(1));
  setTxt('hk-bass', ((p.bass ?? 0.50) * 10).toFixed(1));
  setTxt('hk-mid', ((p.mid ?? 0.50) * 10).toFixed(1));
  setTxt('hk-treble', ((p.treble ?? 0.50) * 10).toFixed(1));
  setTxt('hk-presence', ((p.presence ?? 0.50) * 10).toFixed(1));
  const odb = p.output_db ?? 0;
  setTxt('hk-output_db', (odb >= 0 ? '+' : '') + odb.toFixed(1));

  // Mini 5-Band Mark V EQ Curve
  const eqSt = document.getElementById('hud-eq-state');
  if (eqSt) {
    eqSt.textContent = p.mark_eq_enabled ? 'ON' : 'OFF';
    eqSt.style.color = p.mark_eq_enabled ? 'var(--eq)' : '#5b6070';
  }
  ['mark_eq_80', 'mark_eq_240', 'mark_eq_750', 'mark_eq_2200', 'mark_eq_6600'].forEach((k) => {
    const bar = document.getElementById('heq-' + k);
    if (!bar) return;
    const db = p[k] || 0;
    const pct = ((12 - db) / 24) * 100;
    bar.style.top = Math.min(50, pct) + '%';
    bar.style.height = Math.max(4, Math.abs(pct - 50)) + '%';
    bar.style.opacity = p.mark_eq_enabled ? '1' : '0.28';
  });

  // FOH / IEM status tags
  const fohEl = document.getElementById('hud-v-foh');
  if (fohEl) {
    fohEl.textContent = p.foh_mute ? 'MUTED' : (p.foh_room_thump ? 'THUMP' : 'MIX CUT');
    fohEl.style.color = p.foh_mute ? '#ff4848' : '#d6dae6';
  }
  const iemEl = document.getElementById('hud-v-iem');
  if (iemEl) {
    iemEl.textContent = p.iem_mute ? 'MUTED' : (p.iem_room_thump ? 'THUMP' : 'MIX CUT');
    iemEl.style.color = p.iem_mute ? '#ff4848' : '#d6dae6';
  }

  // Song & Dynamic Scene Blades (1..10 per song, PC 0..N-1)
  const sl = store.setlist;
  const songs = sl.songs || [];
  if (!songs.length) return;
  const sIdx = Math.min(sl.active_song_idx || 0, songs.length - 1);
  const song = songs[sIdx];
  const scenes = song.scenes || [];
  const scCount = Math.max(1, scenes.length);
  const scIdx = Math.min(sl.active_scene_idx || 0, scCount - 1);
  const pcRange = scCount <= 1 ? 'PC 0' : `PC 0–${scCount - 1}`;

  const pcSuffix = sl.song_mode_enabled ? ` • ${pcRange}` : ' • SONG MODE OFF';
  setTxt('hud-song-num', `SONG ${pad2(sIdx + 1)} / ${pad2(songs.length)}${pcSuffix}`);
  setTxt('hud-song-name', song.name);
  const kLbl = KEY_LABELS[song.harm_key || 0] || 'E';
  const sLbl = SCALE_LABELS[song.harm_scale] || 'Nat Min';
  setTxt('hud-song-meta', `${Math.round(song.bpm)} BPM • ${kLbl} ${sLbl}`);

  const activeSc = scenes[scIdx];
  setTxt('hud-scene-name', `SCENE ${scIdx + 1} • ${(activeSc && activeSc.name) || 'SCENE ' + (scIdx + 1)}`);
  const hudBkBar = document.getElementById('hud-backing-bar');
  if (hudBkBar) {
    if (song.backing_track) {
      hudBkBar.style.display = 'flex';
      const bkSync = document.getElementById('hud-backing-sync');
      if (bkSync) bkSync.style.display = song.backing_sync_click ? 'inline-block' : 'none';
      const bkTxt = document.getElementById('hud-backing-txt');
      if (bkTxt && hudBkBar.dataset.playing !== '1') {
        bkTxt.textContent = song.backing_track;
      }
    } else {
      hudBkBar.style.display = 'none';
    }
  }
  const nextIdx = (sIdx + 1) % songs.length;
  const nextSong = songs[nextIdx];
  setTxt('hud-next-song', `NEXT: ${pad2(nextIdx + 1)}. ${nextSong.name} • ${Math.round(nextSong.bpm)} BPM`);
  const dlyEl = document.getElementById('hud-dly-chip');
  if (dlyEl) {
    if (p.delay_enabled) {
      const sync = p.delay_sync || 'free';
      const effMs = calcDelayMs(sync, p.bpm || 120, p.delay_time_ms || 380);
      dlyEl.textContent = sync === 'free' ? `DLY ${Math.round(effMs)}ms` : `DLY ${sync.toUpperCase()}`;
      dlyEl.style.display = '';
    } else {
      dlyEl.style.display = 'none';
    }
  }

  const grid = document.getElementById('hud-scenes');
  if (grid) {
    const tier = scCount <= 4 ? 'normal' : (scCount <= 8 ? 'compact' : 'scroll');
    const hudCols = scCount <= 4 ? scCount : (scCount <= 6 ? 3 : 4);
    grid.dataset.scTier = tier;
    grid.dataset.scCount = String(scCount);
    grid.style.setProperty('--hud-cols', String(hudCols));
    grid.replaceChildren();
    let activeBtn = null;
    scenes.forEach((sc, i) => {
      const btn = document.createElement('button');
      const isActive = i === scIdx;
      btn.className = 'scene-pad' + (isActive ? ' active' : '');
      const ch = String((sc.params && sc.params.channel) || 'rhythm');
      const col = ACCENTS[ch] || '#e82436';
      const badges = [ch.toUpperCase()];
      if (sc.params && sc.params.harm_enabled) badges.push('HARM');
      if (sc.params && sc.params.delay_enabled) badges.push('DLY');
      if (sc.params && sc.params.reverb_shimmer > 0.05) badges.push('SHIM');
      if (sc.params && sc.params.trem_enabled) {
        const tm = sc.params.trem_mode || 'optical';
        badges.push(tm === 'chop' ? 'CHOP' : tm === 'harmonic' ? 'H-TREM' : sc.params.trem_stereo > 0.5 ? 'PAN' : 'TREM');
      }
      if (sc.params && sc.params.phaser_enabled) badges.push('PHAS');

      const strip = document.createElement('div');
      strip.className = 'sc-strip';
      strip.style.background = col;
      strip.style.boxShadow = `0 0 10px ${col}`;

      const head = document.createElement('div');
      head.className = 'sc-head';
      const scLbl = document.createElement('span');
      scLbl.textContent = `SC ${i + 1}`;
      head.appendChild(scLbl);
      if (sl.song_mode_enabled) {
        const pcLbl = document.createElement('span');
        pcLbl.textContent = `PC ${i}`;
        head.appendChild(pcLbl);
      }

      const nameEl = document.createElement('div');
      nameEl.className = 'sc-name';
      nameEl.textContent = sc.name || `SCENE ${i + 1}`;

      const subEl = document.createElement('div');
      subEl.className = 'sc-sub';
      subEl.textContent = badges.join(' • ');

      btn.dataset.sceneIdx = String(i);
      btn.append(strip, head, nameEl, subEl);
      btn.onclick = () => send({ cmd: 'select_song_scene', song_idx: sIdx, scene_idx: i });
      grid.appendChild(btn);
      if (isActive) activeBtn = btn;
    });
    if (activeBtn && tier === 'scroll') {
      activeBtn.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
  }

  renderHudFootswitchStrip();
}

const HUD_FS_ORDER = [
  { action: 'looper_rec_play', label: 'LOOP', col: '#ef4444' },
  { action: 'backing_trigger', label: 'INTRO', col: '#38bdf8' },
  { action: 'tuner', label: 'TUNER', col: '#3cd47e' },
  { action: 'tap_tempo', label: 'TAP', col: '#4cc9f0' },
  { action: 'click_toggle', label: 'CLICK', col: '#f59e0b' },
  { action: 'boost', label: 'BOOST', col: '#3cd47e' },
  { action: 'mark_eq', label: 'EQ', col: '#f2b63d' },
  { action: 'harmonizer', label: 'HARM', col: '#f576b2' },
  { action: 'delay', label: 'DLY', col: '#4cc9f0' },
  { action: 'reverb', label: 'REV', col: '#8aa8ff' },
  { action: 'compressor', label: 'COMP', col: '#38c9e0' },
  { action: 'prev_song', label: '◀SNG', col: '#94a3b8' },
  { action: 'next_song', label: 'SNG▶', col: '#94a3b8' },
];

let hudMidiLiveTimer = null;
const hudFlashTimers = new Map();

function isFsActionActive(action, p) {
  switch (action) {
    case 'tuner': return !!p.tuner_enabled;
    case 'click_toggle': return !!p.click_enabled;
    case 'boost': return !!p.boost;
    case 'mark_eq': return !!p.mark_eq_enabled;
    case 'harmonizer': return !!p.harm_enabled;
    case 'delay': return !!p.delay_enabled;
    case 'reverb': return !!p.reverb_enabled;
    case 'compressor': return !!p.comp_enabled;
    case 'looper_rec_play': {
      const bar = document.getElementById('hud-looper-bar');
      const st = bar ? bar.dataset.state : 'empty';
      return st && st !== 'empty' && st !== 'stopped';
    }
    case 'backing_trigger': {
      const bar = document.getElementById('hud-backing-bar');
      return !!(bar && bar.dataset.playing === '1');
    }
    default: return false;
  }
}

function triggerFsAction(action) {
  const p = store.params;
  switch (action) {
    case 'looper_rec_play': send({ cmd: 'looper_rec_play' }); break;
    case 'backing_trigger': send({ cmd: 'backing_play_toggle' }); break;
    case 'tuner': patch({ tuner_enabled: !p.tuner_enabled }); break;
    case 'tap_tempo': send({ cmd: 'tap_tempo' }); break;
    case 'click_toggle': patch({ click_enabled: !p.click_enabled }); break;
    case 'boost': patch({ boost: !p.boost }); break;
    case 'mark_eq': patch({ mark_eq_enabled: !p.mark_eq_enabled }); break;
    case 'harmonizer': patch({ harm_enabled: !p.harm_enabled }); break;
    case 'delay': patch({ delay_enabled: !p.delay_enabled }); break;
    case 'reverb': patch({ reverb_enabled: !p.reverb_enabled }); break;
    case 'compressor': patch({ comp_enabled: !p.comp_enabled }); break;
    case 'prev_song': send({ cmd: 'step_song', delta: -1 }); break;
    case 'next_song': send({ cmd: 'step_song', delta: 1 }); break;
    default: break;
  }
}

export function renderHudFootswitchStrip() {
  const strip = document.getElementById('hud-fs-strip');
  if (!strip) return;
  const ccMap = (store.midiMap && store.midiMap.cc) || {};
  const actionToCc = {};
  Object.entries(ccMap).forEach(([ccNum, act]) => {
    if (act && actionToCc[act] === undefined) {
      actionToCc[act] = Number(ccNum);
    }
  });

  const p = store.params || {};
  const tag = document.createElement('span');
  tag.className = 'hud-fs-tag';
  tag.textContent = 'PEDALS';

  const frag = document.createDocumentFragment();
  frag.appendChild(tag);

  let count = 0;
  HUD_FS_ORDER.forEach(({ action, label, col }) => {
    const cc = actionToCc[action];
    if (cc === undefined) return;
    count += 1;
    const chip = document.createElement('button');
    chip.type = 'button';
    chip.className = 'hud-fs-chip' + (isFsActionActive(action, p) ? ' on' : '');
    chip.style.setProperty('--fs-col', col);
    chip.dataset.fsAction = action;
    chip.dataset.fsCc = String(cc);
    chip.title = `MIDI CC ${cc} → ${label} (tap to trigger)`;

    const ccSpan = document.createElement('span');
    ccSpan.className = 'fs-cc';
    ccSpan.textContent = `CC${cc}`;
    chip.append(ccSpan, document.createTextNode(label));
    chip.onclick = () => triggerFsAction(action);
    frag.appendChild(chip);
  });

  let liveEl = document.getElementById('hud-fs-live');
  if (!liveEl) {
    liveEl = document.createElement('span');
    liveEl.id = 'hud-fs-live';
    liveEl.className = 'hud-fs-live';
  }
  frag.appendChild(liveEl);

  strip.style.display = count > 0 ? 'flex' : 'none';
  strip.replaceChildren(frag);
}

function pulseHudEl(el, key) {
  if (!el) return;
  el.classList.add('midi-flash');
  const prev = hudFlashTimers.get(key);
  if (prev) clearTimeout(prev);
  hudFlashTimers.set(key, setTimeout(() => {
    el.classList.remove('midi-flash');
    hudFlashTimers.delete(key);
  }, 360));
}

export function flashHudFootswitch(ev) {
  if (!ev) return;
  const kind = String(ev.kind || '').toLowerCase();
  const num = Number(ev.number);

  const liveEl = document.getElementById('hud-fs-live');
  if (liveEl) {
    const label = `${kind.toUpperCase()} ${num}`;
    liveEl.textContent = ev.mapped_action ? `MIDI ${label}` : `MIDI ${label}`;
    liveEl.classList.add('show');
    if (hudMidiLiveTimer) clearTimeout(hudMidiLiveTimer);
    hudMidiLiveTimer = setTimeout(() => liveEl.classList.remove('show'), 900);
  }

  if (kind === 'pc' && store.setlist && store.setlist.song_mode_enabled) {
    const pad = document.querySelector(`#hud-scenes .scene-pad[data-scene-idx="${num}"]`);
    if (pad) pulseHudEl(pad, `pc:${num}`);
  } else if (kind === 'cc') {
    const chip = document.querySelector(`#hud-fs-strip .hud-fs-chip[data-fs-cc="${num}"]`);
    if (chip) pulseHudEl(chip, `cc:${num}`);
  }
}

export function renderHudTelemetry(t) {
  const mIn = document.getElementById('hud-m-in');
  const mFoh = document.getElementById('hud-m-foh');
  const mIem = document.getElementById('hud-m-iem');
  const mGr = document.getElementById('hud-m-gr');
  if (!mIn) return;

  mIn.style.width = peakPct(t.in_peak) + '%';
  mIn.classList.toggle('hot', t.in_peak > 0.94);
  mFoh.style.width = peakPct(t.foh_peak) + '%';
  mFoh.classList.toggle('hot', t.foh_peak > 0.94);
  mIem.style.width = peakPct(t.iem_peak) + '%';
  mIem.classList.toggle('hot', t.iem_peak > 0.94);
  mGr.style.width = Math.min(100, ((t.chug_gr_db || 0) / 8.5) * 100) + '%';

  const inEl = document.getElementById('hud-v-in');
  const hold = t.in_peak_hold || t.in_peak || 0;
  if (hold < 0.0056) {
    inEl.textContent = '-- dB';
    inEl.style.color = '#8a8d9b';
  } else {
    const db = 20 * Math.log10(Math.max(hold, 1e-5));
    inEl.textContent = `${db.toFixed(1)} dB`;
    inEl.style.color = db >= -1.0 ? '#ff4848' : (db > -6.0 ? '#fb923c' : '#4cd982');
  }
  document.getElementById('hud-v-gr').textContent = `-${(t.chug_gr_db || 0).toFixed(1)} dB`;

  const dspChip = document.getElementById('hud-dsp-chip');
  if (dspChip) dspChip.textContent = `DSP ${(t.cpu_pct || 0).toFixed(1)}%`;

  const hChip = document.getElementById('hud-health-chip');
  if (hChip) {
    const tStr = t.cpu_temp_c >= 0 ? `${t.cpu_temp_c.toFixed(0)}°C` : 'N/A';
    const xr = t.xrun_count || 0;
    hChip.textContent = `${tStr} • ${xr} XRUN`;
    hChip.className = 'hud-stat-chip ' + ((xr > 0 || t.throttled_or_undervolt || t.cpu_temp_c >= 78) ? 'err' : 'ok');
  }
  const roB = document.getElementById('hud-ro-badge');
  if (roB) roB.style.display = t.readonly_fs ? 'inline-block' : 'none';
  const alB = document.getElementById('hud-alert-badge');
  if (alB) {
    const alerts = [];
    if (t.throttled_or_undervolt) alerts.push('LOW V');
    if (t.cpu_temp_c >= 78) alerts.push(`${t.cpu_temp_c.toFixed(0)}°C`);
    if ((t.xrun_count || 0) > 0) alerts.push(`${t.xrun_count} XRUN`);
    alB.style.display = alerts.length ? 'inline-block' : 'none';
    alB.textContent = alerts.join(' • ');
  }

  const recB = document.getElementById('hud-rec-badge');
  if (recB) {
    if (t.recorder_recording) {
      const secs = Math.max(0, Math.floor(t.recorder_active_secs || 0));
      const m = Math.floor(secs / 60);
      const s = pad2(secs % 60);
      const txt = `● REC ${m}:${s}`;
      if (recB.textContent !== txt || !recB.classList.contains('live')) {
        recB.textContent = txt;
        recB.className = 'hud-stat-chip rec-hud-chip live';
        recB.style.display = 'inline-flex';
      }
    } else if (t.recorder_enabled) {
      if (recB.textContent !== '● ARMED' || !recB.classList.contains('armed')) {
        recB.textContent = '● ARMED';
        recB.className = 'hud-stat-chip rec-hud-chip armed';
        recB.style.display = 'inline-flex';
      }
    } else if (recB.style.display !== 'none') {
      recB.style.display = 'none';
      recB.className = 'hud-stat-chip rec-hud-chip';
    }
  }

  const hudClickDot = document.getElementById('hud-click-dot');
  if (hudClickDot) {
    const beat = t.click_beat || 0;
    hudClickDot.classList.toggle('accent-hit', beat === 1);
    hudClickDot.classList.toggle('beat-hit', beat > 1);
  }

  const hudLoopBar = document.getElementById('hud-looper-bar');
  if (hudLoopBar) {
    const st = t.looper_state || 'empty';
    const pos = t.looper_pos_secs || 0;
    const len = t.looper_len_secs || 0;
    const ov = t.looper_overdubs || 0;
    const canUndo = !!t.looper_can_undo;
    const undone = !!t.looper_undone;
    if (hudLoopBar.dataset.state !== st) hudLoopBar.dataset.state = st;

    const mainB = document.getElementById('hud-loop-main');
    if (mainB) {
      const mMap = { empty: '● LOOP', recording: '● REC', playing: '▶ PLAY', overdubbing: '● OVD', stopped: '▶ RESUME' };
      mainB.textContent = mMap[st] || '● LOOP';
    }
    const fill = document.getElementById('hud-loop-fill');
    if (fill) {
      let pct = 0;
      if (st === 'recording') pct = Math.min(100, (pos / 60.0) * 100);
      else if (len > 0.01) pct = Math.min(100, (pos / len) * 100);
      fill.style.width = pct.toFixed(1) + '%';
    }
    const timeEl = document.getElementById('hud-loop-time');
    if (timeEl) {
      if (st === 'empty') {
        timeEl.textContent = 'EMPTY • 60s WET';
      } else {
        const fmt = (s) => {
          const v = Math.max(0, s || 0);
          const m = Math.floor(v / 60);
          return `${m}:${(v - m * 60).toFixed(1).padStart(4, '0')}`;
        };
        const layerTag = ov > 0 ? ` • L${ov + 1}` : '';
        timeEl.textContent = st === 'recording'
          ? `REC ${fmt(pos)} / 1:00.0`
          : `${fmt(pos)} / ${fmt(len)}${layerTag}`;
      }
    }
    const stopB = document.getElementById('hud-loop-stop');
    if (stopB) stopB.disabled = st === 'empty' || st === 'stopped';
    const undoB = document.getElementById('hud-loop-undo');
    if (undoB) {
      undoB.disabled = !canUndo;
      undoB.textContent = undone ? 'REDO' : 'UNDO';
      undoB.classList.toggle('redo-on', undone);
    }
    const clrB = document.getElementById('hud-loop-clr');
    if (clrB) clrB.disabled = st === 'empty';
    const fsLoop = document.querySelector('#hud-fs-strip .hud-fs-chip[data-fs-action="looper_rec_play"]');
    if (fsLoop) fsLoop.classList.toggle('on', st !== 'empty' && st !== 'stopped');
  }

  const hudBkBar = document.getElementById('hud-backing-bar');
  if (hudBkBar && hudBkBar.style.display !== 'none') {
    const playing = !!t.backing_playing;
    const pos = t.backing_pos_secs || 0;
    const len = t.backing_len_secs || 0;
    hudBkBar.dataset.playing = playing ? '1' : '0';
    const btn = document.getElementById('hud-backing-btn');
    if (btn) btn.textContent = playing ? '■ PLAYING' : '▶ INTRO';
    const fill = document.getElementById('hud-backing-fill');
    if (fill) fill.style.width = (len > 0.01 ? Math.min(100, (pos / len) * 100) : 0).toFixed(1) + '%';
    const txt = document.getElementById('hud-backing-txt');
    if (txt) {
      const sl = store.setlist;
      const activeSong = (sl.songs || [])[sl.active_song_idx || 0];
      const name = (activeSong && activeSong.backing_track) || 'intro.wav';
      const fmtM = (s) => `${Math.floor(s / 60)}:${pad2(Math.floor(s % 60))}`;
      txt.textContent = len > 0.01 ? `${name} • ${fmtM(pos)} / ${fmtM(len)}` : name;
    }
    const stopB = document.getElementById('hud-backing-stop');
    if (stopB) stopB.disabled = !playing;
    const fsBk = document.querySelector('#hud-fs-strip .hud-fs-chip[data-fs-action="backing_trigger"]');
    if (fsBk) fsBk.classList.toggle('on', playing);
  }

  if (store.params.tuner_enabled) {
    const midi = t.tuner_midi ?? -1;
    const hz = t.tuner_freq_hz || 0;
    const cents = t.tuner_cents || 0;
    const locked = midi >= 0 && hz > 0;
    const inTune = locked && Math.abs(cents) <= 3.0;
    const close = locked && Math.abs(cents) <= 12.0;
    const col = !locked ? '#94a3b8' : (inTune ? '#4cd982' : (close ? '#fbbf24' : '#ef4444'));
    const ov = document.getElementById('hud-tuner-overlay');
    const noteEl = document.getElementById('hud-tuner-note');
    const subEl = document.getElementById('hud-tuner-sub');
    const ndl = document.getElementById('hud-tuner-needle');
    if (ov) ov.style.borderColor = col;
    if (noteEl) {
      noteEl.style.color = col;
      noteEl.textContent = locked ? (KEY_LABELS[((midi % 12) + 12) % 12] + (Math.floor(midi / 12) - 1)) : '--';
    }
    if (subEl) {
      subEl.textContent = locked ? `${hz.toFixed(1)} Hz • ${cents >= 0 ? '+' : ''}${cents.toFixed(1)} ¢` : 'Listening...';
    }
    const dirEl = document.getElementById('hud-tuner-dir');
    if (dirEl) {
      if (locked) {
        dirEl.style.display = 'inline-block';
        dirEl.textContent = inTune ? 'IN TUNE' : (cents < 0 ? 'FLAT ▲' : '▼ SHARP');
        dirEl.style.color = col;
        dirEl.style.borderColor = col;
        dirEl.style.background = inTune ? 'rgba(60,212,126,0.16)' : (close ? 'rgba(251,191,36,0.16)' : 'rgba(239,68,68,0.16)');
      } else {
        dirEl.style.display = 'none';
      }
    }
    if (ndl) {
      ndl.style.opacity = locked ? '1' : '0';
      ndl.style.background = col;
      ndl.style.left = Math.max(4, Math.min(96, 50 + (Math.max(-50, Math.min(50, cents)) / 50) * 46)) + '%';
    }
  }
}
