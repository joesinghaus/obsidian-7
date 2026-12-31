// Amp, Mark V 5-band GEQ, Dual-Cab, Stereo FX, Presets, and live Telemetry rendering.

import { renderHudState, renderHudTelemetry } from './hud.js';
import {
  feedDiCalibrationTelemetry,
  getActiveIoSubtab,
  refreshRecorder,
  switchIoSubtab,
  syncRecorderTelemetry,
} from './io.js';
import { renderStage } from './setlist.js';
import {
  ACCENTS,
  KEY_LABELS,
  calcDelayMs,
  patch,
  peakPct,
  send,
  setFxBtn,
  setSlider,
  showToast,
  store,
} from './state.js';

let lastCpuUiMs = 0;
let lastClickBeatsCount = 0;
let lastClickActiveBeat = 0;

function meterBeatCount(meter) {
  return ({ '3/4': 3, '4/4': 4, '5/4': 5, '6/8': 6, '7/8': 7 })[meter] || 4;
}

function renderClickLeds(beatsPerBar, activeBeat, enabled) {
  const wrap = document.getElementById('click-leds');
  if (!wrap) return;
  const count = Math.max(1, Math.min(12, Number(beatsPerBar) || 4));
  if (count !== lastClickBeatsCount) {
    lastClickBeatsCount = count;
    wrap.replaceChildren();
    for (let i = 1; i <= count; i++) {
      const dot = document.createElement('span');
      dot.className = 'click-led' + (i === 1 ? ' accent-slot' : '');
      wrap.appendChild(dot);
    }
  }
  wrap.classList.toggle('armed', !!enabled);
  const beat = enabled ? (Number(activeBeat) || 0) : 0;
  const dots = wrap.children;
  for (let i = 0; i < dots.length; i++) {
    const num = i + 1;
    const isLit = beat === num;
    dots[i].classList.toggle('lit-downbeat', isLit && num === 1);
    dots[i].classList.toggle('lit-beat', isLit && num > 1);
  }
}

export function setNum(k, v) {
  patch({ [k]: parseFloat(v) });
}

export function toggleBool(k) {
  patch({ [k]: !store.params[k] });
}

export function selectChannel(ch) {
  send({ cmd: 'select_channel', channel: ch });
}

export function switchTab(name, ioSub) {
  document.querySelectorAll('.page').forEach((p) => p.classList.remove('active'));
  document.querySelectorAll('.tab-btn').forEach((b) => b.classList.remove('active'));
  document.getElementById('page-' + name).classList.add('active');
  document.querySelector(`.tab-btn[data-tab="${name}"]`).classList.add('active');
  window.scrollTo(0, 0);
  if (name === 'io') {
    if (ioSub) switchIoSubtab(ioSub);
    else if (getActiveIoSubtab() === 'lab') refreshRecorder(false);
  }
}

export function resetInputPeak() {
  send({ cmd: 'reset_peak_hold' });
}

export function renderGeqTrack(key, db) {
  const track = document.querySelector(`.geq-track[data-k="${key}"]`);
  if (!track) return;
  const pct = ((12 - db) / 24) * 100; // 0% = +12 dB (top), 100% = -12 dB (bottom)
  const cap = track.querySelector('.geq-cap');
  const fill = track.querySelector('.geq-fill');
  cap.style.top = Math.max(6, Math.min(94, pct)) + '%';
  const topPct = Math.min(50, pct);
  const hPct = Math.abs(pct - 50);
  fill.style.top = topPct + '%';
  fill.style.height = hPct + '%';
  const lbl = document.getElementById('db-' + key);
  if (lbl) lbl.textContent = (db >= 0 ? '+' : '') + db.toFixed(1);
}

export function initGeqFaders() {
  document.querySelectorAll('.geq-track').forEach((track) => {
    const key = track.dataset.k;
    const updateFromY = (clientY) => {
      const r = track.getBoundingClientRect();
      const frac = Math.max(0, Math.min(1, (clientY - r.top) / r.height));
      const db = Math.round((12 - frac * 24) * 2) / 2; // 0.5 dB steps
      patch({ [key]: db, mark_eq_enabled: true });
    };
    let dragging = false;
    const stopDrag = () => {
      dragging = false;
    };
    track.addEventListener('pointerdown', (e) => {
      dragging = true;
      track.setPointerCapture(e.pointerId);
      updateFromY(e.clientY);
    });
    track.addEventListener('pointermove', (e) => {
      if (dragging) updateFromY(e.clientY);
    });
    track.addEventListener('pointerup', stopDrag);
    track.addEventListener('pointercancel', stopDrag);
    track.addEventListener('lostpointercapture', stopDrag);
    track.addEventListener('dblclick', () => patch({ [key]: 0.0 }));
  });
}

