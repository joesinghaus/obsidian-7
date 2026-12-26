//! Embedded Axum HTTP + WebSocket server serving the offline-ready Android PWA
//! and handling real-time parameter updates, presets, and `.wav` cab IR uploads.

use crate::dsp::cab::BuiltinCab;
use crate::rack::setlist::SetlistState;
use crate::rack::state::{RackParams, RackShared, ServerEvent};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Multipart, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

const INDEX_HTML: &str = include_str!("pwa/index.html");

const MANIFEST_JSON: &str = r##"{
  "name": "Obsidian-7 Rack",
  "short_name": "Obsidian-7",
  "description": "7-String Metal Amplifier & Live IEM Rack Controller",
  "start_url": "/",
  "display": "standalone",
  "orientation": "portrait-primary",
  "background_color": "#0f1116",
  "theme_color": "#0f1116",
  "icons": [
    {
      "src": "/icon.svg",
      "sizes": "any",
      "type": "image/svg+xml",
      "purpose": "any maskable"
    }
  ]
}"##;

const SERVICE_WORKER_JS: &str = r#"
const CACHE = 'obsidian7-pwa-v1';
const ASSETS = ['/', '/manifest.json', '/icon.svg'];
self.addEventListener('install', e => {
  e.waitUntil(caches.open(CACHE).then(c => c.addAll(ASSETS)).then(() => self.skipWaiting()));
});
self.addEventListener('activate', e => {
  e.waitUntil(self.clients.claim());
});
self.addEventListener('fetch', e => {
  if (e.request.method !== 'GET' || e.request.url.includes('/api/') || e.request.url.includes('/ws')) return;
  e.respondWith(fetch(e.request).catch(() => caches.match(e.request)));
});
"#;

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 192 192">
  <rect width="192" height="192" rx="38" fill="#0f1116"/>
  <rect x="10" y="10" width="172" height="172" rx="30" fill="#171a22" stroke="#e63946" stroke-width="6"/>
  <text x="96" y="114" text-anchor="middle" font-family="system-ui,sans-serif" font-size="76" font-weight="900" fill="#f1f5f9">O7</text>
  <rect x="44" y="138" width="104" height="8" rx="4" fill="#e63946"/>
</svg>"##;

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum ClientCommand {
    /// Merge a partial JSON object of parameter updates into `RackParams`.
    Patch { values: serde_json::Value },
    SelectChannel { channel: String },
    SelectCab { cab: String },
    MarkEqPreset { preset: String },
    SavePreset { name: String },
    LoadPreset { name: String },
    LoadFactoryPreset { id: String },
    DeletePreset { name: String },
    ResetPeakHold,
    // Song Mode, Setlist & Live Tap Tempo
    SelectSongScene { song_idx: usize, scene_idx: usize },
    StepSong { delta: isize },
    TapTempo,
    SetSongMode {
        enabled: Option<bool>,
        midi_pc_mode: Option<String>,
    },
    CaptureScene {
        song_idx: usize,
        scene_idx: usize,
        name: Option<String>,
    },
    AddSong {
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: String,
        drop_semitones: i32,
    },
    UpdateSongMeta {
        song_idx: usize,
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: String,
        drop_semitones: i32,
        scene_names: Option<[String; 4]>,
    },
    MoveSong { from_idx: usize, to_idx: usize },
    DeleteSong { song_idx: usize },
}

pub fn build_router(shared: Arc<RackShared>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route("/manifest.json", get(serve_manifest))
        .route("/sw.js", get(serve_sw))
        .route("/icon.svg", get(serve_icon))
        .route("/api/state", get(api_get_state))
        .route("/api/preset/export", get(api_export_preset))
        .route("/api/preset/import", post(api_import_preset))
        .route("/api/setlist/export", get(api_export_setlist))
        .route("/api/setlist/import", post(api_import_setlist))
        .route("/api/ir", post(api_upload_ir))
        .route("/api/radio/status", get(api_radio_status))
        .route("/api/radio/silence", post(api_radio_silence))
        .route("/api/radio/enable", post(api_radio_enable))
        .route("/api/capture", post(api_capture_audio))
        .route("/ws", get(ws_upgrade))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024)) // Up to 8 MB .wav IR upload
        .with_state(shared)
}

async fn serve_manifest() -> Response {
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        MANIFEST_JSON,
    )
        .into_response()
}

async fn serve_sw() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript")],
        SERVICE_WORKER_JS,
    )
        .into_response()
}

async fn serve_icon() -> Response {
    ([(header::CONTENT_TYPE, "image/svg+xml")], ICON_SVG).into_response()
}

