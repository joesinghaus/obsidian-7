//! Zero-dependency PKZIP (STORE) rig backup export & validated import.
//!
//! Exports `last_state.json`, `presets.json`, `setlist.json`, `midi_map.json`,
//! and custom `.wav` cab IRs under `irs/` (excluding large `recordings/`, `logs/`,
//! and `captures/`). On import, validates every path, CRC-32 checksum, JSON schema,
//! and WAV header before writing atomically and relinking custom IR paths into the
//! target machine's `config_dir/irs/`.

use crate::midi_map::MidiMap;
use crate::rack::diagnostics::MAX_IR_FILE_BYTES;
use crate::rack::setlist::SetlistState;
use crate::rack::state::{RackParams, RackShared};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_BACKUP_ZIP_BYTES: usize = 32 * 1024 * 1024;
const MAX_BACKUP_ENTRIES: usize = 128;

#[derive(Debug, Clone, Serialize)]
pub struct BackupImportSummary {
    pub ok: bool,
    pub presets_count: usize,
    pub songs_count: usize,
    pub irs_count: usize,
    pub restored_last_state: bool,
    pub restored_midi_map: bool,
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Build an uncompressed (method 0 STORE) standard PKZIP archive from `(name, bytes)` entries.
pub fn build_store_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, String> {
    if entries.len() > u16::MAX as usize {
        return Err("Too many entries for ZIP archive".to_string());
    }
    let mut out = Vec::new();
    let mut cd = Vec::new();

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        if name_bytes.len() > u16::MAX as usize {
            return Err(format!("ZIP entry name too long: {name}"));
        }
        let data_len = u32::try_from(data.len()).map_err(|_| "ZIP entry exceeds 4 GiB")?;
        let local_offset = u32::try_from(out.len()).map_err(|_| "ZIP archive exceeds 4 GiB")?;
        let crc = crc32_ieee(data);

        // Local file header (30 bytes + name)
        out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        out.extend_from_slice(&20_u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0x0800_u16.to_le_bytes()); // UTF-8 filename flag
        out.extend_from_slice(&0_u16.to_le_bytes()); // compression method: STORE
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory file header (46 bytes + name)
        cd.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        cd.extend_from_slice(&20_u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20_u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0x0800_u16.to_le_bytes()); // UTF-8 flag
        cd.extend_from_slice(&0_u16.to_le_bytes()); // STORE
        cd.extend_from_slice(&0_u16.to_le_bytes()); // mod time
        cd.extend_from_slice(&0_u16.to_le_bytes()); // mod date
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&data_len.to_le_bytes());
        cd.extend_from_slice(&data_len.to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0_u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0_u16.to_le_bytes()); // disk number start
        cd.extend_from_slice(&0_u16.to_le_bytes()); // internal attrs
        cd.extend_from_slice(&0_u32.to_le_bytes()); // external attrs
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| "ZIP central directory exceeds 4 GiB")?;
    let cd_size = u32::try_from(cd.len()).map_err(|_| "ZIP central directory too large")?;
    out.extend_from_slice(&cd);

    // End of central directory record (22 bytes)
    let count = entries.len() as u16;
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0_u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // comment len

    Ok(out)
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice = buf
        .get(off..off + 2)
        .ok_or_else(|| "Truncated ZIP archive".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let slice = buf
        .get(off..off + 4)
        .ok_or_else(|| "Truncated ZIP archive".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parse an uncompressed (STORE) PKZIP archive and verify every entry's CRC-32.
pub fn parse_store_zip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if bytes.len() < 22 {
        return Err("Invalid ZIP file (too small)".to_string());
    }
    if bytes.len() > MAX_BACKUP_ZIP_BYTES {
        return Err("Backup ZIP exceeds 32 MB limit".to_string());
    }

    // Search backwards for End of Central Directory signature `0x06054b50`
    let min_eocd = bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for pos in (min_eocd..=bytes.len() - 22).rev() {
        if read_u32_le(bytes, pos)? == 0x0605_4b50 {
            let comment_len = read_u16_le(bytes, pos + 20)? as usize;
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "Invalid ZIP file (missing EOCD header)".to_string())?;
    let total_entries = read_u16_le(bytes, eocd + 10)? as usize;
    if total_entries > MAX_BACKUP_ENTRIES {
        return Err(format!("Backup ZIP has too many entries ({total_entries})"));
    }
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd + 16)? as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| "ZIP central directory overflow".to_string())?;
    if cd_end > eocd {
        return Err("Corrupt ZIP central directory bounds".to_string());
    }

    let mut pos = cd_offset;
    let mut entries = Vec::with_capacity(total_entries);
    for _ in 0..total_entries {
        if pos + 46 > cd_end || read_u32_le(bytes, pos)? != 0x0201_4b50 {
            return Err("Corrupt ZIP central directory entry".to_string());
        }
        let method = read_u16_le(bytes, pos + 10)?;
        let expected_crc = read_u32_le(bytes, pos + 16)?;
        let comp_size = read_u32_le(bytes, pos + 20)? as usize;
        let uncomp_size = read_u32_le(bytes, pos + 24)? as usize;
        let name_len = read_u16_le(bytes, pos + 28)? as usize;
        let extra_len = read_u16_le(bytes, pos + 30)? as usize;
        let comment_len = read_u16_le(bytes, pos + 32)? as usize;
        let local_off = read_u32_le(bytes, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end + extra_len + comment_len > cd_end {
            return Err("Corrupt ZIP entry name length".to_string());
        }
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| "ZIP entry name is not valid UTF-8".to_string())?
            .to_string();
        pos = name_end + extra_len + comment_len;

        if name.ends_with('/') {
            continue; // skip directory placeholder entries
        }
        if method != 0 {
            return Err(format!(
                "Unsupported ZIP compression method ({method}) for '{name}' — export backups directly from Obsidian-7"
            ));
        }
        if comp_size != uncomp_size {
            return Err(format!("Corrupt STORE ZIP size mismatch for '{name}'"));
        }

        // Validate local file header
        if local_off + 30 > cd_offset || read_u32_le(bytes, local_off)? != 0x0403_4b50 {
            return Err(format!("Corrupt ZIP local header for '{name}'"));
        }
        let lh_name_len = read_u16_le(bytes, local_off + 26)? as usize;
        let lh_extra_len = read_u16_le(bytes, local_off + 28)? as usize;
        let data_start = local_off
            .checked_add(30)
            .and_then(|v| v.checked_add(lh_name_len))
            .and_then(|v| v.checked_add(lh_extra_len))
            .ok_or_else(|| "ZIP local header overflow".to_string())?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "ZIP payload overflow".to_string())?;
        if data_end > cd_offset {
            return Err(format!("Truncated ZIP payload for '{name}'"));
        }
        let payload = &bytes[data_start..data_end];
        if crc32_ieee(payload) != expected_crc {
            return Err(format!("CRC-32 checksum mismatch for '{name}'"));
        }
        entries.push((name, payload.to_vec()));
    }

    Ok(entries)
}

