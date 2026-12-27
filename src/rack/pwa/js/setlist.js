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
} from './state.js';

const MAX_SCENES = 10;
let editingSongIdx = null;
let lastEditorScenesSig = '';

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
  if (!force && list.contains(document.activeElement)) return;
  lastEditorScenesSig = sig;

  wrap.style.display = 'flex';
  if (countEl) countEl.textContent = String(scenes.length);
  if (addBtn) addBtn.disabled = scenes.length >= MAX_SCENES;

  list.innerHTML = '';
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
    upB.onclick = () => send({ cmd: 'move_scene', song_idx: songIdx, from_idx: i, to_idx: i - 1 });

    const dnB = document.createElement('button');
    dnB.type = 'button';
    dnB.className = 'mini-ic';
    dnB.textContent = '↓';
    dnB.disabled = i === scenes.length - 1;
    dnB.onclick = () => send({ cmd: 'move_scene', song_idx: songIdx, from_idx: i, to_idx: i + 1 });

    const delB = document.createElement('button');
    delB.type = 'button';
    delB.className = 'mini-ic';
    delB.textContent = '✕';
    delB.disabled = scenes.length <= 1;
    delB.onclick = () => {
      if (scenes.length <= 1) return showToast('Keep at least 1 scene');
      if (confirm(`Delete scene "${sc.name || 'SCENE ' + (i + 1)}"?`)) {
        send({ cmd: 'delete_scene', song_idx: songIdx, scene_idx: i });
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

  document.getElementById('st-song-num').textContent =
    `SONG ${pad2(sIdx + 1)} / ${pad2(songs.length)} • ${formatPcRange(scCount)}`;
  document.getElementById('st-song-name').textContent = song.name;
  const kLbl = KEY_LABELS[song.harm_key || 0] || 'E';
  const sLbl = SCALE_LABELS[song.harm_scale] || 'Nat Min';
  const dLbl = song.drop_semitones ? `Drop ${song.drop_semitones > 0 ? '+' : ''}${song.drop_semitones}st` : 'Std';
  document.getElementById('st-song-meta').textContent = `${Math.round(song.bpm)} BPM • ${kLbl} ${sLbl} • ${dLbl}`;

  const nextIdx = (sIdx + 1) % songs.length;
  document.getElementById('st-next-song').textContent =
    `NEXT: ${pad2(nextIdx + 1)}. ${songs[nextIdx].name} (${Math.round(songs[nextIdx].bpm)} BPM)`;

  const addScBtn = document.getElementById('btn-add-scene');
  if (addScBtn) addScBtn.disabled = scenes.length >= MAX_SCENES;

  // Dynamic Scene Pads (1..10)
  const grid = document.getElementById('stage-scenes');
  const stageCols = scCount <= 4 ? scCount : (scCount <= 6 ? 3 : (scCount <= 8 ? 4 : 5));
  grid.style.setProperty('--stage-cols', String(stageCols));
  grid.innerHTML = '';
  scenes.forEach((sc, i) => {
    const btn = document.createElement('button');
    btn.className = 'scene-pad' + (i === scIdx ? ' active' : '');
    const ch = (sc.params && sc.params.channel) || 'rhythm';
    const col = ACCENTS[ch] || '#e82436';
    const badges = [ch.toUpperCase()];
    if (sc.params && sc.params.harm_enabled) badges.push('HARM');
    if (sc.params && sc.params.delay_enabled) badges.push('DLY');
    if (sc.params && sc.params.reverb_shimmer > 0.05) badges.push('SHIM');
    if (sc.params && sc.params.trem_enabled) badges.push(sc.params.trem_stereo > 0.5 ? 'PAN' : 'TREM');
    if (sc.params && sc.params.phaser_enabled) badges.push('PHAS');
    btn.innerHTML = `
      <div class="sc-strip" style="background:${col};box-shadow:0 0 10px ${col}"></div>
      <div class="sc-head"><span>SCENE ${i + 1}</span><span>PC ${i}</span></div>
      <div class="sc-name"></div>
      <div class="sc-sub">${badges.join(' • ')}</div>
    `;
    btn.querySelector('.sc-name').textContent = sc.name || `SCENE ${i + 1}`;
    btn.onclick = () => send({ cmd: 'select_song_scene', song_idx: sIdx, scene_idx: i });
    grid.appendChild(btn);
  });

  // Ordered Setlist
  const slList = document.getElementById('setlist-list');
  slList.innerHTML = '';
  songs.forEach((s, idx) => {
    const row = document.createElement('div');
    row.className = 'song-row' + (idx === sIdx ? ' active' : '');
    const kn = KEY_LABELS[s.harm_key || 0] || 'E';
    const sn = SCALE_LABELS[s.harm_scale] || 'Nat Min';
    const dr = s.drop_semitones ? ` • ${s.drop_semitones}st` : '';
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
    subDiv.textContent = `${Math.round(s.bpm)} BPM • ${kn} ${sn}${dr} • ${sScenes.length} sc`;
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

  if (editingSongIdx !== null && editingSongIdx >= 0) {
    renderEditorScenes(editingSongIdx, false);
  }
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
  if (editingSongIdx === null || editingSongIdx < 0) return;
  const song = (store.setlist.songs || [])[editingSongIdx];
  if (!song) return;
  if ((song.scenes || []).length >= MAX_SCENES) return showToast(`Maximum ${MAX_SCENES} scenes per song`);
  send({ cmd: 'add_scene', song_idx: editingSongIdx, name: null });
}

export function openSongEditor(idx) {
  editingSongIdx = idx;
  lastEditorScenesSig = '';
  const box = document.getElementById('song-editor');
  box.classList.add('open');
  if (idx < 0) {
    document.getElementById('ed-title').textContent = 'ADD NEW SONG';
    document.getElementById('ed-name').value = '';
    document.getElementById('ed-bpm').value = '130';
    document.getElementById('ed-drop').value = '0';
    document.getElementById('ed-key').value = '4';
    document.getElementById('ed-scale').value = 'nat_min';
    renderEditorScenes(-1, true);
  } else {
    const s = store.setlist.songs[idx];
    document.getElementById('ed-title').textContent = `EDIT SONG ${pad2(idx + 1)}`;
    document.getElementById('ed-name').value = s.name;
    document.getElementById('ed-bpm').value = Math.round(s.bpm);
    document.getElementById('ed-drop').value = String(s.drop_semitones || 0);
    document.getElementById('ed-key').value = String(s.harm_key || 0);
    document.getElementById('ed-scale').value = s.harm_scale || 'nat_min';
    renderEditorScenes(idx, true);
  }
  document.getElementById('ed-name').focus();
}

export function closeSongEditor() {
  editingSongIdx = null;
  lastEditorScenesSig = '';
  document.getElementById('song-editor').classList.remove('open');
}

export function submitSongEditor() {
  const name = document.getElementById('ed-name').value.trim();
  if (!name) return showToast('Enter a song title');
  const bpm = parseFloat(document.getElementById('ed-bpm').value) || 120;
  const drop_semitones = parseInt(document.getElementById('ed-drop').value, 10) || 0;
  const harm_key = parseInt(document.getElementById('ed-key').value, 10) || 0;
  const harm_scale = document.getElementById('ed-scale').value || 'nat_min';
  if (editingSongIdx === null || editingSongIdx < 0) {
    send({ cmd: 'add_song', name, bpm, harm_key, harm_scale, drop_semitones });
  } else {
    const inputs = Array.from(document.querySelectorAll('#ed-scenes-list .ed-sc-input'));
    const scene_names = inputs.map((el, i) => el.value.trim() || `SCENE ${i + 1}`);
    send({ cmd: 'update_song_meta', song_idx: editingSongIdx, name, bpm, harm_key, harm_scale, drop_semitones, scene_names });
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
