//! Embedded Axum HTTP + WebSocket server serving the offline-ready Android PWA
//! and handling real-time parameter updates, presets, and `.wav` cab IR uploads.

use crate::dsp::cab::BuiltinCab;
use crate::midi_map::MidiMap;
use crate::rack::diagnostics::{
    OfflineRenderRequest, lin_to_dbfs, render_offline_reamp, write_and_analyze_4tap,
};
use crate::rack::fcb1010::{
    FcbLayout, build_obsidian_layout, list_midi_output_ports, send_sysex_to_midi_port,
};
use crate::rack::recorder::RecorderConfigUpdate;
use crate::rack::setlist::SetlistState;
use crate::rack::state::{MidiLearnTarget, RackParams, RackShared, ServerEvent};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const INDEX_HTML: &str = include_str!("pwa/index.html");
const STYLES_CSS: &str = include_str!("pwa/styles.css");
const HUD_CSS: &str = include_str!("pwa/hud.css");
const JS_APP: &str = include_str!("pwa/js/app.js");
const JS_STATE: &str = include_str!("pwa/js/state.js");
const JS_HUD: &str = include_str!("pwa/js/hud.js");
const JS_CONTROLS: &str = include_str!("pwa/js/controls.js");
const JS_SETLIST: &str = include_str!("pwa/js/setlist.js");
const JS_IO: &str = include_str!("pwa/js/io.js");
const ICON_192_PNG: &[u8] = include_bytes!("pwa/icon-192.png");
const ICON_512_PNG: &[u8] = include_bytes!("pwa/icon-512.png");
const ICON_512_MASKABLE_PNG: &[u8] = include_bytes!("pwa/icon-512-maskable.png");

const MANIFEST_JSON: &str = r##"{
  "id": "/",
  "name": "Obsidian-7 Rack",
  "short_name": "Obsidian-7",
  "description": "7-String Metal Amplifier & Live IEM Rack Controller",
  "start_url": "/",
  "scope": "/",
  "display": "standalone",
  "orientation": "any",
  "background_color": "#08080b",
  "theme_color": "#08080b",
  "icons": [
    {
      "src": "/icon-192.png",
      "sizes": "192x192",
      "type": "image/png",
      "purpose": "any"
    },
    {
      "src": "/icon-512.png",
      "sizes": "512x512",
      "type": "image/png",
      "purpose": "any"
    },
    {
      "src": "/icon-512-maskable.png",
      "sizes": "512x512",
      "type": "image/png",
      "purpose": "maskable"
    },
    {
      "src": "/icon.svg",
      "sizes": "any",
      "type": "image/svg+xml",
      "purpose": "any"
    }
  ]
}"##;

const SERVICE_WORKER_JS: &str = r#"
const CACHE = 'obsidian7-pwa-v17';
const ASSETS = [
  '/',
  '/styles.css',
  '/hud.css',
  '/js/app.js',
  '/js/state.js',
  '/js/hud.js',
  '/js/controls.js',
  '/js/setlist.js',
  '/js/io.js',
  '/manifest.json',
  '/icon.svg',
  '/icon-192.png',
  '/icon-512.png',
  '/icon-512-maskable.png'
];
self.addEventListener('install', e => {
  e.waitUntil(caches.open(CACHE).then(c => c.addAll(ASSETS)).then(() => self.skipWaiting()));
});
self.addEventListener('activate', e => {
  e.waitUntil(
    caches.keys()
      .then(keys => Promise.all(keys.filter(k => k !== CACHE).map(k => caches.delete(k))))
      .then(() => self.clients.claim())
  );
});
self.addEventListener('fetch', e => {
  if (e.request.method !== 'GET' || e.request.url.includes('/api/') || e.request.url.includes('/ws')) return;
  e.respondWith(fetch(e.request).catch(() => caches.match(e.request)));
});
"#;

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 192 192">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#17181f"/>
      <stop offset="100%" stop-color="#070709"/>
    </linearGradient>
    <linearGradient id="blade" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#ff3b4e"/>
      <stop offset="100%" stop-color="#9e0e1e"/>
    </linearGradient>
  </defs>
  <rect width="192" height="192" rx="28" fill="url(#bg)"/>
  <polygon points="96,14 170,56 170,136 96,178 22,136 22,56" fill="#0d0e12" stroke="#2c2e38" stroke-width="5"/>
  <polygon points="96,24 160,60 160,132 96,168 32,132 32,60" fill="none" stroke="url(#blade)" stroke-width="3.5"/>
  <polygon points="96,36 106,52 96,62 86,52" fill="#ff3b4e"/>
  <text x="96" y="122" text-anchor="middle" font-family="system-ui,-apple-system,sans-serif" font-size="68" font-weight="900" letter-spacing="2" fill="#f2f3f7">O7</text>
  <rect x="52" y="138" width="88" height="5" fill="url(#blade)"/>
</svg>"##;

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum ClientCommand {
    /// Merge a partial JSON object of parameter updates into `RackParams`.
    Patch { values: serde_json::Value },
    SelectChannel { channel: String },
    SelectCab { cab: String },
    SelectCabB { cab: String },
    MarkEqPreset { preset: String },
    SavePreset { name: String },
    LoadPreset { name: String },
    LoadFactoryPreset { id: String },
    ResetDefault,
    DeletePreset { name: String },
    ResetPeakHold,
    // Song Mode, Setlist & Live Tap Tempo
    SelectSongScene { song_idx: usize, scene_idx: usize },
    StepSong { delta: isize },
    TapTempo,
    SetSongMode {
        enabled: Option<bool>,
    },
    CaptureScene {
        song_idx: usize,
        scene_idx: usize,
        name: Option<String>,
    },
    AddScene {
        song_idx: usize,
        name: Option<String>,
    },
    DeleteScene {
        song_idx: usize,
        scene_idx: usize,
    },
    MoveScene {
        song_idx: usize,
        from_idx: usize,
        to_idx: usize,
    },
    AddSong {
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: String,
    },
    UpdateSongMeta {
        song_idx: usize,
        name: String,
        bpm: f32,
        harm_key: i32,
        harm_scale: String,
        scene_names: Option<Vec<String>>,
    },
    MoveSong { from_idx: usize, to_idx: usize },
    DeleteSong { song_idx: usize },
}