async fn api_get_state(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    let params = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    let presets: Vec<String> = shared
        .presets
        .read()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let setlist = shared.setlist.read().map(|s| s.clone()).unwrap_or_default();
    let telemetry = shared.telemetry_snapshot();
    Json(serde_json::json!({
        "params": params,
        "presets": presets,
        "setlist": setlist,
        "telemetry": telemetry,
    }))
}

/// Export the current live rack tone as a portable `.json` preset directly loadable
/// in the Ableton VST3/CLAP plugin or another Obsidian-7 rack.
async fn api_export_preset(State(shared): State<Arc<RackShared>>) -> Response {
    let params = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    let ch = params.channel.clone();
    let disposition = format!("attachment; filename=\"Obsidian7_{ch}.json\"");
    let json = serde_json::to_string_pretty(&params).unwrap_or_else(|_| "{}".to_string());
    (
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        json,
    )
        .into_response()
}

/// Import a portable `.json` preset (exported from Ableton VST3/CLAP or another rack)
/// into the live rack while preserving local FOH/IEM output trims & room-thump routing.
async fn api_import_preset(
    State(shared): State<Arc<RackShared>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    while let Ok(Some(field)) = multipart.next_field().await {
        let fname = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "Imported_Preset.json".to_string());
        if let Ok(bytes) = field.bytes().await {
            let txt = match std::str::from_utf8(&bytes) {
                Ok(s) => s,
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "ok": false, "error": "Preset file is not valid UTF-8 JSON" })),
                    );
                }
            };
            let incoming_val: serde_json::Value = match serde_json::from_str(txt) {
                Ok(v) => v,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "ok": false, "error": format!("Invalid JSON preset: {e}") })),
                    );
                }
            };
            let preset_name = incoming_val
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    std::path::Path::new(&fname)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Imported Preset")
                        .to_string()
                });

            // Merge tone/FX fields into current RackParams while keeping rack-local FOH/IEM routing
            let mut merged = shared.params.read().map(|p| p.clone()).unwrap_or_default();
            let foh_trim = merged.foh_trim_db;
            let foh_thump = merged.foh_room_thump;
            let foh_mute = merged.foh_mute;
            let iem_trim = merged.iem_trim_db;
            let iem_thump = merged.iem_room_thump;
            let iem_mute = merged.iem_mute;
            let demo_loop = merged.demo_loop;

            if let Ok(mut parsed) = serde_json::from_value::<RackParams>(incoming_val.clone()) {
                // Only preserve rack routing if the imported JSON came from the VST (didn't specify FOH/IEM)
                let obj = incoming_val.as_object();
                if obj.and_then(|o| o.get("foh_trim_db")).is_none() {
                    parsed.foh_trim_db = foh_trim;
                    parsed.foh_room_thump = foh_thump;
                    parsed.foh_mute = foh_mute;
                    parsed.iem_trim_db = iem_trim;
                    parsed.iem_room_thump = iem_thump;
                    parsed.iem_mute = iem_mute;
                    parsed.demo_loop = demo_loop;
                }
                parsed.clamp_all();
                merged = parsed;
            } else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "ok": false, "error": "JSON did not match Obsidian-7 preset fields" })),
                );
            }

            // Hot-swap cab IR (custom WAV if present locally on rack, otherwise built-in cab)
            let custom_ok = merged
                .custom_ir_path
                .as_ref()
                .map(|p| std::path::Path::new(p).is_file())
                .unwrap_or(false);
            if !custom_ok {
                merged.custom_ir_path = None;
                merged.active_ir_name = merged.builtin_cab_enum().name().to_string();
            }

            if let Ok(mut guard) = shared.params.write() {
                *guard = merged.clone();
            }
            if custom_ok {
                if let Some(p) = merged.custom_ir_path.as_deref() {
                    if let Ok(bytes) = std::fs::read(p) {
                        let _ = shared.load_custom_ir_bytes(p, &bytes);
                    }
                }
            } else {
                shared.load_builtin_cab(merged.builtin_cab_enum());
            }

            let _ = shared.save_user_preset(&preset_name);
            shared.save_last_state();
            shared.broadcast_state();
            shared.broadcast_notice("ok", format!("Imported preset: {preset_name}"));
            return (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "name": preset_name })),
            );
        }
    }
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "ok": false, "error": "No .json preset file received" })),
    )
}