export function renderState() {
  const p = store.params;
  if (!p.channel) return;

  const accent = ACCENTS[p.channel] || '#e82436';
  document.documentElement.style.setProperty('--accent', accent);
  document.getElementById('accent-bar').style.background = accent;

  // Drive 4-tube EL34 filament glow from active channel + gain
  const g = Math.max(0, Math.min(1, p.gain ?? 0.55));
  const chHeat = p.channel === 'rhythm' ? 0.95 : (p.channel === 'lead' ? 1.0 : (p.channel === 'crunch' ? 0.72 : 0.42));
  const glow = Math.min(1, 0.25 + g * 0.75 * chHeat);
  const tint = (p.channel === 'rhythm' || p.channel === 'lead') ? '#ff4d1a' : '#ff9838';
  document.documentElement.style.setProperty('--tube-glow', glow.toFixed(2));
  document.documentElement.style.setProperty('--tube-tint', tint);

  document.querySelectorAll('.ch-btn').forEach((b) => {
    b.classList.toggle('active', b.dataset.ch === p.channel);
  });

  // Amp controls
  const btnBoost = document.getElementById('btn-boost');
  btnBoost.className = 'pill ' + (p.boost ? 'ok-on' : '');
  document.querySelectorAll('[data-bm]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.bm === p.boost_mode ? 'ok-on' : '');
  });
  document.getElementById('btn-os4x').className = 'pill ' + (p.oversample_4x ? 'fx-on' : '');

  setSlider('gain', p.gain, (p.gain * 10).toFixed(1));
  setSlider('tight_hz', p.tight_hz, Math.round(p.tight_hz) + ' Hz');
  setSlider('input_db', p.input_db, (p.input_db >= 0 ? '+' : '') + p.input_db.toFixed(1) + ' dB');
  setSlider('gate_thresh_db', p.gate_thresh_db, p.gate_thresh_db <= -79.5 ? 'OFF' : p.gate_thresh_db.toFixed(0) + ' dB');
  setSlider('bass', p.bass, (p.bass * 10).toFixed(1));
  setSlider('mid', p.mid, (p.mid * 10).toFixed(1));
  setSlider('treble', p.treble, (p.treble * 10).toFixed(1));
  setSlider('depth', p.depth, (p.depth * 10).toFixed(1));
  setSlider('presence', p.presence, (p.presence * 10).toFixed(1));
  setSlider('output_db', p.output_db, (p.output_db >= 0 ? '+' : '') + p.output_db.toFixed(1) + ' dB');

  // Pre-Amp Parallel Compressor
  setFxBtn('btn-comp', p.comp_enabled, 'fx-on');
  setSlider('comp_amount', p.comp_amount ?? 0.45, Math.round((p.comp_amount ?? 0.45) * 100) + '%');
  setSlider('comp_mix', p.comp_mix ?? 0.70, Math.round((p.comp_mix ?? 0.70) * 100) + '%');

  // Parallel Preamp Blend (available on Crunch / Rhythm / Lead only)
  const blendSupported = p.channel !== 'acoustic' && p.channel !== 'clean';
  const btnDual = document.getElementById('btn-dual');
  const dualControls = document.getElementById('dual-controls');
  const dualUnavail = document.getElementById('dual-unavailable');
  if (btnDual) {
    btnDual.style.display = blendSupported ? '' : 'none';
    btnDual.textContent = p.dual_amp_enabled ? 'ON' : 'OFF';
    btnDual.className = 'pill ' + (p.dual_amp_enabled ? 'warn-on' : '');
  }
  if (dualControls) dualControls.style.display = blendSupported ? '' : 'none';
  if (dualUnavail) dualUnavail.style.display = blendSupported ? 'none' : 'block';
  document.querySelectorAll('[data-dv]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.dv === p.dual_amp_voice ? 'warn-on' : '');
  });
  setSlider('dual_amp_blend', p.dual_amp_blend, Math.round(p.dual_amp_blend * 100) + '%');

  // Mark V EQ
  const btnGeq = document.getElementById('btn-geq');
  btnGeq.textContent = p.mark_eq_enabled ? 'EQ ON' : 'EQ OFF';
  btnGeq.className = 'pill ' + (p.mark_eq_enabled ? 'eq-on' : '');
  ['mark_eq_80', 'mark_eq_240', 'mark_eq_750', 'mark_eq_2200', 'mark_eq_6600'].forEach((k) => {
    renderGeqTrack(k, p[k] || 0);
  });

  // Cab & Dual-Cab & Chug
  const btnCab = document.getElementById('btn-cab');
  btnCab.textContent = p.cab_enabled ? 'CAB ON' : 'BYPASS';
  btnCab.className = 'pill ' + (p.cab_enabled ? 'on light-text' : '');
  document.querySelectorAll('[data-cab]').forEach((b) => {
    b.className = 'pill ' + (!p.custom_ir_path && b.dataset.cab === p.builtin_cab ? 'fx-on' : '');
  });
  document.getElementById('ir-name').textContent = p.active_ir_name || 'Obsidian 4x12 V30';

  const dualCabOn = !!p.dual_cab_enabled;
  const btnDualCab = document.getElementById('btn-dual-cab');
  btnDualCab.textContent = dualCabOn ? 'CAB B ON' : 'CAB B OFF';
  btnDualCab.className = 'pill ' + (dualCabOn ? 'fx-on' : '');
  document.getElementById('dual-cab-box').style.opacity = dualCabOn ? '1' : '0.52';
  document.getElementById('btn-cab-align').className = 'pill ' + (p.cab_auto_align !== false ? 'ok-on' : '');
  document.querySelectorAll('[data-cabb]').forEach((b) => {
    b.className = 'pill ' + (dualCabOn && !p.custom_ir_b_path && b.dataset.cabb === (p.builtin_cab_b || 'greenback_4x12') ? 'fx-on' : '');
  });
  document.getElementById('ir-b-name').textContent = p.active_ir_b_name || 'Greenback 4x12 Vintage';
  setSlider('cab_blend', p.cab_blend ?? 0.5, Math.round((p.cab_blend ?? 0.5) * 100) + '%');
  const sp = p.cab_spread ?? 0;
  setSlider('cab_spread', sp, sp < 0.01 ? 'MONO' : Math.round(sp * 100) + '% L/R');

  setSlider('chug_tamer', p.chug_tamer, Math.round(p.chug_tamer * 100) + '%');

  // Wah
  document.getElementById('btn-wah').className = 'pill ' + (p.wah_enabled ? 'eq-on' : '');
  document.getElementById('btn-wah').textContent = p.wah_enabled ? 'WAH ON' : 'MANUAL';
  document.getElementById('btn-wah-auto').className = 'pill ' + (p.wah_auto_engage ? 'ok-on' : '');
  setSlider('wah_pos', p.wah_pos, Math.round(p.wah_pos * 100) + '%');
  setSlider('wah_q', p.wah_q, (p.wah_q * 10).toFixed(1));

  // Harmonizer & Phaser
  setFxBtn('btn-harm', p.harm_enabled, 'warn-on');
  document.querySelectorAll('[data-hk]').forEach((b) => {
    b.className = 'pill ' + (parseInt(b.dataset.hk, 10) === (p.harm_key ?? 4) ? 'warn-on' : '');
  });
  document.querySelectorAll('[data-hs]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.hs === (p.harm_scale || 'nat_min') ? 'warn-on' : '');
  });
  document.querySelectorAll('[data-hi]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.hi === (p.harm_interval || 'third_up') ? 'warn-on' : '');
  });
  document.querySelectorAll('[data-htwin]').forEach((b) => {
    b.className = 'pill ' + ((b.dataset.htwin === '1') === !!p.harm_twin_rig ? 'warn-on' : '');
  });
  setSlider('harm_mix', p.harm_mix ?? 0.45, Math.round((p.harm_mix ?? 0.45) * 100) + '%');
  setSlider('harm_spread', p.harm_spread ?? 0.50, Math.round((p.harm_spread ?? 0.50) * 100) + '%');

  setFxBtn('btn-phaser', p.phaser_enabled, 'warn-on');
  setSlider('phaser_rate_hz', p.phaser_rate_hz ?? 0.45, (p.phaser_rate_hz ?? 0.45).toFixed(2) + ' Hz');
  setSlider('phaser_depth', p.phaser_depth ?? 0.65, Math.round((p.phaser_depth ?? 0.65) * 100) + '%');
  setSlider('phaser_feedback', p.phaser_feedback ?? 0.45, Math.round((p.phaser_feedback ?? 0.45) * 100) + '%');
  setSlider('phaser_mix', p.phaser_mix ?? 0.50, Math.round((p.phaser_mix ?? 0.50) * 100) + '%');

  setFxBtn('btn-trem', p.trem_enabled, 'ok-on');
  document.querySelectorAll('[data-tm]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.tm === (p.trem_mode || 'optical') ? 'ok-on' : '');
  });
  setSlider('trem_rate_hz', p.trem_rate_hz ?? 3.8, (p.trem_rate_hz ?? 3.8).toFixed(1) + ' Hz');
  setSlider('trem_depth', p.trem_depth ?? 0.68, Math.round((p.trem_depth ?? 0.68) * 100) + '%');
  setSlider('trem_stereo', p.trem_stereo ?? 0.50, Math.round((p.trem_stereo ?? 0.50) * 100) + '%');

  // Stereo FX
  setFxBtn('btn-doubler', p.doubler_enabled, 'fx-on');
  setSlider('doubler_spread_ms', p.doubler_spread_ms, p.doubler_spread_ms.toFixed(1) + ' ms');
  setFxBtn('btn-chorus', p.chorus_enabled, 'ok-on');
  document.querySelectorAll('[data-chm]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.chm === (p.chorus_mode || 'stereo') ? 'ok-on' : '');
  });
  setSlider('chorus_rate_hz', p.chorus_rate_hz, p.chorus_rate_hz.toFixed(2) + ' Hz');
  setSlider('chorus_depth', p.chorus_depth, Math.round(p.chorus_depth * 100) + '%');
  setSlider('chorus_mix', p.chorus_mix, Math.round(p.chorus_mix * 100) + '%');
  setFxBtn('btn-delay', p.delay_enabled, 'fx-on');
  const dSync = p.delay_sync || 'free';
  const curBpm = p.bpm || 120.0;
  const effMs = calcDelayMs(dSync, curBpm, p.delay_time_ms || 380);
  document.querySelectorAll('[data-ds]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.ds === dSync ? 'fx-on' : '');
  });
  const fxEff = document.getElementById('fx-dly-eff');
  if (fxEff) fxEff.textContent = dSync === 'free' ? `${Math.round(effMs)} ms` : `${dSync.toUpperCase()} @ ${curBpm.toFixed(0)} = ${Math.round(effMs)} ms`;
  setSlider('delay_time_ms', p.delay_time_ms, Math.round(p.delay_time_ms) + ' ms');
  setSlider('delay_feedback', p.delay_feedback, Math.round(p.delay_feedback * 100) + '%');
  setSlider('delay_mix', p.delay_mix, Math.round(p.delay_mix * 100) + '%');
  setSlider('delay_duck', p.delay_duck, Math.round(p.delay_duck * 100) + '%');

  renderStage(curBpm, effMs);

  // IEM-Only Click / Metronome controls (STAGE tab)
  const clickOn = !!p.click_enabled;
  const clickMeter = p.click_meter || '4/4';
  const clickLvl = p.click_level_db ?? -10.0;
  const btnClick = document.getElementById('btn-click-toggle');
  if (btnClick) {
    btnClick.textContent = clickOn ? 'IEM CLICK ON' : 'IEM CLICK';
    btnClick.className = 'pill ' + (clickOn ? 'warn-on' : '');
  }
  document.querySelectorAll('[data-cm]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.cm === clickMeter ? 'warn-on' : '');
  });
  setSlider('click_level_db', clickLvl, clickLvl.toFixed(1) + ' dB');
  renderClickLeds(meterBeatCount(clickMeter), clickOn ? lastClickActiveBeat : 0, clickOn);

  const loopLvl = p.looper_level_db ?? 0.0;
  setSlider('looper_level_db', loopLvl, (loopLvl >= 0 ? '+' : '') + loopLvl.toFixed(1) + ' dB');

  setFxBtn('btn-reverb', p.reverb_enabled, 'fx-on');
  document.querySelectorAll('[data-rvm]').forEach((b) => {
    b.className = 'pill ' + (b.dataset.rvm === (p.reverb_mode || 'hall') ? 'fx-on' : '');
  });
  setSlider('reverb_decay', p.reverb_decay, Math.round(p.reverb_decay * 100) + '%');
  setSlider('reverb_tone_hz', p.reverb_tone_hz, Math.round(p.reverb_tone_hz) + ' Hz');
  setSlider('reverb_shimmer', p.reverb_shimmer ?? 0.0, Math.round((p.reverb_shimmer ?? 0.0) * 100) + '%');
  setSlider('reverb_mix', p.reverb_mix, Math.round(p.reverb_mix * 100) + '%');

  // 4-Out FOH / IEM Routing
  const fohT = document.getElementById('btn-foh-thump');
  fohT.textContent = p.foh_room_thump ? 'ROOM THUMP' : 'MIX CUT';
  fohT.className = 'pill ' + (p.foh_room_thump ? 'warn-on' : 'fx-on');
  document.getElementById('btn-foh-mute').className = 'pill ' + (p.foh_mute ? 'mute-on' : '');
  setSlider('foh_trim_db', p.foh_trim_db, (p.foh_trim_db >= 0 ? '+' : '') + p.foh_trim_db.toFixed(1) + ' dB');

  const iemT = document.getElementById('btn-iem-thump');
  iemT.textContent = p.iem_room_thump ? 'ROOM THUMP' : 'MIX CUT';
  iemT.className = 'pill ' + (p.iem_room_thump ? 'warn-on' : 'fx-on');
  document.getElementById('btn-iem-mute').className = 'pill ' + (p.iem_mute ? 'mute-on' : '');
  setSlider('iem_trim_db', p.iem_trim_db, (p.iem_trim_db >= 0 ? '+' : '') + p.iem_trim_db.toFixed(1) + ' dB');

  const btnDemo = document.getElementById('btn-demo');
  btnDemo.textContent = p.demo_loop ? 'DEMO ON' : 'DEMO RIFF';
  btnDemo.className = 'pill ' + (p.demo_loop ? 'ok-on' : '');

  const btnReamp = document.getElementById('btn-reamp');
  if (btnReamp) {
    btnReamp.textContent = p.reamp_captured_di ? 'LOOPING DI' : 'LOOP MY DI';
    btnReamp.className = 'pill ' + (p.reamp_captured_di ? 'ok-on' : '');
  }

  // Chromatic Tuner drawer & buttons
  const tOn = !!p.tuner_enabled;
  const tMute = p.tuner_mute !== false;
  const tBtn = document.getElementById('btn-tuner-top');
  if (tBtn) tBtn.className = 'pill ' + (tOn ? 'ok-on' : '');
  const tDrawer = document.getElementById('tuner-drawer');
  if (tDrawer) tDrawer.style.display = tOn ? 'block' : 'none';
  const tMuteBtn = document.getElementById('btn-tuner-mute');
  if (tMuteBtn) {
    tMuteBtn.textContent = tMute ? 'MUTED' : 'LIVE OUT';
    tMuteBtn.className = 'pill ' + (tMute ? 'warn-on' : '');
  }

  renderHudState();

  // Factory Presets (rendered dynamically from server catalog so VST3 & PWA never drift)
  const fList = document.getElementById('factory-preset-list');
  if (fList && store.factoryPresets && store.factoryPresets.length > 0) {
    fList.replaceChildren();
    store.factoryPresets.forEach((fp) => {
      const btn = document.createElement('button');
      btn.className = 'pill';
      btn.textContent = fp.name;
      btn.onclick = () => send({ cmd: 'load_factory_preset', id: fp.id });
      fList.appendChild(btn);
    });
  }

  // User Presets list
  const list = document.getElementById('preset-list');
  list.replaceChildren();
  if (!store.presets || store.presets.length === 0) {
    const empty = document.createElement('div');
    empty.style.cssText = 'font-size:12px;color:var(--muted);padding:4px 2px;';
    empty.textContent = 'No saved presets yet — save the current rig above or import a .json preset.';
    list.appendChild(empty);
  } else {
    store.presets.forEach((name) => {
      const row = document.createElement('div');
      row.className = 'preset-item';
      const span = document.createElement('span');
      span.textContent = name;
      const btns = document.createElement('div');
      btns.className = 'pill-row';
      const loadB = document.createElement('button');
      loadB.className = 'pill fx-on';
      loadB.textContent = 'LOAD';
      loadB.onclick = () => send({ cmd: 'load_preset', name });
      const delB = document.createElement('button');
      delB.className = 'pill';
      delB.textContent = '✕';
      delB.onclick = () => send({ cmd: 'delete_preset', name });
      btns.append(loadB, delB);
      row.append(span, btns);
      list.appendChild(row);
    });
  }
}