pub fn build_router(shared: Arc<RackShared>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route("/styles.css", get(serve_styles_css))
        .route("/hud.css", get(serve_hud_css))
        .route("/js/app.js", get(serve_js_app))
        .route("/js/state.js", get(serve_js_state))
        .route("/js/hud.js", get(serve_js_hud))
        .route("/js/controls.js", get(serve_js_controls))
        .route("/js/setlist.js", get(serve_js_setlist))
        .route("/js/io.js", get(serve_js_io))
        .route("/manifest.json", get(serve_manifest))
        .route("/sw.js", get(serve_sw))
        .route("/icon.svg", get(serve_icon))
        .route("/icon-192.png", get(serve_icon_192))
        .route("/icon-512.png", get(serve_icon_512))
        .route("/icon-512-maskable.png", get(serve_icon_512_maskable))
        .route("/api/state", get(api_get_state))
        .route("/api/diagnostics", get(api_diagnostics))
        .route("/api/patch", post(api_patch_params))
        .route("/api/reamp", post(api_toggle_reamp))
        .route("/api/render", post(api_offline_render))
        .route("/api/preset/export", get(api_export_preset))
        .route("/api/preset/import", post(api_import_preset))
        .route("/api/setlist/export", get(api_export_setlist))
        .route("/api/setlist/import", post(api_import_setlist))
        .route("/api/midi_map", get(api_get_midi_map).post(api_set_midi_map))
        .route("/api/midi_map/export", get(api_export_midi_map))
        .route("/api/midi_map/import", post(api_import_midi_map))
        .route("/api/midi_map/reset", post(api_reset_midi_map))
        .route("/api/midi_monitor", get(api_get_midi_monitor))
        .route("/api/midi_monitor/clear", post(api_clear_midi_monitor))
        .route("/api/midi_learn", post(api_set_midi_learn))
        .route("/api/fcb1010/ports", get(api_fcb1010_ports))
        .route("/api/fcb1010/sysex", get(api_fcb1010_sysex))
        .route("/api/fcb1010/flash", post(api_fcb1010_flash))
        .route("/api/ir", post(api_upload_ir))
        .route("/api/ir_b", post(api_upload_ir_b))
        .route("/api/radio/status", get(api_radio_status))
        .route("/api/radio/silence", post(api_radio_silence))
        .route("/api/radio/enable", post(api_radio_enable))
        .route("/api/capture", post(api_capture_audio))
        .route("/api/telemetry_log", get(api_get_telemetry_log).post(api_toggle_telemetry_log))
        .route("/api/recorder", get(api_get_recorder).post(api_set_recorder))
        .route("/api/recordings", get(api_list_recordings))
        .route(
            "/api/recordings/{name}",
            get(api_stream_recording).delete(api_delete_recording),
        )
        .route("/ws", get(ws_upgrade))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024)) // Up to 8 MB .wav IR upload
        .with_state(shared)
}

async fn serve_styles_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLES_CSS,
    )
        .into_response()
}

async fn serve_hud_css() -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], HUD_CSS).into_response()
}

fn js_response(src: &'static str) -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        src,
    )
        .into_response()
}

async fn serve_js_app() -> Response {
    js_response(JS_APP)
}

async fn serve_js_state() -> Response {
    js_response(JS_STATE)
}

async fn serve_js_hud() -> Response {
    js_response(JS_HUD)
}

async fn serve_js_controls() -> Response {
    js_response(JS_CONTROLS)
}

async fn serve_js_setlist() -> Response {
    js_response(JS_SETLIST)
}

async fn serve_js_io() -> Response {
    js_response(JS_IO)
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
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        ICON_SVG,
    )
        .into_response()
}

async fn serve_icon_192() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        ICON_192_PNG,
    )
        .into_response()
}

async fn serve_icon_512() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        ICON_512_PNG,
    )
        .into_response()
}

async fn serve_icon_512_maskable() -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        ICON_512_MASKABLE_PNG,
    )
        .into_response()
}

async fn api_get_state(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    let params = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    let presets: Vec<String> = shared
        .presets
        .read()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let setlist = shared.setlist.read().map(|s| s.clone()).unwrap_or_default();
    let midi_map = shared.get_midi_map();
    let telemetry = shared.telemetry_snapshot();
    Json(serde_json::json!({
        "params": params,
        "presets": presets,
        "setlist": setlist,
        "midi_map": midi_map,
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

            // Merge tone/FX fields into current RackParams while keeping rack-local FOH/IEM routing & click
            let mut merged = shared.params.read().map(|p| p.clone()).unwrap_or_default();
            let foh_trim = merged.foh_trim_db;
            let foh_thump = merged.foh_room_thump;
            let foh_mute = merged.foh_mute;
            let iem_trim = merged.iem_trim_db;
            let iem_thump = merged.iem_room_thump;
            let iem_mute = merged.iem_mute;
            let click_enabled = merged.click_enabled;
            let click_meter = merged.click_meter.clone();
            let click_level_db = merged.click_level_db;
            let demo_loop = merged.demo_loop;
            let mut preserved_bank = merged.channel_bank.clone();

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
                if obj.and_then(|o| o.get("click_enabled")).is_none() {
                    parsed.click_enabled = click_enabled;
                }
                if obj.and_then(|o| o.get("click_meter")).is_none() {
                    parsed.click_meter = click_meter;
                }
                if obj.and_then(|o| o.get("click_level_db")).is_none() {
                    parsed.click_level_db = click_level_db;
                }
                parsed.clamp_all();
                if obj.and_then(|o| o.get("channel_bank")).is_none() {
                    *preserved_bank.get_mut(&parsed.tone.channel) =
                        parsed.tone.capture_channel_strip();
                    parsed.channel_bank = preserved_bank;
                }
                merged = parsed;
            } else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "ok": false, "error": "JSON did not match Obsidian-7 preset fields" })),
                );
            }

            // Hot-swap cab IRs A & B (custom WAV if present locally on rack, otherwise built-in cab)
            let custom_ok = merged
                .custom_ir_path
                .as_ref()
                .map(|p| std::path::Path::new(p).is_file())
                .unwrap_or(false);
            if !custom_ok {
                merged.custom_ir_path = None;
                merged.active_ir_name = merged.builtin_cab_enum().name().to_string();
            }
            let custom_b_ok = merged
                .custom_ir_b_path
                .as_ref()
                .map(|p| std::path::Path::new(p).is_file())
                .unwrap_or(false);
            if !custom_b_ok {
                merged.custom_ir_b_path = None;
                merged.active_ir_b_name = merged.builtin_cab_b_enum().name().to_string();
            }

            if let Ok(mut guard) = shared.params.write() {
                *guard = merged.clone();
            }
            shared.recorder.set_channel_tag(&merged.channel);
            if custom_ok {
                if let Some(p) = merged.custom_ir_path.as_deref()
                    && let Ok(bytes) = std::fs::read(p)
                {
                    let _ = shared.load_custom_ir_bytes(p, &bytes);
                }
            } else {
                shared.load_builtin_cab(merged.builtin_cab_enum());
            }
            if custom_b_ok {
                if let Some(p) = merged.custom_ir_b_path.as_deref()
                    && let Ok(bytes) = std::fs::read(p)
                {
                    let _ = shared.load_custom_ir_b_bytes(p, &bytes);
                }
            } else {
                shared.load_builtin_cab_b(merged.builtin_cab_b_enum());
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

async fn api_get_midi_map(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    Json(shared.get_midi_map())
}

async fn api_export_midi_map(State(shared): State<Arc<RackShared>>) -> Response {
    let map = shared.get_midi_map();
    let json = serde_json::to_string_pretty(&map).unwrap_or_else(|_| "{}".to_string());
    (
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"obsidian7_midi_map.json\"",
            ),
        ],
        json,
    )
        .into_response()
}