async fn api_export_setlist(State(shared): State<Arc<RackShared>>) -> Response {
    let sl = shared.setlist.read().map(|s| s.clone()).unwrap_or_default();
    let json = serde_json::to_string_pretty(&sl).unwrap_or_else(|_| "{}".to_string());
    (
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"Obsidian7_Setlist.json\"",
            ),
        ],
        json,
    )
        .into_response()
}

async fn api_import_setlist(
    State(shared): State<Arc<RackShared>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    while let Ok(Some(field)) = multipart.next_field().await {
        if let Ok(bytes) = field.bytes().await {
            let txt = match std::str::from_utf8(&bytes) {
                Ok(s) => s,
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "ok": false, "error": "Setlist file is not valid UTF-8" })),
                    );
                }
            };
            match serde_json::from_str::<SetlistState>(txt) {
                Ok(sl) => {
                    let count = sl.songs.len();
                    match shared.replace_setlist(sl) {
                        Ok(()) => {
                            shared.broadcast_notice("ok", format!("Imported setlist ({count} songs)"));
                            return (
                                StatusCode::OK,
                                Json(serde_json::json!({ "ok": true, "songs": count })),
                            );
                        }
                        Err(e) => {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(serde_json::json!({ "ok": false, "error": e })),
                            );
                        }
                    }
                }
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "ok": false, "error": format!("Invalid setlist JSON: {e}") })),
                    );
                }
            }
        }
    }
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "ok": false, "error": "No setlist .json file received" })),
    )
}

async fn api_upload_ir(
    State(shared): State<Arc<RackShared>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    while let Ok(Some(field)) = multipart.next_field().await {
        let fname = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "custom.wav".to_string());
        if let Ok(bytes) = field.bytes().await {
            match shared.load_custom_ir_bytes(&fname, &bytes) {
                Ok(label) => {
                    shared.broadcast_notice("ok", format!("Loaded custom IR: {label}"));
                    return (
                        StatusCode::OK,
                        Json(serde_json::json!({ "ok": true, "name": label })),
                    );
                }
                Err(err) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "ok": false, "error": err })),
                    );
                }
            }
        }
    }
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "ok": false, "error": "No .wav file received" })),
    )
}

async fn api_capture_audio(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    use std::sync::atomic::Ordering;
    let sr = shared
        .telemetry
        .sample_rate
        .load(Ordering::Relaxed)
        .max(8000.0)
        .round() as u32;
    let target_frames = (sr as usize) * 10; // 10 seconds lossless capture

    if let Ok(mut buf) = shared.capture_buf.lock() {
        buf.clear();
        buf.reserve_exact(target_frames);
    }
    shared
        .capture_remaining
        .store(target_frames, Ordering::Release);

    // Wait up to 13 seconds for audio thread to fill the capture buffer
    for _ in 0..260 {
        if shared.capture_remaining.load(Ordering::Acquire) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    shared.capture_remaining.store(0, Ordering::Release);

    let frames: Vec<[f32; 3]> = shared
        .capture_buf
        .lock()
        .map(|mut b| std::mem::take(&mut *b))
        .unwrap_or_default();

    let di_path = "/tmp/obsidian_capture_di.wav";
    let out_path = "/tmp/obsidian_capture_out.wav";
    let scale = 8_388_607.0_f32;

    let di_spec = hound::WavSpec {
        channels: 1,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let out_spec = hound::WavSpec {
        channels: 2,
        sample_rate: sr,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };

    let write_res = (|| -> Result<(), String> {
        let mut w_di = hound::WavWriter::create(di_path, di_spec).map_err(|e| e.to_string())?;
        let mut w_out = hound::WavWriter::create(out_path, out_spec).map_err(|e| e.to_string())?;
        for &[di, ol, or_] in &frames {
            w_di.write_sample((di.clamp(-1.0, 1.0) * scale).round() as i32)
                .map_err(|e| e.to_string())?;
            w_out
                .write_sample((ol.clamp(-1.0, 1.0) * scale).round() as i32)
                .map_err(|e| e.to_string())?;
            w_out
                .write_sample((or_.clamp(-1.0, 1.0) * scale).round() as i32)
                .map_err(|e| e.to_string())?;
        }
        w_di.finalize().map_err(|e| e.to_string())?;
        w_out.finalize().map_err(|e| e.to_string())?;
        Ok(())
    })();

    match write_res {
        Ok(()) => Json(serde_json::json!({
            "ok": true,
            "sample_rate": sr,
            "frames": frames.len(),
            "duration_s": frames.len() as f32 / sr as f32,
            "di_wav": di_path,
            "out_wav": out_path,
        })),
        Err(e) => Json(serde_json::json!({ "ok": false, "error": e })),
    }
}

async fn api_radio_status() -> impl IntoResponse {
    let platform = std::env::consts::OS;
    let is_linux = cfg!(target_os = "linux");
    Json(serde_json::json!({
        "platform": platform,
        "hardware_rf_control": is_linux,
        "policy": "5 GHz UNII-1 Ch 36 (5.18 GHz) @ 4 dBm — clear of Shure GLX-D+ 2.4/5.8 GHz",
        "wired_fallback": "Ethernet (obsidian-rack.local) or USB-C gadget (usb0)"
    }))
}

/// Show Mode / Radio Silence: turns off the Raspberry Pi Wi-Fi radio (`rfkill block wifi`)
/// after soundcheck so zero 2.4/5 GHz RF is emitted during the live show.
/// Audio, FCB1010 MIDI, and wired Ethernet/USB-C control stay active; reboot re-enables Wi-Fi.
async fn api_radio_silence(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    shared.broadcast_notice(
        "ok",
        "SHOW MODE active — Pi Wi-Fi silencing (FCB1010 & wired control stay active)",
    );

    #[cfg(target_os = "linux")]
    {
        // Delay 450 ms so the HTTP response & WebSocket toast reach Android before wlan0 drops
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(450)).await;
            let _ = std::process::Command::new("sudo")
                .args(["-n", "rfkill", "block", "wifi"])
                .status();
            let _ = std::process::Command::new("sudo")
                .args(["-n", "nmcli", "radio", "wifi", "off"])
                .status();
        });
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "simulated": false,
                "message": "Pi Wi-Fi radio shutting down for Show Mode. Reboot rack or use wired Eth/USB-C to re-enable."
            })),
        );
    }

    #[cfg(not(target_os = "linux"))]
    {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "simulated": true,
                "message": "Show Mode simulated on macOS (on Raspberry Pi 5 this runs `rfkill block wifi`)."
            })),
        )
    }
}

