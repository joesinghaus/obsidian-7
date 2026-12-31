// Obsidian-7 Rack PWA entry point (native ES module, zero build tools).

import {
  exportPresetJson,
  importPresetJson,
  initGeqFaders,
  renderState,
  renderTelemetry,
  resetDefaultTone,
  resetInputPeak,
  savePreset,
  selectChannel,
  setNum,
  switchTab,
  toggleBool,
} from './controls.js';
import {
  cycleWakeLockMode,
  flashHudFootswitch,
  initWakeLockListeners,
  renderHudFootswitchStrip,
  syncWakeLock,
  toggleHudMode,
} from './hud.js';
import {
  applyInputDbAll,
  applyRecorderConfig,
  armMidiLearn,
  clearMidiMonitor,
  closeConfirmModal,
  closeRecorderPlayer,
  confirmModalAction,
  downloadFcbSysex,
  exportMidiMapJson,
  exportRigBackup,
  flashFcb1010,
  flashMidiLed,
  importMidiMapJson,
  promptRestoreRigBackup,
  promptSystemPower,
  refreshFcb1010Info,
  refreshRecorder,
  renderCaptureControls,
  renderMidiMap,
  renderMidiMonitor,
  renderToneLabReport,
  resetMidiMap,
  run4TapCapture,
  runDiCalibration,
  selectFcbBank,
  selectFcbLayout,
  setCapCountIn,
  setCapSecs,
  setToneLabTap,
  switchIoSubtab,
  switchMidiTab,
  toggleCapBeep,
  toggleReampDi,
  toggleRecorderDryDi,
  toggleRecorderEnabled,
  toggleTelemetryLog,
  triggerShowMode,
  uploadIr,
  uploadIrB,
} from './io.js';
import {
  addSceneInEditor,
  addSceneToActiveSong,
  captureActiveScene,
  closeSongEditor,
  exportSetlistJson,
  importSetlistJson,
  nudgeBpm,
  openSongEditor,
  removeSongBacking,
  submitSongEditor,
  tapTempo,
  toggleSongBackingSync,
  toggleSongMode,
  updateSongBackingLevel,
  uploadSongBacking,
} from './setlist.js';
import {
  connectWs,
  initSliderFills,
  patch,
  send,
  setStateRenderer,
  showToast,
  store,
} from './state.js';

if ('serviceWorker' in navigator) {
  navigator.serviceWorker.register('/sw.js').catch(() => {});
}

// Expose callbacks used by inline HTML onclick/oninput/onchange attributes
Object.assign(window, {
  addSceneInEditor,
  addSceneToActiveSong,
  applyInputDbAll,
  applyRecorderConfig,
  armMidiLearn,
  captureActiveScene,
  clearMidiMonitor,
  closeConfirmModal,
  closeRecorderPlayer,
  closeSongEditor,
  confirmModalAction,
  cycleWakeLockMode,
  downloadFcbSysex,
  exportMidiMapJson,
  exportPresetJson,
  exportRigBackup,
  exportSetlistJson,
  flashFcb1010,
  importMidiMapJson,
  importPresetJson,
  importSetlistJson,
  nudgeBpm,
  openSongEditor,
  patch,
  promptRestoreRigBackup,
  promptSystemPower,
  refreshFcb1010Info,
  refreshRecorder,
  removeSongBacking,
  resetDefaultTone,
  resetInputPeak,
  resetMidiMap,
  run4TapCapture,
  runDiCalibration,
  savePreset,
  selectChannel,
  selectFcbBank,
  selectFcbLayout,
  send,
  setCapCountIn,
  setCapSecs,
  setNum,
  setToneLabTap,
  submitSongEditor,
  switchIoSubtab,
  switchMidiTab,
  switchTab,
  tapTempo,
  toggleBool,
  toggleCapBeep,
  toggleHudMode,
  toggleReampDi,
  toggleRecorderDryDi,
  toggleRecorderEnabled,
  toggleTelemetryLog,
  toggleSongBackingSync,
  toggleSongMode,
  triggerShowMode,
  updateSongBackingLevel,
  uploadIr,
  uploadIrB,
  uploadSongBacking,
});

setStateRenderer(renderState);
initSliderFills();
initGeqFaders();
initWakeLockListeners();
renderCaptureControls();

let savedIoSub = 'audio';
try {
  savedIoSub = sessionStorage.getItem('obsidian7_io_subtab') || 'audio';
} catch (_) {}
switchIoSubtab(savedIoSub, { persist: false, refresh: false });

if (new URLSearchParams(location.search).get('hud') === '1') {
  toggleHudMode(true);
} else {
  syncWakeLock();
}

connectWs({
  onState: (msg) => {
    if (msg.midi_map) renderMidiMap();
    renderState();
  },
  onTelemetry: renderTelemetry,
  onNotice: showToast,
  onMidiActivity: (msg) => {
    flashMidiLed();
    renderMidiMonitor();
    flashHudFootswitch(msg);
  },
});

// Restore latest Tone Lab capture summary, active telemetry log path, MIDI map & monitor history on initial load
fetch('/api/diagnostics')
  .then((r) => r.json())
  .then((d) => {
    if (d && d.last_capture) renderToneLabReport(d.last_capture);
    const tlog = d && d.telemetry_log;
    const pathEl = document.getElementById('diag-tlog-path');
    if (pathEl && tlog && tlog.enabled && tlog.file_pattern) {
      pathEl.style.display = 'block';
      pathEl.textContent = `Logging JSONL -> ${tlog.file_pattern}`;
    }
  })
  .catch(() => {});

fetch('/api/midi_map')
  .then((r) => r.json())
  .then((m) => {
    if (m && m.cc) {
      store.midiMap = m;
      renderMidiMap();
      renderHudFootswitchStrip();
    }
  })
  .catch(() => {});

fetch('/api/midi_monitor')
  .then((r) => r.json())
  .then((d) => {
    if (d && d.ok) {
      store.midiEvents = d.events || [];
      store.midiLearn = d.learn_target || null;
      renderMidiMonitor();
      renderMidiMap();
    }
  })
  .catch(() => {});

refreshRecorder(true);