async fn api_set_midi_map(
    State(shared): State<Arc<RackShared>>,
    body: String,
) -> impl IntoResponse {
    let parsed: MidiMap = match serde_json::from_str(&body) {
        Ok(m) => m,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "ok": false, "error": format!("Invalid MIDI map JSON: {e}") })),
            );
        }
    };
    match shared.replace_midi_map(parsed) {
        Ok(saved) => {
            shared.broadcast_notice("ok", "Updated MIDI map (live)");
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "midi_map": saved })),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
}

async fn api_import_midi_map(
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
                        Json(serde_json::json!({ "ok": false, "error": "MIDI map file is not valid UTF-8" })),
                    );
                }
            };
            let parsed: MidiMap = match serde_json::from_str(txt) {
                Ok(m) => m,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "ok": false, "error": format!("Invalid MIDI map JSON: {e}") })),
                    );
                }
            };
            return match shared.replace_midi_map(parsed) {
                Ok(saved) => {
                    shared.broadcast_notice("ok", "Imported MIDI map (live)");
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "ok": true, "midi_map": saved })),
                    )
                }
                Err(e) => (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "ok": false, "error": e })),
                ),
            };
        }
    }
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "ok": false, "error": "No MIDI map .json file received" })),
    )
}

async fn api_reset_midi_map(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    match shared.reset_midi_map() {
        Ok(saved) => {
            shared.broadcast_notice("ok", "Reset MIDI map to FCB1010 defaults");
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "midi_map": saved })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
    }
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
                    shared.broadcast_notice("ok", format!("Loaded custom IR A: {label}"));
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

async fn api_upload_ir_b(
    State(shared): State<Arc<RackShared>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    while let Ok(Some(field)) = multipart.next_field().await {
        let fname = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "custom_b.wav".to_string());
        if let Ok(bytes) = field.bytes().await {
            match shared.load_custom_ir_b_bytes(&fname, &bytes) {
                Ok(label) => {
                    shared.broadcast_notice("ok", format!("Loaded custom IR B: {label}"));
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

#[derive(Debug, Deserialize, Default)]
struct CaptureQuery {
    secs: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
struct ReampToggleReq {
    enabled: Option<bool>,
}

/// Live diagnostics snapshot designed for both the PWA UI and AI/script tone-debugging sessions.
async fn api_diagnostics(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    let snap = shared.telemetry_snapshot();
    let params = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    let di_frames = shared.captured_di.read().map(|b| b.len()).unwrap_or(0);
    let di_secs = (di_frames as f32 / snap.sample_rate.max(1) as f32 * 10.0).round() / 10.0;
    let last_capture = shared
        .last_capture_report
        .read()
        .ok()
        .and_then(|g| g.clone());

    let r1 = |v: f32| (v * 10.0).round() / 10.0;

    Json(serde_json::json!({
        "ok": true,
        "audio_device": snap.audio_device,
        "midi_device": snap.midi_device,
        "sample_rate": snap.sample_rate,
        "output_channels": snap.output_channels,
        "health": {
            "cpu_pct": r1(snap.cpu_pct),
            "xrun_count": snap.xrun_count,
            "nan_recoveries": snap.nan_recoveries,
            "cpu_temp_c": snap.cpu_temp_c,
            "throttled_or_undervolt": snap.throttled_or_undervolt,
            "readonly_fs": snap.readonly_fs,
        },
        "meters": {
            "in_peak_dbfs": r1(lin_to_dbfs(snap.in_peak)),
            "in_peak_hold_dbfs": r1(lin_to_dbfs(snap.in_peak_hold)),
            "pre_cab_peak_dbfs": r1(lin_to_dbfs(snap.pre_cab_peak)),
            "post_cab_peak_dbfs": r1(lin_to_dbfs(snap.post_cab_peak)),
            "foh_peak_dbfs": r1(lin_to_dbfs(snap.foh_peak)),
            "iem_peak_dbfs": r1(lin_to_dbfs(snap.iem_peak)),
            "limiter_gr_db": r1(snap.limiter_gr_db),
            "chug_gr_db": r1(snap.chug_gr_db),
            "delay_duck_db": r1(snap.delay_duck_db),
            "gate_open": snap.gate_open,
        },
        "reamp": {
            "has_captured_di": snap.has_captured_di,
            "captured_di_secs": di_secs,
            "reamp_captured_di": params.reamp_captured_di,
            "demo_loop": params.demo_loop,
        },
        "params": params,
        "telemetry_log": shared.telemetry_log.status(),
        "recorder": shared.recorder.status(),
        "last_capture": last_capture,
        "endpoints": {
            "diagnostics": "GET /api/diagnostics",
            "patch_live": "POST /api/patch (partial RackParams JSON, optional channel_with_defaults / factory_preset)",
            "capture_4tap": "POST /api/capture?secs=10 (2..30s aligned raw_di/pre_cab/post_cab/final_out WAVs + 8-band spectra)",
            "offline_render": "POST /api/render ({source, label, patch, channel_with_defaults, factory_preset} -> instant offline re-amp + spectral diff)",
            "reamp_toggle": "POST /api/reamp ({enabled?: bool} -> loop last captured DI live through amp)",
            "telemetry_log": "GET/POST /api/telemetry_log ({enabled?: bool} -> buffered JSONL session telemetry log)",
            "recorder": "GET/POST /api/recorder, GET /api/recordings, GET/DELETE /api/recordings/{name}",
            "midi_map": "GET/POST /api/midi_map, GET /api/midi_map/export, POST /api/midi_map/import, POST /api/midi_map/reset",
        }
    }))
}

/// Apply a partial JSON parameter patch live over HTTP (broadcasts to all connected PWAs).
/// Also supports convenience fields `channel_with_defaults` and `factory_preset`.
async fn api_patch_params(
    State(shared): State<Arc<RackShared>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    match apply_params_patch(&shared, &body) {
        Ok(updated) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "params": updated })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err })),
        ),
    }
}

/// Query opt-in buffered telemetry log status (`GET /api/telemetry_log`).
#[derive(Deserialize)]
struct MidiLearnReq {
    target: Option<MidiLearnTarget>,
}

#[derive(Deserialize)]
struct FcbSysexQuery {
    layout: Option<String>,
}

#[derive(Deserialize)]
struct FcbFlashReq {
    layout: Option<String>,
    port: Option<String>,
}

async fn api_get_midi_monitor(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "events": shared.recent_midi_events(),
        "learn_target": shared.active_midi_learn(),
    }))
}

async fn api_clear_midi_monitor(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    shared.clear_midi_monitor();
    Json(serde_json::json!({ "ok": true }))
}

async fn api_set_midi_learn(
    State(shared): State<Arc<RackShared>>,
    Json(req): Json<MidiLearnReq>,
) -> impl IntoResponse {
    let armed = shared.set_midi_learn(req.target);
    Json(serde_json::json!({
        "ok": true,
        "learn_target": armed,
    }))
}