export function renderTelemetry(t) {
  feedDiCalibrationTelemetry(t.in_peak, t.in_peak_hold);
  const mIn = document.getElementById('m-in');
  const mOut = document.getElementById('m-out');
  const pIn = peakPct(t.in_peak);
  const pOut = peakPct(Math.max(t.foh_peak, t.iem_peak));
  mIn.style.width = pIn + '%';
  mIn.classList.toggle('hot', t.in_peak > 0.94);
  mOut.style.width = pOut + '%';
  mOut.classList.toggle('hot', Math.max(t.foh_peak, t.iem_peak) > 0.94);

  // Input DI Calibration (-12..-6 dBFS sweet spot)
  const hold = t.in_peak_hold || 0;
  const badge = document.getElementById('in-cal-badge');
  const calFill = document.getElementById('in-cal-fill');
  const calHold = document.getElementById('in-cal-hold');
  calFill.style.width = pIn + '%';
  if (hold < 0.0056) {
    badge.textContent = '-- dB • HIT CHUGS';
    badge.style.color = '#94a3b8';
    calFill.style.background = '#4cd982';
    calHold.style.opacity = '0';
  } else {
    const db = 20 * Math.log10(Math.max(hold, 1e-5));
    let status = 'SWEET SPOT';
    let col = '#4cd982';
    if (db >= -1.0) { status = 'CLIP! ↓GAIN'; col = '#ff4848'; }
    else if (db > -6.0) { status = 'HOT ↓TRIM'; col = '#fb923c'; }
    else if (db < -18.0) { status = 'LOW ↑GAIN'; col = '#60a5fa'; }
    else if (db < -12.0) { status = 'SOFT +GAIN'; col = '#fbbf24'; }
    badge.textContent = `${db.toFixed(1)} dB • ${status}`;
    badge.style.color = col;
    calFill.style.background = col;
    calHold.style.left = peakPct(hold) + '%';
    calHold.style.opacity = '1';
  }

  const now = performance.now();
  if (now - lastCpuUiMs > 280) {
    lastCpuUiMs = now;
    document.getElementById('cpu-txt').textContent = 'DSP ' + t.cpu_pct.toFixed(1) + '%';
  }
  document.getElementById('gate-led').style.color = t.gate_open ? '#4cd982' : '#ef4444';
  document.getElementById('wah-led').style.color = t.wah_active ? '#ffc648' : '#475569';
  const ht = document.getElementById('harm-track');
  if (ht) {
    if (t.harm_detected_midi >= 0) {
      const n1 = KEY_LABELS[((t.harm_detected_midi % 12) + 12) % 12] + (Math.floor(t.harm_detected_midi / 12) - 1);
      const st = Math.round(t.harm_shift_st || 0);
      ht.textContent = `${n1} ${st >= 0 ? '+' : ''}${st}st`;
    } else {
      ht.textContent = '';
    }
  }
  const compGrTxt = document.getElementById('comp-gr-txt');
  const compGrBar = document.getElementById('comp-gr-bar');
  if (compGrTxt && compGrBar) {
    const cgr = t.comp_gr_db || 0;
    compGrTxt.textContent = `GR -${cgr.toFixed(1)} dB`;
    compGrBar.style.width = Math.min(100, (cgr / 16.0) * 100) + '%';
  }
  document.getElementById('chug-gr-txt').textContent = `GR -${t.chug_gr_db.toFixed(1)} dB`;
  document.getElementById('chug-gr-bar').style.width = Math.min(100, (t.chug_gr_db / 8.5) * 100) + '%';
  document.getElementById('hw-audio').textContent = t.audio_device || '--';
  document.getElementById('hw-midi').textContent = t.midi_device || '--';

  // Live Tone Lab limiter GR & pre/post-cab stage meters
  const limEl = document.getElementById('diag-lim-gr');
  if (limEl) {
    const lgr = t.limiter_gr_db || 0;
    limEl.textContent = lgr > 0.05 ? `-${lgr.toFixed(1)} dB` : '0.0 dB';
    limEl.style.color = lgr > 3.0 ? '#ef4444' : (lgr > 0.5 ? '#fbbf24' : '#4cd982');
  }
  const fmtPk = (lin) => (lin > 1e-4 ? `${(20 * Math.log10(lin)).toFixed(1)} dB` : '-- dB');
  const preEl = document.getElementById('diag-pre-cab');
  if (preEl) preEl.textContent = fmtPk(t.pre_cab_peak || 0);
  const postEl = document.getElementById('diag-post-cab');
  if (postEl) postEl.textContent = fmtPk(t.post_cab_peak || 0);
  const btnReamp = document.getElementById('btn-reamp');
  if (btnReamp) {
    btnReamp.style.opacity = t.has_captured_di ? '1' : '0.45';
  }
  const btnTlog = document.getElementById('btn-tlog');
  if (btnTlog) {
    const on = !!t.telemetry_log_enabled;
    btnTlog.classList.toggle('ok-on', on);
    btnTlog.textContent = on ? 'LOG: ON' : 'LOG: OFF';
    const pathEl = document.getElementById('diag-tlog-path');
    if (pathEl && !on) pathEl.style.display = 'none';
  }

  // Pi 5 / Linux stage health badges (temp, undervolt/throttle, xruns, Read-Only SD)
  const roBadge = document.getElementById('badge-ro');
  if (roBadge) roBadge.style.display = t.readonly_fs ? 'inline-block' : 'none';

  const alerts = [];
  if (t.throttled_or_undervolt) alerts.push('LOW V/THROTTLE');
  if (t.cpu_temp_c >= 78) alerts.push(t.cpu_temp_c.toFixed(0) + '°C!');
  if ((t.xrun_count || 0) > 0) alerts.push(t.xrun_count + ' XRUN');
  const hBadge = document.getElementById('badge-health');
  if (hBadge) {
    hBadge.style.display = alerts.length ? 'inline-block' : 'none';
    hBadge.textContent = alerts.join(' • ');
  }
  const hwHealth = document.getElementById('hw-health');
  if (hwHealth) {
    const tempStr = t.cpu_temp_c >= 0 ? (t.cpu_temp_c.toFixed(1) + '°C') : 'N/A';
    const pwrStr = t.throttled_or_undervolt ? 'UNDERVOLT/THROTTLE' : 'PWR OK';
    const fsStr = t.readonly_fs ? 'RO GIG SD' : 'RW SD';
    const nanStr = (t.nan_recoveries || 0) > 0 ? ` • ${t.nan_recoveries} NaN healed` : '';
    hwHealth.textContent = `${tempStr} • ${pwrStr} • ${t.xrun_count || 0} XRUNs • ${fsStr}${nanStr}`;
    hwHealth.style.color = alerts.length ? '#f87171' : (t.readonly_fs ? '#fbbf24' : '#4cd982');
  }

  // Live Chromatic Tuner readout
  if (store.params.tuner_enabled) {
    const midi = t.tuner_midi ?? -1;
    const hz = t.tuner_freq_hz || 0;
    const cents = t.tuner_cents || 0;
    const locked = midi >= 0 && hz > 0;
    const inTune = locked && Math.abs(cents) <= 3.0;
    const close = locked && Math.abs(cents) <= 12.0;
    const col = !locked ? '#94a3b8' : (inTune ? '#4cd982' : (close ? '#fbbf24' : '#ef4444'));
    const tDrawer = document.getElementById('tuner-drawer');
    const tNote = document.getElementById('tuner-note');
    const tSub = document.getElementById('tuner-sub');
    const tNeedle = document.getElementById('tuner-needle');
    if (tDrawer) tDrawer.style.borderColor = col;
    if (tNote) {
      tNote.style.color = col;
      if (locked) {
        const note = KEY_LABELS[((midi % 12) + 12) % 12] + (Math.floor(midi / 12) - 1);
        tNote.textContent = note;
      } else {
        tNote.textContent = '--';
      }
    }
    if (tSub) {
      if (locked) {
        const dir = inTune ? 'IN TUNE' : (cents < 0 ? 'FLAT ▲' : '▼ SHARP');
        tSub.textContent = `${hz.toFixed(1)} Hz • ${cents >= 0 ? '+' : ''}${cents.toFixed(1)} ¢ • ${dir}`;
      } else {
        tSub.textContent = 'Listening...';
      }
    }
    if (tNeedle) {
      tNeedle.style.opacity = locked ? '1' : '0';
      tNeedle.style.background = col;
      const pct = Math.max(4, Math.min(96, 50 + (Math.max(-50, Math.min(50, cents)) / 50) * 46));
      tNeedle.style.left = pct + '%';
    }
  }
  // IEM Click / Metronome live beat LEDs
  const clickBeats = t.click_beats_per_bar || meterBeatCount(store.params.click_meter || '4/4');
  const clickBeat = t.click_beat || 0;
  lastClickActiveBeat = clickBeat;
  renderClickLeds(clickBeats, clickBeat, !!store.params.click_enabled);

  // Always-On 24-bit Recorder live status & auto-refresh on new takes
  syncRecorderTelemetry(t);

  // Post-FX Stereo Wet Looper live status & progress bar (STAGE tab)
  renderLooperTelemetry(t);

  // Per-Song Intro / Backing Track live progress bar (STAGE tab)
  renderBackingTelemetry(t);

  renderHudTelemetry(t);
}

