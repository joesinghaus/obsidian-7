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
  setInt,
  setNum,
  switchTab,
  toggleBool,
} from './controls.js';
import {
  cycleWakeLockMode,
  initWakeLockListeners,
  syncWakeLock,
  toggleHudMode,
} from './hud.js';
import {
  exportMidiMapJson,
  importMidiMapJson,
  renderCaptureControls,
  renderMidiMap,
  renderToneLabReport,
  resetMidiMap,
  run4TapCapture,
  setCapCountIn,
  setCapSecs,
  setToneLabTap,
  toggleCapBeep,
  toggleReampDi,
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
  submitSongEditor,
  tapTempo,
  toggleSongMode,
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
  captureActiveScene,
  closeSongEditor,
  cycleWakeLockMode,
  exportMidiMapJson,
  exportPresetJson,
  exportSetlistJson,
  importMidiMapJson,
  importPresetJson,
  importSetlistJson,
  nudgeBpm,
  openSongEditor,
  patch,
  resetDefaultTone,
  resetInputPeak,
  resetMidiMap,
  run4TapCapture,
  savePreset,
  selectChannel,
  send,
  setCapCountIn,
  setCapSecs,
  setInt,
  setNum,
  setToneLabTap,
  submitSongEditor,
  switchTab,
  tapTempo,
  toggleBool,
  toggleCapBeep,
  toggleHudMode,
  toggleReampDi,
  toggleTelemetryLog,
  toggleSongMode,
  triggerShowMode,
  uploadIr,
  uploadIrB,
});

setStateRenderer(renderState);
initSliderFills();
initGeqFaders();
initWakeLockListeners();
renderCaptureControls();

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
});

// Restore latest Tone Lab capture summary & active MIDI map on initial load
fetch('/api/diagnostics')
  .then((r) => r.json())
  .then((d) => {
    if (d && d.last_capture) renderToneLabReport(d.last_capture);
  })
  .catch(() => {});

fetch('/api/midi_map')
  .then((r) => r.json())
  .then((m) => {
    if (m && m.cc) {
      store.midiMap = m;
      renderMidiMap();
    }
  })
  .catch(() => {});