async fn api_fcb1010_ports(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    let map = shared.get_midi_map();
    let layouts: Vec<_> = [
        FcbLayout::StageAllInOne,
        FcbLayout::TenScenes,
        FcbLayout::ChannelsAndStomps,
    ]
    .into_iter()
    .map(|l| build_obsidian_layout(&map, l).1)
    .collect();
    let ports = tokio::task::spawn_blocking(list_midi_output_ports)
        .await
        .unwrap_or_default();
    Json(serde_json::json!({
        "ok": true,
        "ports": ports,
        "layouts": layouts,
    }))
}

async fn api_fcb1010_sysex(
    State(shared): State<Arc<RackShared>>,
    Query(q): Query<FcbSysexQuery>,
) -> impl IntoResponse {
    let layout = FcbLayout::from_str_id(q.layout.as_deref().unwrap_or("stage_all_in_one"));
    let map = shared.get_midi_map();
    let (cfg, preview) = build_obsidian_layout(&map, layout);
    let sysex = cfg.encode_sysex().to_vec();
    let disp = format!("attachment; filename=\"{}\"", preview.filename);
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_DISPOSITION, disp),
        ],
        sysex,
    )
}

async fn api_fcb1010_flash(
    State(shared): State<Arc<RackShared>>,
    Json(req): Json<FcbFlashReq>,
) -> impl IntoResponse {
    let layout = FcbLayout::from_str_id(req.layout.as_deref().unwrap_or("stage_all_in_one"));
    let map = shared.get_midi_map();
    let (cfg, preview) = build_obsidian_layout(&map, layout);
    let sysex = cfg.encode_sysex().to_vec();
    let port_hint = req.port;
    let res = tokio::task::spawn_blocking(move || {
        send_sysex_to_midi_port(port_hint.as_deref(), &sysex)
    })
    .await;

    match res {
        Ok(Ok(port_name)) => {
            shared.telemetry_log.emit_event(
                "fcb1010_flash",
                serde_json::json!({ "port": port_name, "layout": preview.id }),
            );
            shared.broadcast_notice(
                "ok",
                format!(
                    "Flashed FCB1010 ({}) via {} — hold DOWN 3s on FCB to save!",
                    preview.label, port_name
                ),
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "port": port_name,
                    "bytes": 2352,
                    "layout": preview,
                })),
            )
        }
        Ok(Err(err)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": format!("Flash task failed: {e}") })),
        ),
    }
}

#[derive(Debug, Deserialize, Default)]
struct RecordingDownloadQuery {
    download: Option<String>,
}

/// Query always-on 24-bit audio recorder status (`GET /api/recorder`).
async fn api_get_recorder(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    Json(shared.recorder.status())
}

/// Update recorder configuration or enable/disable live (`POST /api/recorder`).
async fn api_set_recorder(
    State(shared): State<Arc<RackShared>>,
    Json(update): Json<RecorderConfigUpdate>,
) -> Response {
    let toggled = update.enabled;
    match shared.recorder.set_config(update) {
        Ok(status) => {
            if let Some(en) = toggled {
                shared.broadcast_notice(
                    if en { "ok" } else { "info" },
                    if en {
                        format!("Audio Recorder ON -> {}", status.dir)
                    } else {
                        "Audio Recorder OFF".to_string()
                    },
                );
            }
            (StatusCode::OK, Json(status)).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

/// List all recorded takes alongside live recorder status (`GET /api/recordings`).
async fn api_list_recordings(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    let shared_bg = shared.clone();
    let (status, takes) = tokio::task::spawn_blocking(move || {
        let status = shared_bg.recorder.status();
        let takes = shared_bg.recorder.list_takes();
        (status, takes)
    })
    .await
    .unwrap_or_else(|_| (shared.recorder.status(), Vec::new()));

    Json(serde_json::json!({
        "status": status,
        "takes": takes,
    }))
}

/// Parse a single RFC 9110 `Range: bytes=...` header value against `file_len`.
fn parse_byte_range(range_header: &str, file_len: u64) -> Option<(u64, u64)> {
    if file_len == 0 {
        return None;
    }
    let spec = range_header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = file_len.saturating_sub(suffix);
        return Some((start, file_len - 1));
    }

    let start: u64 = start_s.parse().ok()?;
    if start >= file_len {
        return None;
    }
    let end = if end_s.is_empty() {
        file_len - 1
    } else {
        let parsed_end: u64 = end_s.parse().ok()?;
        if parsed_end < start {
            return None;
        }
        parsed_end.min(file_len - 1)
    };
    Some((start, end))
}

struct StreamReadResult {
    status: StatusCode,
    range_bounds: Option<(u64, u64)>,
    file_len: u64,
    body: Vec<u8>,
}

/// Stream or download a recorded 24-bit WAV take with full HTTP `Range` (`206 Partial Content`)
/// support for smooth browser `<audio>` seeking (`GET /api/recordings/{name}?download=1`).
async fn api_stream_recording(
    State(shared): State<Arc<RackShared>>,
    AxumPath(name): AxumPath<String>,
    Query(q): Query<RecordingDownloadQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(path) = shared.recorder.resolve_take_path(&name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("Recording '{name}' not found") })),
        )
            .into_response();
    };

    let want_download = q
        .download
        .as_deref()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let read_res = tokio::task::spawn_blocking(move || -> Result<StreamReadResult, String> {
        let mut file = std::fs::File::open(&path)
            .map_err(|e| format!("Failed opening recording '{}': {e}", path.display()))?;
        let file_len = file
            .metadata()
            .map_err(|e| format!("Failed reading recording metadata: {e}"))?
            .len();

        if let Some(ref rh) = range_hdr {
            let Some((start, end)) = parse_byte_range(rh, file_len) else {
                return Ok(StreamReadResult {
                    status: StatusCode::RANGE_NOT_SATISFIABLE,
                    range_bounds: None,
                    file_len,
                    body: Vec::new(),
                });
            };
            let chunk_len = (end - start + 1) as usize;
            file.seek(SeekFrom::Start(start))
                .map_err(|e| format!("Seek failed: {e}"))?;
            let mut buf = Vec::with_capacity(chunk_len);
            file.take(chunk_len as u64)
                .read_to_end(&mut buf)
                .map_err(|e| format!("Read failed: {e}"))?;
            let actual_end = if buf.is_empty() {
                start
            } else {
                start + (buf.len() as u64) - 1
            };
            Ok(StreamReadResult {
                status: StatusCode::PARTIAL_CONTENT,
                range_bounds: Some((start, actual_end)),
                file_len,
                body: buf,
            })
        } else {
            let mut buf = Vec::with_capacity(file_len as usize);
            file.read_to_end(&mut buf)
                .map_err(|e| format!("Read failed: {e}"))?;
            Ok(StreamReadResult {
                status: StatusCode::OK,
                range_bounds: None,
                file_len,
                body: buf,
            })
        }
    })
    .await;

    let StreamReadResult {
        status,
        range_bounds,
        file_len,
        body,
    } = match read_res {
        Ok(Ok(v)) => v,
        Ok(Err(err)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": err })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("Stream task failed: {err}") })),
            )
                .into_response();
        }
    };

    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(val) = HeaderValue::from_str(&format!("bytes */{file_len}")) {
            resp_headers.insert(header::CONTENT_RANGE, val);
        }
        return (StatusCode::RANGE_NOT_SATISFIABLE, resp_headers).into_response();
    }

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(&body.len().to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, val);
    }
    if let Some((start, end)) = range_bounds
        && let Ok(val) = HeaderValue::from_str(&format!("bytes {start}-{end}/{file_len}"))
    {
        resp_headers.insert(header::CONTENT_RANGE, val);
    }
    if want_download
        && let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
    {
        resp_headers.insert(header::CONTENT_DISPOSITION, val);
    }

    (status, resp_headers, body).into_response()
}