/// Re-enable Pi Wi-Fi radio (accessible over wired Ethernet or USB-C gadget fallback).
async fn api_radio_enable(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("sudo")
            .args(["-n", "rfkill", "unblock", "wifi"])
            .status();
        let _ = std::process::Command::new("sudo")
            .args(["-n", "nmcli", "radio", "wifi", "on"])
            .status();
    }
    shared.broadcast_notice("ok", "Wi-Fi radio re-enabled (UNII-1 Ch 36 @ 4 dBm)");
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "message": "Wi-Fi radio enabled" })),
    )
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(shared): State<Arc<RackShared>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, shared))
}

async fn handle_ws(mut socket: WebSocket, shared: Arc<RackShared>) {
    // 1. Send immediate initial state snapshot
    let init_params = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    let init_presets: Vec<String> = shared
        .presets
        .read()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let init_setlist = shared.setlist.read().map(|s| s.clone()).unwrap_or_default();
    if let Ok(txt) = serde_json::to_string(&ServerEvent::State {
        params: init_params,
        presets: init_presets,
        setlist: init_setlist,
    }) {
        if socket.send(Message::Text(txt.into())).await.is_err() {
            return;
        }
    }

    let mut rx = shared.ws_tx.subscribe();
    let mut ticker = tokio::time::interval(Duration::from_millis(45)); // ~22 Hz smooth meters

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let snap = shared.telemetry_snapshot();
                if let Ok(txt) = serde_json::to_string(&ServerEvent::Telemetry(snap)) {
                    if socket.send(Message::Text(txt.into())).await.is_err() {
                        break;
                    }
                }
            }
            Ok(broadcast_msg) = rx.recv() => {
                if socket.send(Message::Text(broadcast_msg.into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(txt))) => {
                        if let Ok(cmd) = serde_json::from_str::<ClientCommand>(&txt) {
                            apply_client_command(&shared, cmd);
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

fn apply_client_command(shared: &RackShared, cmd: ClientCommand) {
    match cmd {
        ClientCommand::Patch { values } => {
            if let Ok(mut guard) = shared.params.write() {
                if let Ok(mut current_val) = serde_json::to_value(&*guard) {
                    if let (Some(dst), Some(src)) =
                        (current_val.as_object_mut(), values.as_object())
                    {
                        for (k, v) in src {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                    if let Ok(mut updated) = serde_json::from_value::<RackParams>(current_val) {
                        updated.clamp_all();
                        *guard = updated;
                    }
                }
            }
            shared.save_last_state();
            shared.broadcast_state();
        }
        ClientCommand::SelectChannel { channel } => {
            let cab_swap = shared
                .params
                .write()
                .ok()
                .and_then(|mut p| p.apply_channel_defaults(&channel));
            if let Some(cab) = cab_swap {
                shared.load_builtin_cab(cab);
            }
            shared.save_last_state();
            shared.broadcast_state();
        }
        ClientCommand::SelectCab { cab } => {
            let builtin = match cab.as_str() {
                "shadow_dark" => BuiltinCab::ShadowDark,
                "glass_open" => BuiltinCab::GlassOpen,
                "greenback_4x12" => BuiltinCab::GreenbackVintage,
                "acoustic_dread" => BuiltinCab::AcousticDread,
                _ => BuiltinCab::ObsidianV30,
            };
            if let Ok(mut p) = shared.params.write() {
                p.builtin_cab = cab;
                p.active_ir_name = builtin.name().to_string();
                p.custom_ir_path = None;
            }
            shared.load_builtin_cab(builtin);
            shared.save_last_state();
            shared.broadcast_state();
        }
        ClientCommand::MarkEqPreset { preset } => {
            if let Ok(mut p) = shared.params.write() {
                p.apply_mark_eq_preset(&preset);
            }
            shared.save_last_state();
            shared.broadcast_state();
        }
        ClientCommand::SavePreset { name } => match shared.save_user_preset(&name) {
            Ok(()) => shared.broadcast_notice("ok", format!("Saved preset '{name}'")),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::LoadPreset { name } => match shared.load_user_preset(&name) {
            Ok(()) => shared.broadcast_notice("ok", format!("Loaded '{name}'")),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::LoadFactoryPreset { id } => match shared.load_factory_preset(&id) {
            Ok(label) => shared.broadcast_notice("ok", format!("Factory: {label}")),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::DeletePreset { name } => match shared.delete_user_preset(&name) {
            Ok(()) => shared.broadcast_notice("ok", format!("Deleted '{name}'")),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::ResetPeakHold => {
            shared
                .telemetry
                .in_peak_hold
                .store(0.0, std::sync::atomic::Ordering::Relaxed);
        }
        ClientCommand::SelectSongScene { song_idx, scene_idx } => {
            let same_song = shared
                .setlist
                .read()
                .map(|sl| sl.active_song_idx == song_idx)
                .unwrap_or(false);
            match shared.recall_song_scene(song_idx, scene_idx, same_song) {
                Ok((song, scene)) => {
                    shared.broadcast_notice("ok", format!("{song} → {scene}"));
                }
                Err(e) => shared.broadcast_notice("err", e),
            }
        }
        ClientCommand::StepSong { delta } => match shared.step_song(delta) {
            Ok((song, scene)) => shared.broadcast_notice("ok", format!("{song} → {scene}")),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::TapTempo => {
            if let Some(bpm) = shared.trigger_tap_tempo() {
                shared.broadcast_notice("ok", format!("Tap Tempo: {bpm:.1} BPM"));
            }
        }
        ClientCommand::SetSongMode {
            enabled,
            midi_pc_mode,
        } => {
            shared.set_song_mode(enabled, midi_pc_mode);
        }
        ClientCommand::CaptureScene {
            song_idx,
            scene_idx,
            name,
        } => match shared.capture_current_to_scene(song_idx, scene_idx, name) {
            Ok(lbl) => shared.broadcast_notice("ok", format!("Saved tone to {lbl}")),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::AddSong {
            name,
            bpm,
            harm_key,
            harm_scale,
            drop_semitones,
        } => match shared.add_song(name.clone(), bpm, harm_key, harm_scale, drop_semitones) {
            Ok(idx) => shared.broadcast_notice("ok", format!("Added Song {:02}: {name}", idx + 1)),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::UpdateSongMeta {
            song_idx,
            name,
            bpm,
            harm_key,
            harm_scale,
            drop_semitones,
            scene_names,
        } => match shared.update_song_meta(
            song_idx,
            name,
            bpm,
            harm_key,
            harm_scale,
            drop_semitones,
            scene_names,
        ) {
            Ok(()) => shared.broadcast_notice("ok", "Updated song settings"),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::MoveSong { from_idx, to_idx } => {
            if let Err(e) = shared.move_song(from_idx, to_idx) {
                shared.broadcast_notice("err", e);
            }
        }
        ClientCommand::DeleteSong { song_idx } => match shared.delete_song(song_idx) {
            Ok(()) => shared.broadcast_notice("ok", "Removed song from setlist"),
            Err(e) => shared.broadcast_notice("err", e),
        },
    }
}