fn is_safe_ir_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.starts_with('.')
        && name.to_ascii_lowercase().ends_with(".wav")
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating dir: {e}"))?;
    }
    let tmp = path.with_extension("tmp.restore");
    fs::write(&tmp, bytes).map_err(|e| format!("Failed writing temp file: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed committing restored file: {e}")
    })
}

fn relink_ir_path(slot: &mut Option<String>, ir_map: &HashMap<String, PathBuf>) {
    let Some(existing) = slot.as_ref() else {
        return;
    };
    let fname = Path::new(existing)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string());
    if let Some(name) = fname
        && let Some(local_path) = ir_map.get(&name)
    {
        *slot = Some(local_path.to_string_lossy().into_owned());
    }
}

/// Export the live rig configuration (`last_state.json`, `presets.json`, `setlist.json`,
/// `midi_map.json`, and all custom `.wav` IRs under `config_dir/irs/`) as a `.zip` archive.
pub fn export_rig_backup_zip(shared: &RackShared) -> Result<Vec<u8>, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "format": "obsidian-7-rig-backup",
        "version": 1,
        "app_version": env!("CARGO_PKG_VERSION"),
        "created_unix": now,
    }))
    .map_err(|e| format!("Manifest encode error: {e}"))?;

    let last_state = {
        let p = shared
            .params
            .read()
            .map_err(|_| "Params lock poisoned".to_string())?;
        serde_json::to_vec_pretty(&*p).map_err(|e| format!("State encode error: {e}"))?
    };

    let presets = {
        let m = shared
            .presets
            .read()
            .map_err(|_| "Presets lock poisoned".to_string())?;
        serde_json::to_vec_pretty(&*m).map_err(|e| format!("Presets encode error: {e}"))?
    };

    let setlist = {
        let s = shared
            .setlist
            .read()
            .map_err(|_| "Setlist lock poisoned".to_string())?;
        serde_json::to_vec_pretty(&*s).map_err(|e| format!("Setlist encode error: {e}"))?
    };

    let midi_map = {
        let mm = shared
            .midi_map
            .read()
            .map_err(|_| "MIDI map lock poisoned".to_string())?;
        serde_json::to_vec_pretty(&*mm).map_err(|e| format!("MIDI map encode error: {e}"))?
    };

    let mut owned_entries: Vec<(String, Vec<u8>)> = vec![
        ("manifest.json".to_string(), manifest),
        ("last_state.json".to_string(), last_state),
        ("presets.json".to_string(), presets),
        ("setlist.json".to_string(), setlist),
        ("midi_map.json".to_string(), midi_map),
    ];

    let ir_dir = shared.config_dir.join("irs");
    if let Ok(read_dir) = fs::read_dir(&ir_dir) {
        let mut ir_paths: Vec<PathBuf> = read_dir
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.is_file())
            .collect();
        ir_paths.sort();
        let mut total_bytes: usize = owned_entries.iter().map(|(_, b)| b.len()).sum();
        for path in ir_paths {
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_safe_ir_filename(fname) {
                continue;
            }
            if let Ok(bytes) = fs::read(&path) {
                if bytes.len() > MAX_IR_FILE_BYTES as usize {
                    continue;
                }
                if total_bytes.saturating_add(bytes.len()) > MAX_BACKUP_ZIP_BYTES {
                    break;
                }
                total_bytes += bytes.len();
                owned_entries.push((format!("irs/{fname}"), bytes));
            }
        }
    }

    let refs: Vec<(&str, &[u8])> = owned_entries
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    build_store_zip(&refs)
}