/// Delete a recorded take (and its paired `_di.wav` if present) and return updated status & takes.
async fn api_delete_recording(
    State(shared): State<Arc<RackShared>>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    let shared_bg = shared.clone();
    let res = tokio::task::spawn_blocking(move || {
        shared_bg.recorder.delete_take(&name)?;
        let status = shared_bg.recorder.status();
        let takes = shared_bg.recorder.list_takes();
        Ok::<_, String>((status, takes))
    })
    .await;

    match res {
        Ok(Ok((status, takes))) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": status,
                "takes": takes,
            })),
        )
            .into_response(),
        Ok(Err(err)) => {
            let code = if err.contains("Invalid or missing") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(serde_json::json!({ "error": err }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Delete task failed: {err}") })),
        )
            .into_response(),
    }
}

async fn api_get_telemetry_log(State(shared): State<Arc<RackShared>>) -> impl IntoResponse {
    let status = shared.telemetry_log.status();
    Json(serde_json::json!({
        "ok": true,
        "status": status,
    }))
}

/// Toggle or set opt-in buffered telemetry logging live (`POST /api/telemetry_log`).
async fn api_toggle_telemetry_log(
    State(shared): State<Arc<RackShared>>,
    body: Option<Json<ReampToggleReq>>,
) -> impl IntoResponse {
    let desired = body
        .and_then(|Json(r)| r.enabled)
        .unwrap_or_else(|| !shared.telemetry_log.is_enabled());
    let snap = shared.telemetry_snapshot();
    let params = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    let meta = serde_json::json!({
        "source": "api",
        "audio_device": snap.audio_device,
        "midi_device": snap.midi_device,
        "sample_rate": snap.sample_rate,
        "output_channels": snap.output_channels,
        "channel": params.channel,
        "preset": params.tone.name.unwrap_or_default(),
    });
    match shared.telemetry_log.set_enabled(desired, Some(meta)) {
        Ok(status) => {
            shared.broadcast_notice(
                if status.enabled { "ok" } else { "info" },
                if status.enabled {
                    format!("Telemetry log ON -> {}", status.log_dir)
                } else {
                    format!(
                        "Telemetry log OFF ({} windows logged)",
                        status.windows_logged
                    )
                },
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "status": status,
                })),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "ok": false,
                "error": err,
            })),
        ),
    }
}

/// Toggle or set hands-free live re-amping of the last captured DI (`reamp_captured_di`).
async fn api_toggle_reamp(
    State(shared): State<Arc<RackShared>>,
    body: Option<Json<ReampToggleReq>>,
) -> impl IntoResponse {
    let di_frames = shared.captured_di.read().map(|b| b.len()).unwrap_or(0);
    let desired = body.and_then(|Json(r)| r.enabled);
    let current = shared
        .params
        .read()
        .map(|p| p.reamp_captured_di)
        .unwrap_or(false);
    let next = desired.unwrap_or(!current);

    if next && di_frames == 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": "No captured DI in memory yet — run Capture first (POST /api/capture)."
            })),
        );
    }

    if let Ok(mut p) = shared.params.write() {
        p.reamp_captured_di = next;
        if next {
            p.demo_loop = false;
        }
    }
    shared.broadcast_state();
    shared.broadcast_notice(
        "ok",
        if next {
            "Re-Amp Loop ON (playing captured DI live)"
        } else {
            "Re-Amp Loop OFF (live guitar input active)"
        },
    );

    let sr = shared
        .telemetry
        .sample_rate
        .load(std::sync::atomic::Ordering::Relaxed)
        .max(1.0);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "reamp_captured_di": next,
            "captured_di_secs": (di_frames as f32 / sr * 10.0).round() / 10.0,
        })),
    )
}

/// Instant offline re-amp renderer: test candidate settings on captured DI / WAV / demo riff
/// without touching live audio, returning 4-tap WAV paths + full 8-band spectral analysis.
async fn api_offline_render(
    State(shared): State<Arc<RackShared>>,
    body: Option<Json<OfflineRenderRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let shared_bg = shared.clone();
    let res = tokio::task::spawn_blocking(move || render_offline_reamp(&shared_bg, &req)).await;
    match res {
        Ok(Ok(report)) => (
            StatusCode::OK,
            Json(serde_json::to_value(report).unwrap_or_else(|_| serde_json::json!({"ok": true}))),
        ),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": format!("Render task failed: {e}") })),
        ),
    }
}

