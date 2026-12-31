// Stage tab, Song Mode, Setlist CRUD/reorder, Tap Tempo, and Scene capture.

import {
  ACCENTS,
  KEY_LABELS,
  SCALE_LABELS,
  pad2,
  patch,
  send,
  showToast,
  store,
  updateSliderFill,
} from './state.js';

const MAX_SCENES = 10;
let editingMode = null; // null | 'new' | 'edit'
let editingSongId = null;
let lastEditorScenesSig = '';

function resolveEditingSongIdx() {
  if (editingMode !== 'edit' || !editingSongId) return -1;
  const songs = store.setlist.songs || [];
  return songs.findIndex((s) => s.id === editingSongId);
}

function formatPcRange(count) {
  return count <= 1 ? 'PC 0' : `PC 0–${count - 1}`;
}

function renderEditorScenes(songIdx, force = false) {
  const wrap = document.getElementById('ed-scenes-wrap');
  const list = document.getElementById('ed-scenes-list');
  const countEl = document.getElementById('ed-sc-count');
  const addBtn = document.getElementById('ed-add-scene-btn');
  if (!wrap || !list) return;

  const songs = store.setlist.songs || [];
  if (songIdx === null || songIdx < 0 || songIdx >= songs.length) {
    wrap.style.display = 'none';
    lastEditorScenesSig = '';
    return;
  }

  const song = songs[songIdx];
  const scenes = song.scenes || [];
  const sig = `${songIdx}:${scenes.length}:${scenes.map((s) => s.name).join('|')}`;
  if (!force && sig === lastEditorScenesSig) return;
  const ae = document.activeElement;
  const editingField = !!(
    ae &&
    (ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA' || ae.tagName === 'SELECT') &&
    list.contains(ae)
  );
  if (!force && editingField) return;
  lastEditorScenesSig = sig;

  wrap.style.display = 'flex';
  if (countEl) countEl.textContent = String(scenes.length);
  if (addBtn) addBtn.disabled = scenes.length >= MAX_SCENES;

  list.replaceChildren();
  scenes.forEach((sc, i) => {
    const row = document.createElement('div');
    row.className = 'ed-sc-row';

    const tag = document.createElement('span');
    tag.className = 'ed-sc-tag';
    tag.textContent = `SC ${i + 1}`;

    const inp = document.createElement('input');
    inp.className = 'text-in ed-sc-input';
    inp.value = sc.name || `SCENE ${i + 1}`;
    inp.placeholder = `Scene ${i + 1} name`;

    const upB = document.createElement('button');
    upB.type = 'button';
    upB.className = 'mini-ic';
    upB.textContent = '↑';
    upB.disabled = i === 0;
    upB.onclick = () => {
      const curIdx = resolveEditingSongIdx();
      if (curIdx >= 0) send({ cmd: 'move_scene', song_idx: curIdx, from_idx: i, to_idx: i - 1 });
    };

    const dnB = document.createElement('button');
    dnB.type = 'button';
    dnB.className = 'mini-ic';
    dnB.textContent = '↓';
    dnB.disabled = i === scenes.length - 1;
    dnB.onclick = () => {
      const curIdx = resolveEditingSongIdx();
      if (curIdx >= 0) send({ cmd: 'move_scene', song_idx: curIdx, from_idx: i, to_idx: i + 1 });
    };

    const delB = document.createElement('button');
    delB.type = 'button';
    delB.className = 'mini-ic';
    delB.textContent = '✕';
    delB.disabled = scenes.length <= 1;
    delB.onclick = () => {
      if (scenes.length <= 1) return showToast('Keep at least 1 scene');
      const curIdx = resolveEditingSongIdx();
      if (curIdx >= 0 && confirm(`Delete scene "${sc.name || 'SCENE ' + (i + 1)}"?`)) {
        send({ cmd: 'delete_scene', song_idx: curIdx, scene_idx: i });
      }
    };

    row.append(tag, inp, upB, dnB, delB);
    list.appendChild(row);
  });
}

export function renderStage(curBpm, effMs) {
  const sl = store.setlist;
  const btnMode = document.getElementById('btn-song-mode');
  if (btnMode) {
    btnMode.textContent = sl.song_mode_enabled ? 'SONG MODE ON' : 'SONG MODE OFF';
    btnMode.className = 'pill ' + (sl.song_mode_enabled ? 'ok-on' : '');
  }
  const bpmEl = document.getElementById('st-bpm-val');
  if (bpmEl) bpmEl.textContent = curBpm.toFixed(1);
  const msEl = document.getElementById('st-dly-ms');
  if (msEl) msEl.textContent = `${Math.round(effMs)} ms (${(store.params.delay_sync || 'free').toUpperCase()})`;

  const songs = sl.songs || [];
  if (!songs.length) return;
  const sIdx = Math.min(sl.active_song_idx || 0, songs.length - 1);
  const song = songs[sIdx];
  const scenes = song.scenes || [];
  const scCount = Math.max(1, scenes.length);
  const scIdx = Math.min(sl.active_scene_idx || 0, scCount - 1);

  const pcSuffix = sl.song_mode_enabled ? ` • ${formatPcRange(scCount)}` : '';
  document.getElementById('st-song-num').textContent =
    `SONG ${pad2(sIdx + 1)} / ${pad2(songs.length)}${pcSuffix}`;
  document.getElementById('st-song-name').textContent = song.name;
  const kLbl = KEY_LABELS[song.harm_key || 0] || 'E';
  const sLbl = SCALE_LABELS[song.harm_scale] || 'Nat Min';
  document.getElementById('st-song-meta').textContent = `${Math.round(song.bpm)} BPM • ${kLbl} ${sLbl}`;

  const nextIdx = (sIdx + 1) % songs.length;
  document.getElementById('st-next-song').textContent =
    `NEXT: ${pad2(nextIdx + 1)}. ${songs[nextIdx].name} (${Math.round(songs[nextIdx].bpm)} BPM)`;

  const addScBtn = document.getElementById('btn-add-scene');
  if (addScBtn) addScBtn.disabled = scenes.length >= MAX_SCENES;

  // Per-song Intro / Backing Track bar (only shown when active song has a track attached)
  const stBkBar = document.getElementById('stage-backing-bar');
  if (stBkBar) {
    if (song.backing_track) {
      stBkBar.style.display = 'flex';
      const txtEl = document.getElementById('st-backing-txt');
      if (txtEl && stBkBar.dataset.playing !== '1') {
        txtEl.textContent = song.backing_track;
      }
      const syncEl = document.getElementById('st-backing-sync');
      if (syncEl) syncEl.style.display = song.backing_sync_click ? 'inline-block' : 'none';
    } else {
      stBkBar.style.display = 'none';
    }
  }

  // Dynamic Scene Pads (1..10)
  const grid = document.getElementById('stage-scenes');
  const stageCols = scCount <= 4 ? scCount : (scCount <= 6 ? 3 : (scCount <= 8 ? 4 : 5));
  grid.style.setProperty('--stage-cols', String(stageCols));
  grid.replaceChildren();
  scenes.forEach((sc, i) => {
    const btn = document.createElement('button');
    btn.className = 'scene-pad' + (i === scIdx ? ' active' : '');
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
    scLbl.textContent = `SCENE ${i + 1}`;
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

    btn.append(strip, head, nameEl, subEl);
    btn.onclick = () => send({ cmd: 'select_song_scene', song_idx: sIdx, scene_idx: i });
    grid.appendChild(btn);
  });

  // Ordered Setlist
  const slList = document.getElementById('setlist-list');
  slList.replaceChildren();
  songs.forEach((s, idx) => {
    const row = document.createElement('div');
    row.className = 'song-row' + (idx === sIdx ? ' active' : '');
    const kn = KEY_LABELS[s.harm_key || 0] || 'E';
    const sn = SCALE_LABELS[s.harm_scale] || 'Nat Min';
    const sScenes = s.scenes || [];
    const scNames = sScenes.map((x, k) => `${k + 1}:${x.name}`).join('  ');

    const badge = document.createElement('div');
    badge.className = 'song-badge';
    badge.textContent = pad2(idx + 1);

    const info = document.createElement('div');
    info.className = 'song-info';
    info.onclick = () => send({ cmd: 'select_song_scene', song_idx: idx, scene_idx: 0 });
    const tDiv = document.createElement('div');
    tDiv.className = 'song-info-title';
    tDiv.textContent = s.name;
    const subDiv = document.createElement('div');
    subDiv.className = 'song-info-sub';
    const bkTag = s.backing_track ? ' • ♫ INTRO' : '';
    subDiv.textContent = `${Math.round(s.bpm)} BPM • ${kn} ${sn} • ${sScenes.length} sc${bkTag}`;
    const scDiv = document.createElement('div');
    scDiv.className = 'song-info-sub';
    scDiv.style.color = '#7c8ba6';
    scDiv.textContent = scNames;
    info.append(tDiv, subDiv, scDiv);

    const acts = document.createElement('div');
    acts.className = 'song-acts';
    const upB = document.createElement('button');
    upB.className = 'mini-ic';
    upB.textContent = '↑';
    upB.disabled = idx === 0;
    upB.onclick = () => send({ cmd: 'move_song', from_idx: idx, to_idx: idx - 1 });
    const dnB = document.createElement('button');
    dnB.className = 'mini-ic';
    dnB.textContent = '↓';
    dnB.disabled = idx === songs.length - 1;
    dnB.onclick = () => send({ cmd: 'move_song', from_idx: idx, to_idx: idx + 1 });
    const edB = document.createElement('button');
    edB.className = 'mini-ic';
    edB.textContent = '✎';
    edB.onclick = () => openSongEditor(idx);
    const delB = document.createElement('button');
    delB.className = 'mini-ic';
    delB.textContent = '✕';
    delB.onclick = () => {
      if (songs.length <= 1) return showToast('Keep at least 1 song');
      if (confirm(`Remove "${s.name}" from setlist?`)) send({ cmd: 'delete_song', song_idx: idx });
    };
    acts.append(upB, dnB, edB, delB);

    row.append(badge, info, acts);
    slList.appendChild(row);
  });

  if (editingMode === 'edit') {
    const resolvedIdx = resolveEditingSongIdx();
    if (resolvedIdx < 0) {
      closeSongEditor();
    } else {
      const titleEl = document.getElementById('ed-title');
      if (titleEl) titleEl.textContent = `EDIT SONG ${pad2(resolvedIdx + 1)}`;
      renderEditorScenes(resolvedIdx, false);
      renderEditorBacking(resolvedIdx);
    }
  }
}

function renderEditorBacking(songIdx) {
  const wrap = document.getElementById('ed-backing-wrap');
  if (!wrap) return;
  const songs = store.setlist.songs || [];
  if (songIdx === null || songIdx < 0 || songIdx >= songs.length) {
    wrap.style.display = 'none';
    return;
  }
  const song = songs[songIdx];
  wrap.style.display = 'flex';
  const nameEl = document.getElementById('ed-backing-name');
  const delBtn = document.getElementById('ed-backing-del');
  const optsEl = document.getElementById('ed-backing-opts');
  const lvlEl = document.getElementById('s-ed-backing-lvl');
  const lvlVal = document.getElementById('v-ed-backing-lvl');
  const syncBtn = document.getElementById('btn-ed-backing-sync');
  if (song.backing_track) {
    if (nameEl) {
      nameEl.textContent = `Attached: ${song.backing_track}`;
      nameEl.style.color = '#7dd3fc';
    }
    if (delBtn) delBtn.style.display = 'inline-block';
    if (optsEl) optsEl.style.display = 'flex';
    const db = Number(song.backing_level_db ?? -6.0);
    if (lvlEl) {
      if (lvlEl.dataset.dragging !== '1') lvlEl.value = String(db);
      updateSliderFill(lvlEl);
    }
    if (lvlVal) lvlVal.textContent = `${db >= 0 ? '+' : ''}${db.toFixed(1)} dB`;
    if (syncBtn) {
      const on = !!song.backing_sync_click;
      syncBtn.textContent = on ? 'SYNC CLICK: ON' : 'SYNC CLICK: OFF';
      syncBtn.className = 'pill ' + (on ? 'warn-on' : '');
    }
  } else {
    if (nameEl) {
      nameEl.textContent = 'No backing track attached (upload mono/stereo .wav)';
      nameEl.style.color = 'var(--muted)';
    }
    if (delBtn) delBtn.style.display = 'none';
    if (optsEl) optsEl.style.display = 'none';
  }
}

export async function uploadSongBacking(input) {
  const songIdx = resolveEditingSongIdx();
  const file = input && input.files && input.files[0];
  if (songIdx < 0 || !file) return;
  const fd = new FormData();
  fd.append('file', file);
  showToast(`Uploading ${file.name}...`);
  try {
    const res = await fetch(`/api/songs/${songIdx}/backing`, { method: 'POST', body: fd });
    const d = await res.json();
    if (!d || !d.ok) {
      showToast('Backing upload failed: ' + ((d && d.error) || 'invalid WAV'));
    }
  } catch (_) {
    showToast('Backing track upload failed');
  }
  input.value = '';
}

export async function removeSongBacking() {
  const songIdx = resolveEditingSongIdx();
  if (songIdx < 0) return;
  try {
    const res = await fetch(`/api/songs/${songIdx}/backing`, { method: 'DELETE' });
    const d = await res.json();
    if (!d || !d.ok) showToast('Remove failed: ' + ((d && d.error) || 'unknown'));
  } catch (_) {
    showToast('Failed to remove backing track');
  }
}

export function updateSongBackingLevel(val) {
  const songIdx = resolveEditingSongIdx();
  if (songIdx < 0) return;
  const song = (store.setlist.songs || [])[songIdx];
  if (!song) return;
  const db = parseFloat(val);
  const lvlVal = document.getElementById('v-ed-backing-lvl');
  if (lvlVal) lvlVal.textContent = `${db >= 0 ? '+' : ''}${db.toFixed(1)} dB`;
  send({
    cmd: 'update_song_backing',
    song_idx: songIdx,
    level_db: db,
    sync_click: !!song.backing_sync_click,
  });
}

export function toggleSongBackingSync() {
  const songIdx = resolveEditingSongIdx();
  if (songIdx < 0) return;
  const song = (store.setlist.songs || [])[songIdx];
  if (!song) return;
  send({
    cmd: 'update_song_backing',
    song_idx: songIdx,
    level_db: Number(song.backing_level_db ?? -6.0),
    sync_click: !song.backing_sync_click,
  });
}

export function tapTempo() {
  send({ cmd: 'tap_tempo' });
}

export function nudgeBpm(d) {
  const next = Math.max(40, Math.min(260, Math.round((store.params.bpm || 120) + d)));
  patch({ bpm: next });
}

export function toggleSongMode() {
  send({ cmd: 'set_song_mode', enabled: !store.setlist.song_mode_enabled });
}

export function captureActiveScene() {
  const sIdx = store.setlist.active_song_idx || 0;
  const scIdx = store.setlist.active_scene_idx || 0;
  send({ cmd: 'capture_scene', song_idx: sIdx, scene_idx: scIdx, name: null });
}

export function addSceneToActiveSong() {
  const sIdx = store.setlist.active_song_idx || 0;
  const songs = store.setlist.songs || [];
  const song = songs[sIdx];
  if (!song) return;
  if ((song.scenes || []).length >= MAX_SCENES) return showToast(`Maximum ${MAX_SCENES} scenes per song`);
  send({ cmd: 'add_scene', song_idx: sIdx, name: null });
}

export function addSceneInEditor() {
  const songIdx = resolveEditingSongIdx();
  if (songIdx < 0) return;
  const song = (store.setlist.songs || [])[songIdx];
  if (!song) return;
  if ((song.scenes || []).length >= MAX_SCENES) return showToast(`Maximum ${MAX_SCENES} scenes per song`);
  send({ cmd: 'add_scene', song_idx: songIdx, name: null });
}

export function openSongEditor(idx) {
  lastEditorScenesSig = '';
  const box = document.getElementById('song-editor');
  if (idx < 0) {
    editingMode = 'new';
    editingSongId = null;
    box.classList.add('open');
    document.getElementById('ed-title').textContent = 'ADD NEW SONG';
    document.getElementById('ed-name').value = '';
    document.getElementById('ed-bpm').value = '130';
    document.getElementById('ed-key').value = '4';
    document.getElementById('ed-scale').value = 'nat_min';
    renderEditorScenes(-1, true);
    renderEditorBacking(-1);
  } else {
    const s = (store.setlist.songs || [])[idx];
    if (!s) return;
    editingMode = 'edit';
    editingSongId = s.id;
    box.classList.add('open');
    document.getElementById('ed-title').textContent = `EDIT SONG ${pad2(idx + 1)}`;
    document.getElementById('ed-name').value = s.name;
    document.getElementById('ed-bpm').value = Math.round(s.bpm);
    document.getElementById('ed-key').value = String(s.harm_key || 0);
    document.getElementById('ed-scale').value = s.harm_scale || 'nat_min';
    renderEditorScenes(idx, true);
    renderEditorBacking(idx);
  }
  document.getElementById('ed-name').focus();
}

export function closeSongEditor() {
  editingMode = null;
  editingSongId = null;
  lastEditorScenesSig = '';
  document.getElementById('song-editor').classList.remove('open');
}

export function submitSongEditor() {
  const name = document.getElementById('ed-name').value.trim();
  if (!name) return showToast('Enter a song title');
  const bpm = parseFloat(document.getElementById('ed-bpm').value) || 120;
  const harm_key = parseInt(document.getElementById('ed-key').value, 10) || 0;
  const harm_scale = document.getElementById('ed-scale').value || 'nat_min';
  if (editingMode !== 'edit') {
    send({ cmd: 'add_song', name, bpm, harm_key, harm_scale });
  } else {
    const songIdx = resolveEditingSongIdx();
    if (songIdx < 0) {
      closeSongEditor();
      return showToast('Song no longer exists');
    }
    const inputs = Array.from(document.querySelectorAll('#ed-scenes-list .ed-sc-input'));
    const scene_names = inputs.map((el, i) => el.value.trim() || `SCENE ${i + 1}`);
    send({ cmd: 'update_song_meta', song_idx: songIdx, name, bpm, harm_key, harm_scale, scene_names });
  }
  closeSongEditor();
}

export function exportSetlistJson() {
  window.location.href = '/api/setlist/export';
  showToast('Exported Setlist (.json)');
}

export async function importSetlistJson(input) {
  if (!input.files || !input.files[0]) return;
  const fd = new FormData();
  fd.append('file', input.files[0]);
  try {
    const res = await fetch('/api/setlist/import', { method: 'POST', body: fd });
    const data = await res.json();
    showToast(data.ok ? `Imported setlist (${data.songs} songs)` : `Error: ${data.error}`);
  } catch (e) {
    showToast('Setlist import failed');
  }
  input.value = '';
}