/// Validate and restore a `.zip` rig backup into `shared.config_dir`, relinking custom IR paths
/// cleanly and reloading live rig state + WebSocket clients.
pub fn import_rig_backup_zip(
    shared: &RackShared,
    zip_bytes: &[u8],
) -> Result<BackupImportSummary, String> {
    if shared.telemetry.readonly_fs.load(Ordering::Relaxed) {
        return Err(
            "Read-Only Gig Mode is active — disable it before restoring a backup".to_string(),
        );
    }

    let entries = parse_store_zip(zip_bytes)?;
    if entries.is_empty() {
        return Err("Backup ZIP archive is empty".to_string());
    }

    let mut parsed_state: Option<RackParams> = None;
    let mut parsed_presets: Option<BTreeMap<String, RackParams>> = None;
    let mut parsed_setlist: Option<SetlistState> = None;
    let mut parsed_midi: Option<MidiMap> = None;
    let mut ir_files: Vec<(String, Vec<u8>)> = Vec::new();

    for (raw_name, data) in entries {
        if raw_name.contains("..") || raw_name.starts_with('/') || raw_name.contains('\\') {
            return Err(format!("Rejected unsafe path in backup ZIP: '{raw_name}'"));
        }
        match raw_name.as_str() {
            "manifest.json" => {
                let _: serde_json::Value = serde_json::from_slice(&data)
                    .map_err(|e| format!("Invalid manifest.json: {e}"))?;
            }
            "last_state.json" => {
                let mut st: RackParams = serde_json::from_slice(&data)
                    .map_err(|e| format!("Invalid last_state.json: {e}"))?;
                st.clamp_all();
                parsed_state = Some(st);
            }
            "presets.json" => {
                let mut map: BTreeMap<String, RackParams> = serde_json::from_slice(&data)
                    .map_err(|e| format!("Invalid presets.json: {e}"))?;
                for p in map.values_mut() {
                    p.clamp_all();
                }
                parsed_presets = Some(map);
            }
            "setlist.json" => {
                let mut sl: SetlistState = serde_json::from_slice(&data)
                    .map_err(|e| format!("Invalid setlist.json: {e}"))?;
                sl.sanitize();
                parsed_setlist = Some(sl);
            }
            "midi_map.json" => {
                let mm: MidiMap = serde_json::from_slice(&data)
                    .map_err(|e| format!("Invalid midi_map.json: {e}"))?;
                parsed_midi = Some(mm);
            }
            other if other.starts_with("irs/") => {
                let fname = &other[4..];
                if !is_safe_ir_filename(fname) {
                    return Err(format!("Rejected unsafe IR filename: '{other}'"));
                }
                if data.len() > MAX_IR_FILE_BYTES as usize {
                    return Err(format!("IR '{fname}' exceeds size limit"));
                }
                // Validate WAV header before accepting
                let reader = hound::WavReader::new(Cursor::new(&data))
                    .map_err(|e| format!("Invalid WAV IR '{fname}': {e}"))?;
                if reader.len() == 0 {
                    return Err(format!("WAV IR '{fname}' has zero samples"));
                }
                ir_files.push((fname.to_string(), data));
            }
            other => {
                return Err(format!("Unexpected file in backup ZIP: '{other}'"));
            }
        }
    }

    if parsed_state.is_none()
        && parsed_presets.is_none()
        && parsed_setlist.is_none()
        && parsed_midi.is_none()
        && ir_files.is_empty()
    {
        return Err("Backup ZIP contains no recognizable Obsidian-7 rig files".to_string());
    }

    // 1. Write custom IRs first and build filename -> target path map for cross-machine relinking
    let ir_dir = shared.config_dir.join("irs");
    let mut ir_map: HashMap<String, PathBuf> = HashMap::new();
    if !ir_files.is_empty() {
        fs::create_dir_all(&ir_dir).map_err(|e| format!("Failed creating IR dir: {e}"))?;
        for (fname, bytes) in &ir_files {
            let dest = ir_dir.join(fname);
            write_atomic_bytes(&dest, bytes)?;
            ir_map.insert(fname.clone(), dest);
        }
    }

    // 2. Relink IR paths and write JSON state files atomically
    let mut presets_count = 0usize;
    let mut songs_count = 0usize;
    let restored_last_state = parsed_state.is_some();
    let restored_midi_map = parsed_midi.is_some();

    if let Some(mut st) = parsed_state {
        relink_ir_path(&mut st.custom_ir_path, &ir_map);
        relink_ir_path(&mut st.custom_ir_b_path, &ir_map);
        let json = serde_json::to_vec_pretty(&st).map_err(|e| format!("State encode error: {e}"))?;
        write_atomic_bytes(&shared.last_state_path, &json)?;
    }
    if let Some(mut map) = parsed_presets {
        presets_count = map.len();
        for p in map.values_mut() {
            relink_ir_path(&mut p.custom_ir_path, &ir_map);
            relink_ir_path(&mut p.custom_ir_b_path, &ir_map);
        }
        let json =
            serde_json::to_vec_pretty(&map).map_err(|e| format!("Presets encode error: {e}"))?;
        write_atomic_bytes(&shared.presets_path, &json)?;
    }
    if let Some(mut sl) = parsed_setlist {
        songs_count = sl.songs.len();
        for song in &mut sl.songs {
            for scene in &mut song.scenes {
                relink_ir_path(&mut scene.params.custom_ir_path, &ir_map);
                relink_ir_path(&mut scene.params.custom_ir_b_path, &ir_map);
            }
        }
        let json =
            serde_json::to_vec_pretty(&sl).map_err(|e| format!("Setlist encode error: {e}"))?;
        write_atomic_bytes(&shared.setlist_path, &json)?;
    }
    if let Some(mm) = parsed_midi {
        mm.save_atomic(&shared.midi_map_path)?;
    }

    // 3. Hot-reload all restored data into live RackShared & broadcast to PWA clients
    shared.reload_from_backup_disk();

    Ok(BackupImportSummary {
        ok: true,
        presets_count,
        songs_count,
        irs_count: ir_files.len(),
        restored_last_state,
        restored_midi_map,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_wav_bytes() -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        {
            let mut w = hound::WavWriter::new(&mut cursor, spec).unwrap();
            w.write_sample(0.8_f32).unwrap();
            for _ in 0..63 {
                w.write_sample(0.0_f32).unwrap();
            }
            w.finalize().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn rig_backup_zip_roundtrip_relinks_custom_ir_across_directories() {
        let src_dir = std::env::temp_dir().join("obsidian7_backup_src");
        let dst_dir = std::env::temp_dir().join("obsidian7_backup_dst");
        let _ = fs::remove_dir_all(&src_dir);
        let _ = fs::remove_dir_all(&dst_dir);

        let (src, _rx1, _tx1) = RackShared::new_in_dir(src_dir.clone());
        let ir_path = src_dir.join("irs").join("mesa_v30_test.wav");
        fs::create_dir_all(ir_path.parent().unwrap()).unwrap();
        fs::write(&ir_path, tiny_wav_bytes()).unwrap();
        {
            let mut p = src.params.write().unwrap();
            p.input_db = 4.5;
            p.gain = 0.77;
            p.custom_ir_path = Some(ir_path.to_string_lossy().into_owned());
            p.active_ir_name = "mesa_v30_test".to_string();
        }
        src.save_user_preset("Live Crunch").unwrap();

        let zip_bytes = export_rig_backup_zip(&src).unwrap();
        assert!(zip_bytes.starts_with(b"PK\x03\x04"));

        let (dst, _rx2, _tx2) = RackShared::new_in_dir(dst_dir.clone());
        let summary = import_rig_backup_zip(&dst, &zip_bytes).unwrap();
        assert!(summary.ok);
        assert!(summary.presets_count >= 1);
        assert_eq!(summary.irs_count, 1);
        assert!(summary.restored_last_state);
        assert!(summary.restored_midi_map);

        let p = dst.params.read().unwrap();
        assert!((p.input_db - 4.5).abs() < 1e-5);
        assert!((p.gain - 0.77).abs() < 1e-5);
        let relinked = p.custom_ir_path.as_deref().unwrap();
        assert!(relinked.starts_with(dst_dir.to_string_lossy().as_ref()));
        assert!(Path::new(relinked).exists());
        assert!(dst.presets.read().unwrap().contains_key("Live Crunch"));

        let _ = fs::remove_dir_all(&src_dir);
        let _ = fs::remove_dir_all(&dst_dir);
    }

    #[test]
    fn backup_import_rejects_zip_slip_and_bad_crc() {
        let dir = std::env::temp_dir().join("obsidian7_backup_reject");
        let _ = fs::remove_dir_all(&dir);
        let (shared, _rx, _tx) = RackShared::new_in_dir(dir.clone());

        let evil = build_store_zip(&[("../evil.json", b"{}")]).unwrap();
        assert!(import_rig_backup_zip(&shared, &evil).is_err());

        let mut valid = build_store_zip(&[("manifest.json", b"{\"version\":1}")]).unwrap();
        // Corrupt a payload byte after local header (30 + 13 = 43)
        valid[44] ^= 0xFF;
        assert!(import_rig_backup_zip(&shared, &valid).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