/// Synchronized 4-tap live capture (`POST /api/capture?secs=10`, clamped 2..=30s):
/// writes `01_raw_di.wav`, `02_pre_cab.wav`, `03_post_cab.wav`, `04_final_out.wav` + `snapshot.json`
/// with per-stage metrics & 8-band Welch PSD spectra, and caches `01_raw_di` for instant `LOOP MY DI`.
async fn api_capture_audio(
    State(shared): State<Arc<RackShared>>,
    Query(q): Query<CaptureQuery>,
) -> impl IntoResponse {
    use std::sync::atomic::Ordering;
    let secs = q.secs.unwrap_or(10).clamp(2, 30) as usize;
    let sr = shared
        .telemetry
        .sample_rate
        .load(Ordering::Relaxed)
        .max(8000.0)
        .round() as u32;
    let target_frames = (sr as usize) * secs;

    if let Ok(mut buf) = shared.capture_buf.lock() {
        buf.clear();
        buf.reserve_exact(target_frames);
    }
    shared
        .capture_remaining
        .store(target_frames, Ordering::Release);

    // Wait up to secs + 3s for audio thread to fill the capture buffer while sampling peak GRs
    let max_polls = (secs + 3) * 40;
    let mut peak_lim_gr = 0.0_f32;
    let mut peak_chug_gr = 0.0_f32;
    for _ in 0..max_polls {
        peak_lim_gr = peak_lim_gr.max(shared.telemetry.limiter_gr_db.load(Ordering::Relaxed));
        peak_chug_gr = peak_chug_gr.max(shared.telemetry.chug_gr_db.load(Ordering::Relaxed));
        if shared.capture_remaining.load(Ordering::Acquire) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    shared.capture_remaining.store(0, Ordering::Release);

    let frames: Vec<[f32; 5]> = shared
        .capture_buf
        .lock()
        .map(|mut b| std::mem::take(&mut *b))
        .unwrap_or_default();

    if frames.is_empty() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": "Audio engine produced 0 capture frames" })),
        );
    }

    // Store raw DI in memory immediately so `LOOP MY DI` / `POST /api/render` can re-amp it right away
    let raw_di_vec: Vec<f32> = frames.iter().map(|f| f[0]).collect();
    if let Ok(mut di_slot) = shared.captured_di.write() {
        *di_slot = Arc::new(raw_di_vec);
    }

    let params_snap = shared.params.read().map(|p| p.clone()).unwrap_or_default();
    let telem_snap = shared.telemetry_snapshot();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let save_dir = shared
        .config_dir
        .join("captures")
        .join(format!("cap_{ts}"));
    let tmp = std::env::temp_dir();
    let latest_dir = tmp.join("obsidian_capture_latest");

    let analysis = tokio::task::spawn_blocking(move || {
        write_and_analyze_4tap(
            "live_4tap_capture",
            &frames,
            sr,
            &save_dir,
            &latest_dir,
            &params_snap,
            Some(telem_snap),
            peak_lim_gr,
            peak_chug_gr,
        )
    })
    .await;

    match analysis {
        Ok(Ok(report)) => {
            let val = serde_json::to_value(&report).unwrap_or_else(|_| serde_json::json!({ "ok": true }));
            if let Ok(mut last) = shared.last_capture_report.write() {
                *last = Some(val.clone());
            }
            shared.broadcast_notice(
                "ok",
                format!(
                    "Captured {:.0}s • DI {:.1} dB • Out {:.1} dB • Lim -{:.1} dB • {} glitches",
                    report.duration_s,
                    report.stages.raw_di.peak_dbfs,
                    report.stages.final_out.peak_dbfs,
                    report.peak_limiter_gr_db,
                    report.stages.final_out.active_zero_glitches,
                ),
            );
            (StatusCode::OK, Json(val))
        }
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": e })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "ok": false, "error": format!("Capture analysis failed: {e}") })),
        ),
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
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "simulated": false,
                "message": "Pi Wi-Fi radio shutting down for Show Mode. Reboot rack or use wired Eth/USB-C to re-enable."
            })),
        )
    }

    #[cfg(not(target_os = "linux"))]
    {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "simulated": true,
                "message": "Show Mode simulated on desktop (on Raspberry Pi 5 this runs `rfkill block wifi`)."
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
    let init_midi_map = shared.get_midi_map();
    let init_midi_learn = shared.active_midi_learn();
    if let Ok(txt) = serde_json::to_string(&ServerEvent::State {
        params: Box::new(init_params),
        presets: init_presets,
        setlist: init_setlist,
        midi_map: init_midi_map,
        midi_learn: init_midi_learn,
    }) && socket.send(Message::Text(txt.into())).await.is_err()
    {
        return;
    }

    let mut rx = shared.ws_tx.subscribe();
    let mut ticker = tokio::time::interval(Duration::from_millis(45)); // ~22 Hz smooth meters

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let snap = shared.telemetry_snapshot();
                if let Ok(txt) = serde_json::to_string(&ServerEvent::Telemetry(snap))
                    && socket.send(Message::Text(txt.into())).await.is_err()
                {
                    break;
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

/// Shared partial-patch applier used by both WebSocket `ClientCommand::Patch` and HTTP `POST /api/patch`.
/// Automatically hot-swaps built-in cab IRs if `builtin_cab` changed, keeps `demo_loop` and
/// `reamp_captured_di` mutually exclusive, and supports `channel_with_defaults` / `factory_preset`.
fn apply_params_patch(
    shared: &RackShared,
    values: &serde_json::Value,
) -> Result<RackParams, String> {
    let src = values
        .as_object()
        .ok_or_else(|| "Patch payload must be a JSON object".to_string())?;

    if let Some(fid) = src.get("factory_preset").and_then(|v| v.as_str()) {
        shared.load_factory_preset(fid)?;
    }
    if let Some(ch) = src.get("channel_with_defaults").and_then(|v| v.as_str()) {
        let cab_swap = shared.params.write().ok().map(|mut p| {
            let cab = p.apply_channel_defaults(ch);
            (cab, p.builtin_cab_b_enum())
        });
        if let Some((cab, cab_b)) = cab_swap {
            shared.load_builtin_cab(cab);
            shared.load_builtin_cab_b(cab_b);
        }
    }

    let has_di = shared
        .captured_di
        .read()
        .map(|b| !b.is_empty())
        .unwrap_or(false);

    let mut cab_to_load: Option<BuiltinCab> = None;
    let mut cab_b_to_load: Option<BuiltinCab> = None;
    let mut realign_b = false;
    let updated = {
        let mut guard = shared
            .params
            .write()
            .map_err(|_| "Params lock poisoned".to_string())?;
        let prev_cab = guard.builtin_cab.clone();
        let prev_cab_b = guard.builtin_cab_b.clone();
        let prev_align = guard.cab_auto_align;
        let mut current_val =
            serde_json::to_value(&*guard).map_err(|e| format!("Serialize error: {e}"))?;
        if let Some(dst) = current_val.as_object_mut() {
            for (k, v) in src {
                if k == "channel_with_defaults" || k == "factory_preset" {
                    continue;
                }
                dst.insert(k.clone(), v.clone());
            }
        }
        let mut next: RackParams =
            serde_json::from_value(current_val).map_err(|e| format!("Invalid patch field: {e}"))?;

        // Keep `demo_loop` and `reamp_captured_di` mutually exclusive
        if src.get("reamp_captured_di").and_then(|v| v.as_bool()) == Some(true) {
            if !has_di {
                return Err("No captured DI in memory yet — run Capture first.".to_string());
            }
            next.demo_loop = false;
        } else if src.get("demo_loop").and_then(|v| v.as_bool()) == Some(true) {
            next.reamp_captured_di = false;
        }

        if next.builtin_cab != prev_cab {
            let builtin = next.builtin_cab_enum();
            next.active_ir_name = builtin.name().to_string();
            next.custom_ir_path = None;
            cab_to_load = Some(builtin);
        }
        if next.builtin_cab_b != prev_cab_b {
            let builtin_b = next.builtin_cab_b_enum();
            next.active_ir_b_name = builtin_b.name().to_string();
            next.custom_ir_b_path = None;
            cab_b_to_load = Some(builtin_b);
        } else if next.cab_auto_align != prev_align {
            realign_b = true;
        }

        next.clamp_all();
        *guard = next.clone();
        next
    };

    if let Some(cab) = cab_to_load {
        shared.load_builtin_cab(cab);
    }
    if let Some(cab_b) = cab_b_to_load {
        shared.load_builtin_cab_b(cab_b);
    } else if realign_b {
        shared.realign_cab_b();
    }
    shared.recorder.set_channel_tag(&updated.channel);
    shared.save_last_state();
    shared.broadcast_state();
    Ok(updated)
}

fn apply_client_command(shared: &RackShared, cmd: ClientCommand) {
    match cmd {
        ClientCommand::Patch { values } => {
            if let Err(err) = apply_params_patch(shared, &values) {
                shared.broadcast_notice("err", err);
            }
        }
        ClientCommand::SelectChannel { channel } => {
            shared.switch_channel(&channel);
            shared.telemetry_log.emit_event(
                "channel_change",
                serde_json::json!({ "channel": channel }),
            );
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
        ClientCommand::SelectCabB { cab } => {
            let builtin = match cab.as_str() {
                "shadow_dark" => BuiltinCab::ShadowDark,
                "glass_open" => BuiltinCab::GlassOpen,
                "greenback_4x12" => BuiltinCab::GreenbackVintage,
                "acoustic_dread" => BuiltinCab::AcousticDread,
                _ => BuiltinCab::ObsidianV30,
            };
            if let Ok(mut p) = shared.params.write() {
                p.builtin_cab_b = cab;
                p.active_ir_b_name = builtin.name().to_string();
                p.custom_ir_b_path = None;
                p.dual_cab_enabled = true;
            }
            shared.load_builtin_cab_b(builtin);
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
            Ok(()) => {
                shared.telemetry_log.emit_event(
                    "preset_load",
                    serde_json::json!({ "kind": "user", "name": name }),
                );
                shared.broadcast_notice("ok", format!("Loaded '{name}'"));
            }
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::LoadFactoryPreset { id } => match shared.load_factory_preset(&id) {
            Ok(label) => {
                shared.telemetry_log.emit_event(
                    "preset_load",
                    serde_json::json!({ "kind": "factory", "id": id, "name": label }),
                );
                shared.broadcast_notice("ok", format!("Factory: {label}"));
            }
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::ResetDefault => {
            shared.reset_to_default();
            shared.broadcast_notice("ok", "Reset tone to factory default");
        }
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
        ClientCommand::SetSongMode { enabled } => {
            shared.set_song_mode(enabled);
        }
        ClientCommand::CaptureScene {
            song_idx,
            scene_idx,
            name,
        } => match shared.capture_current_to_scene(song_idx, scene_idx, name) {
            Ok(lbl) => shared.broadcast_notice("ok", format!("Saved tone to {lbl}")),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::AddScene { song_idx, name } => match shared.add_scene(song_idx, name) {
            Ok(lbl) => shared.broadcast_notice("ok", lbl),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::DeleteScene {
            song_idx,
            scene_idx,
        } => match shared.delete_scene(song_idx, scene_idx) {
            Ok(lbl) => shared.broadcast_notice("ok", lbl),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::MoveScene {
            song_idx,
            from_idx,
            to_idx,
        } => {
            if let Err(e) = shared.move_scene(song_idx, from_idx, to_idx) {
                shared.broadcast_notice("err", e);
            }
        }
        ClientCommand::AddSong {
            name,
            bpm,
            harm_key,
            harm_scale,
        } => match shared.add_song(name.clone(), bpm, harm_key, harm_scale) {
            Ok(idx) => shared.broadcast_notice("ok", format!("Added Song {:02}: {name}", idx + 1)),
            Err(e) => shared.broadcast_notice("err", e),
        },
        ClientCommand::UpdateSongMeta {
            song_idx,
            name,
            bpm,
            harm_key,
            harm_scale,
            scene_names,
        } => match shared.update_song_meta(
            song_idx,
            name,
            bpm,
            harm_key,
            harm_scale,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_png_dimensions(bytes: &[u8], expected_w: u32, expected_h: u32) {
        const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
        assert!(bytes.len() >= 24, "PNG buffer too short");
        assert_eq!(&bytes[..8], PNG_SIG, "invalid PNG signature");
        assert_eq!(&bytes[12..16], b"IHDR", "missing PNG IHDR chunk");
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!((w, h), (expected_w, expected_h));
    }

    #[test]
    fn pwa_icons_are_valid_pngs_with_expected_dimensions() {
        assert_png_dimensions(ICON_192_PNG, 192, 192);
        assert_png_dimensions(ICON_512_PNG, 512, 512);
        assert_png_dimensions(ICON_512_MASKABLE_PNG, 512, 512);
    }

    #[test]
    fn pwa_manifest_meets_chrome_installability_requirements() {
        let v: serde_json::Value =
            serde_json::from_str(MANIFEST_JSON).expect("manifest.json must be valid JSON");
        assert_eq!(v["display"], "standalone");
        assert_eq!(v["start_url"], "/");
        let icons = v["icons"].as_array().expect("manifest icons array");
        let has_192_png = icons.iter().any(|i| {
            i["src"] == "/icon-192.png" && i["sizes"] == "192x192" && i["type"] == "image/png"
        });
        let has_512_png = icons.iter().any(|i| {
            i["src"] == "/icon-512.png" && i["sizes"] == "512x512" && i["type"] == "image/png"
        });
        let has_maskable = icons.iter().any(|i| {
            i["src"] == "/icon-512-maskable.png"
                && i["sizes"] == "512x512"
                && i["purpose"] == "maskable"
        });
        assert!(has_192_png, "missing 192x192 PNG icon");
        assert!(has_512_png, "missing 512x512 PNG icon");
        assert!(has_maskable, "missing 512x512 maskable PNG icon");
    }

    #[test]
    fn pwa_split_assets_are_embedded_and_precached_by_service_worker() {
        for (name, content) in [
            ("index.html", INDEX_HTML),
            ("styles.css", STYLES_CSS),
            ("hud.css", HUD_CSS),
            ("js/app.js", JS_APP),
            ("js/state.js", JS_STATE),
            ("js/hud.js", JS_HUD),
            ("js/controls.js", JS_CONTROLS),
            ("js/setlist.js", JS_SETLIST),
            ("js/io.js", JS_IO),
        ] {
            assert!(!content.trim().is_empty(), "{name} should not be empty");
        }
        assert!(INDEX_HTML.contains(r#"href="/styles.css""#));
        assert!(INDEX_HTML.contains(r#"href="/hud.css""#));
        assert!(INDEX_HTML.contains(r#"type="module" src="/js/app.js""#));
        for asset in [
            "'/styles.css'",
            "'/hud.css'",
            "'/js/app.js'",
            "'/js/state.js'",
            "'/js/hud.js'",
            "'/js/controls.js'",
            "'/js/setlist.js'",
            "'/js/io.js'",
        ] {
            assert!(
                SERVICE_WORKER_JS.contains(asset),
                "sw.js ASSETS missing {asset}"
            );
        }
    }

    #[tokio::test]
    async fn recorder_api_status_list_stream_and_delete() {
        let dir = std::env::temp_dir().join(format!(
            "obsidian7_recorder_api_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let rec_dir = dir.join("recordings");
        let (shared, _rx, _rec) =
            RackShared::new_with_all_options(dir.clone(), None, None, Some(rec_dir.clone()));

        // Validate Axum 0.8 route definitions compile & register cleanly.
        let _router = build_router(shared.clone());

        // 1. GET /api/recorder -> disabled initially
        let resp = api_get_recorder(State(shared.clone())).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let st: crate::rack::recorder::RecorderStatus = serde_json::from_slice(&body).unwrap();
        assert!(!st.enabled);
        assert!(st.record_dry_di);
        assert_eq!(st.take_count, 0);

        // 2. POST /api/recorder -> enable & update config
        let resp = api_set_recorder(
            State(shared.clone()),
            Json(RecorderConfigUpdate {
                enabled: Some(true),
                record_dry_di: Some(true),
                max_gb: Some(12.0),
                silence_thresh_db: Some(-50.0),
                silence_stop_secs: Some(4.0),
                dir: None,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let st: crate::rack::recorder::RecorderStatus = serde_json::from_slice(&body).unwrap();
        assert!(st.enabled);
        assert!((st.max_gb - 12.0).abs() < 1e-4);
        assert!((st.silence_thresh_db + 50.0).abs() < 1e-4);
        assert!((st.silence_stop_secs - 4.0).abs() < 1e-4);

        // Invalid POST /api/recorder (empty dir) returns 400 with error JSON
        let bad_resp = api_set_recorder(
            State(shared.clone()),
            Json(RecorderConfigUpdate {
                dir: Some("   ".to_string()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
        let bad_body = axum::body::to_bytes(bad_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let bad_json: serde_json::Value = serde_json::from_slice(&bad_body).unwrap();
        assert!(bad_json["error"].as_str().is_some());

        // Seed a synthetic valid 24-bit WAV take + paired _di.wav directly in rec_dir
        let wet_name = "rec_2026-01-02_03-04-05_rhythm.wav";
        let di_name = "rec_2026-01-02_03-04-05_rhythm_di.wav";
        let mut wav_bytes = Vec::with_capacity(44 + 600);
        wav_bytes.extend_from_slice(b"RIFF");
        wav_bytes.extend_from_slice(&(36u32 + 600).to_le_bytes());
        wav_bytes.extend_from_slice(b"WAVEfmt ");
        wav_bytes.extend_from_slice(&16u32.to_le_bytes());
        wav_bytes.extend_from_slice(&1u16.to_le_bytes());
        wav_bytes.extend_from_slice(&2u16.to_le_bytes());
        wav_bytes.extend_from_slice(&48_000u32.to_le_bytes());
        wav_bytes.extend_from_slice(&(48_000u32 * 6).to_le_bytes());
        wav_bytes.extend_from_slice(&6u16.to_le_bytes());
        wav_bytes.extend_from_slice(&24u16.to_le_bytes());
        wav_bytes.extend_from_slice(b"data");
        wav_bytes.extend_from_slice(&600u32.to_le_bytes());
        for i in 0..600u32 {
            wav_bytes.push((i % 251) as u8);
        }
        std::fs::write(rec_dir.join(wet_name), &wav_bytes).unwrap();
        std::fs::write(rec_dir.join(di_name), &wav_bytes[..144]).unwrap();

        // 3. GET /api/recordings -> lists paired take + status
        let list_resp = api_list_recordings(State(shared.clone()))
            .await
            .into_response();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_body = axum::body::to_bytes(list_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let list_json: serde_json::Value = serde_json::from_slice(&list_body).unwrap();
        let takes = list_json["takes"].as_array().unwrap();
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0]["filename"], wet_name);
        assert_eq!(takes[0]["di_filename"], di_name);
        assert_eq!(takes[0]["channel"], "rhythm");

        // 4a. GET /api/recordings/{name} with HTTP Range -> 206 Partial Content
        let mut range_headers = HeaderMap::new();
        range_headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-43"));
        let part_resp = api_stream_recording(
            State(shared.clone()),
            AxumPath(wet_name.to_string()),
            Query(RecordingDownloadQuery::default()),
            range_headers,
        )
        .await;
        assert_eq!(part_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            part_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "audio/wav"
        );
        assert_eq!(
            part_resp.headers().get(header::ACCEPT_RANGES).unwrap(),
            "bytes"
        );
        assert_eq!(
            part_resp.headers().get(header::CONTENT_RANGE).unwrap(),
            &format!("bytes 0-43/{}", wav_bytes.len())
        );
        assert!(part_resp.headers().get(header::CONTENT_DISPOSITION).is_none());
        let part_bytes = axum::body::to_bytes(part_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(part_bytes.as_ref(), &wav_bytes[0..44]);

        // 4b. GET /api/recordings/{name}?download=1 -> 200 OK + Content-Disposition attachment
        let dl_resp = api_stream_recording(
            State(shared.clone()),
            AxumPath(wet_name.to_string()),
            Query(RecordingDownloadQuery {
                download: Some("1".to_string()),
            }),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(dl_resp.status(), StatusCode::OK);
        assert_eq!(
            dl_resp.headers().get(header::CONTENT_DISPOSITION).unwrap(),
            &format!("attachment; filename=\"{wet_name}\"")
        );
        let dl_bytes = axum::body::to_bytes(dl_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(dl_bytes.as_ref(), wav_bytes.as_slice());

        // 4c. Out-of-bounds Range -> 416 Range Not Satisfiable
        let mut bad_range = HeaderMap::new();
        bad_range.insert(header::RANGE, HeaderValue::from_static("bytes=99999-100000"));
        let r416 = api_stream_recording(
            State(shared.clone()),
            AxumPath(wet_name.to_string()),
            Query(RecordingDownloadQuery::default()),
            bad_range,
        )
        .await;
        assert_eq!(r416.status(), StatusCode::RANGE_NOT_SATISFIABLE);

        // 4d. Missing / path-traversal filename -> 404 Not Found
        let r404 = api_stream_recording(
            State(shared.clone()),
            AxumPath("../secret.wav".to_string()),
            Query(RecordingDownloadQuery::default()),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(r404.status(), StatusCode::NOT_FOUND);

        // 5. DELETE /api/recordings/{name} -> deletes wet + paired DI and returns updated list
        let del_resp = api_delete_recording(
            State(shared.clone()),
            AxumPath(wet_name.to_string()),
        )
        .await;
        assert_eq!(del_resp.status(), StatusCode::OK);
        let del_body = axum::body::to_bytes(del_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let del_json: serde_json::Value = serde_json::from_slice(&del_body).unwrap();
        assert_eq!(del_json["takes"].as_array().unwrap().len(), 0);
        assert_eq!(del_json["status"]["take_count"].as_u64().unwrap(), 0);
        assert!(!rec_dir.join(wet_name).exists());
        assert!(!rec_dir.join(di_name).exists());

        // Deleting again returns 404
        let del_404 = api_delete_recording(
            State(shared.clone()),
            AxumPath(wet_name.to_string()),
        )
        .await;
        assert_eq!(del_404.status(), StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