function fmtLoopSec(sec) {
  const s = Math.max(0, sec || 0);
  const m = Math.floor(s / 60);
  const rem = (s - m * 60).toFixed(1).padStart(4, '0');
  return `${m}:${rem}`;
}

function renderBackingTelemetry(t) {
  const bar = document.getElementById('stage-backing-bar');
  if (!bar || bar.style.display === 'none') return;
  const playing = !!t.backing_playing;
  const pos = t.backing_pos_secs || 0;
  const len = t.backing_len_secs || 0;
  bar.dataset.playing = playing ? '1' : '0';
  const btn = document.getElementById('st-backing-btn');
  if (btn) {
    btn.textContent = playing ? '■ PLAYING' : '▶ INTRO';
    btn.className = 'pill stage-backing-btn ' + (playing ? 'ok-on' : 'fx-on');
  }
  const fill = document.getElementById('st-backing-fill');
  if (fill) {
    const pct = len > 0.01 ? Math.min(100, (pos / len) * 100) : 0;
    fill.style.width = pct.toFixed(1) + '%';
  }
  const txt = document.getElementById('st-backing-txt');
  if (txt) {
    const sl = store.setlist;
    const activeSong = (sl.songs || [])[sl.active_song_idx || 0];
    const name = (activeSong && activeSong.backing_track) || 'intro.wav';
    const fmtM = (s) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}`;
    txt.textContent = len > 0.01 ? `${name} • ${fmtM(pos)} / ${fmtM(len)}` : name;
  }
  const stopB = document.getElementById('st-backing-stop');
  if (stopB) stopB.disabled = !playing;
}

function renderLooperTelemetry(t) {
  const card = document.getElementById('card-looper');
  if (!card) return;
  const st = t.looper_state || 'empty';
  const pos = t.looper_pos_secs || 0;
  const len = t.looper_len_secs || 0;
  const ov = t.looper_overdubs || 0;
  const canUndo = !!t.looper_can_undo;
  const undone = !!t.looper_undone;

  if (card.dataset.state !== st) card.dataset.state = st;

  const badge = document.getElementById('looper-state-badge');
  if (badge) {
    const lbls = {
      empty: 'EMPTY',
      recording: '● RECORDING',
      playing: ov > 0 ? `▶ PLAYING • L${ov + 1}` : '▶ PLAYING',
      overdubbing: `● OVERDUB • L${ov + 1}`,
      stopped: '■ STOPPED',
    };
    badge.textContent = lbls[st] || st.toUpperCase();
  }

  const fill = document.getElementById('looper-progress-fill');
  if (fill) {
    let pct = 0;
    if (st === 'recording') pct = Math.min(100, (pos / 60.0) * 100);
    else if (len > 0.01) pct = Math.min(100, (pos / len) * 100);
    fill.style.width = pct.toFixed(1) + '%';
  }

  const timeEl = document.getElementById('looper-time-txt');
  if (timeEl) {
    timeEl.textContent = st === 'recording'
      ? `${fmtLoopSec(pos)} / 1:00.0`
      : `${fmtLoopSec(pos)} / ${fmtLoopSec(len)}`;
  }

  const mainBtn = document.getElementById('btn-looper-main');
  if (mainBtn) {
    const mainTxt = {
      empty: '● REC',
      recording: '▶ PLAY (LOCK)',
      playing: '● OVERDUB',
      overdubbing: '▶ PLAY',
      stopped: '▶ RESUME',
    };
    mainBtn.textContent = mainTxt[st] || '● REC';
  }
  const stopBtn = document.getElementById('btn-looper-stop');
  if (stopBtn) stopBtn.disabled = st === 'empty' || st === 'stopped';
  const undoBtn = document.getElementById('btn-looper-undo');
  if (undoBtn) {
    undoBtn.disabled = !canUndo;
    undoBtn.textContent = undone ? 'REDO' : 'UNDO';
    undoBtn.className = 'pill looper-act-btn' + (undone ? ' warn-on' : '');
  }
  const clrBtn = document.getElementById('btn-looper-clear');
  if (clrBtn) clrBtn.disabled = st === 'empty';
}

export function savePreset() {
  const inp = document.getElementById('preset-name');
  const name = inp.value.trim();
  if (!name) return showToast('Enter a preset name first');
  send({ cmd: 'save_preset', name });
  inp.value = '';
}

export function resetDefaultTone() {
  if (!confirm('Reset current tone to factory default? (FOH/IEM trims, setlist, and saved presets are preserved.)')) return;
  send({ cmd: 'reset_default' });
}

export function exportPresetJson() {
  window.location.href = '/api/preset/export';
  showToast('Exported current tone (.json) — loadable in Ableton VST3/CLAP');
}

export async function importPresetJson(input) {
  if (!input.files || !input.files[0]) return;
  const fd = new FormData();
  fd.append('file', input.files[0]);
  try {
    const res = await fetch('/api/preset/import', { method: 'POST', body: fd });
    const data = await res.json();
    showToast(data.ok ? `Imported preset: ${data.name}` : `Error: ${data.error}`);
  } catch (e) {
    showToast('Preset import failed');
  }
  input.value = '';
}
