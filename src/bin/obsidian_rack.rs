//! Standalone headless **Obsidian-7 Rack** server + embedded Android PWA.
//!
//! Runs identically on macOS (for local testing with your Android phone over Wi-Fi)
//! and on Raspberry Pi 5 Linux (for a dedicated 2U live IEM guitar rack).
//!
//! Usage:
//!   obsidian-rack --port 8080 --buffer-size 128 --sample-rate 48000
//!   obsidian-rack --port 8080 --audio-device "M4" --buffer-size 64 --audio-core 3
//!   obsidian-rack --port 8080 --midi-map ./my_fcb1010.json
//!   obsidian-rack --port 8080 --telemetry-log      # buffered JSONL session telemetry log
//!   obsidian-rack --port 8080 --record             # always-on silence-gated 24-bit WAV recorder
//!   obsidian-rack --port 8080 --record --record-dir /mnt/usb/obsidian-recordings
//!   obsidian-rack --port 8080 --bind 0.0.0.0       # expose to Android over LAN Wi-Fi
//!   obsidian-rack --port 8080 --no-input          # output-only (Mac/PWA testing)

use obsidian_7::midi_map::default_config_dir;
use obsidian_7::rack::engine::{
    AudioOptions, pin_process_memory, sd_notify, start_hardware,
};
use obsidian_7::rack::recorder::RecorderConfigUpdate;
use obsidian_7::rack::server::build_router;
use obsidian_7::rack::state::RackShared;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;

#[tokio::main]
async fn main() {
    let mut port: u16 = 8080;
    // Default to localhost-only on desktop OSes (macOS/Windows) so shared Wi-Fi networks cannot
    // reach the rack API; keep 0.0.0.0 on Linux / Raspberry Pi 5 where the WPA hotspot is the boundary.
    let mut bind_ip = if cfg!(any(target_os = "macos", target_os = "windows")) {
        "127.0.0.1".to_string()
    } else {
        "0.0.0.0".to_string()
    };
    let mut audio_opts = AudioOptions::default();
    let mut midi_map_path: Option<PathBuf> = None;
    let mut log_dir_path: Option<PathBuf> = std::env::var("OBSIDIAN_LOG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let mut telemetry_log_on = std::env::var("OBSIDIAN_TELEMETRY_LOG")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
    let mut record_on = std::env::var("OBSIDIAN_RECORD")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
    let mut record_dir_path: Option<PathBuf> = std::env::var("OBSIDIAN_RECORD_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let mut record_dry_di = std::env::var("OBSIDIAN_RECORD_DRY")
        .ok()
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" | "-p" if i + 1 < args.len() => {
                port = args[i + 1].parse().unwrap_or(8080);
                i += 2;
            }
            "--bind" if i + 1 < args.len() => {
                bind_ip = args[i + 1].clone();
                i += 2;
            }
            "--audio-device" if i + 1 < args.len() => {
                audio_opts.device_hint = Some(args[i + 1].clone());
                i += 2;
            }
            "--buffer-size" if i + 1 < args.len() => {
                audio_opts.buffer_size = args[i + 1].parse().unwrap_or(128).clamp(16, 1024);
                i += 2;
            }
            "--sample-rate" if i + 1 < args.len() => {
                audio_opts.sample_rate = args[i + 1].parse().unwrap_or(48_000).clamp(44_100, 96_000);
                i += 2;
            }
            "--audio-core" if i + 1 < args.len() => {
                audio_opts.audio_core = args[i + 1].parse().ok();
                i += 2;
            }
            "--midi-map" if i + 1 < args.len() => {
                midi_map_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--telemetry-log" => {
                telemetry_log_on = true;
                i += 1;
            }
            "--log-dir" if i + 1 < args.len() => {
                log_dir_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--record" => {
                record_on = true;
                i += 1;
            }
            "--record-dir" if i + 1 < args.len() => {
                record_dir_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--record-dry" => {
                record_dry_di = true;
                i += 1;
            }
            "--no-record-dry" => {
                record_dry_di = false;
                i += 1;
            }
            "--headless-audio" => {
                audio_opts.headless = true;
                i += 1;
            }
            "--no-input" => {
                audio_opts.no_input = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let pinned_core = audio_opts.audio_core;
    let requested_buf = audio_opts.buffer_size;
    pin_process_memory();
    let midi_override = midi_map_path.or_else(|| {
        std::env::var("OBSIDIAN_MIDI_MAP")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    });
    let (shared, ir_rx, ir_recycle_tx) = RackShared::new_with_all_options(
        default_config_dir(),
        midi_override,
        log_dir_path,
        record_dir_path,
    );
    let _hw = start_hardware(shared.clone(), ir_rx, ir_recycle_tx, audio_opts);

    if (record_on || !record_dry_di)
        && let Err(err) = shared.recorder.set_config(RecorderConfigUpdate {
            enabled: record_on.then_some(true),
            record_dry_di: Some(record_dry_di),
            ..Default::default()
        })
    {
        eprintln!("Warning: could not configure audio recorder: {err}");
    }

    if telemetry_log_on {
        let snap = shared.telemetry_snapshot();
        let params = shared.params.read().map(|p| p.clone()).unwrap_or_default();
        if let Err(err) = shared.telemetry_log.set_enabled(
            true,
            Some(serde_json::json!({
                "source": "cli",
                "audio_device": snap.audio_device,
                "midi_device": snap.midi_device,
                "sample_rate": snap.sample_rate,
                "buffer_size": requested_buf,
                "output_channels": snap.output_channels,
                "channel": params.channel,
                "preset": params.tone.name.unwrap_or_default(),
            })),
        ) {
            eprintln!("Warning: could not enable telemetry log: {err}");
        }
    }

    let app = build_router(shared.clone());
    let addr: SocketAddr = format!("{bind_ip}:{port}")
        .parse()
        .expect("valid bind address");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind HTTP server port");

    let lan_ip = detect_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string());
    let audio_dev = shared
        .audio_device_name
        .read()
        .map(|s| s.clone())
        .unwrap_or_default();
    let midi_dev = shared
        .midi_device_name
        .read()
        .map(|s| s.clone())
        .unwrap_or_default();
    let active_ir = shared
        .params
        .read()
        .map(|p| p.active_ir_name.clone())
        .unwrap_or_default();

    println!("============================================================");
    println!("  OBSIDIAN-7 STANDALONE RACK + ANDROID PWA");
    println!("============================================================");
    println!("  Local UI:   http://localhost:{port}");
    if bind_ip == "127.0.0.1" || bind_ip == "::1" {
        println!("  LAN Access: Localhost only (pass --bind 0.0.0.0 for Android Wi-Fi)");
    } else {
        println!("  Android Wi-Fi URL: http://{lan_ip}:{port}");
    }
    println!("  Audio I/O:  {audio_dev}");
    #[cfg(target_os = "windows")]
    println!(
        "  Note:       Windows standalone uses WASAPI (ASIO is not included), so latency is higher than the VST3/CLAP plugin in an ASIO host."
    );
    if let Some(core) = pinned_core {
        println!("  Audio Core: CPU Core {core} (SCHED_FIFO 80 on Linux)");
    }
    println!("  MIDI I/O:   {midi_dev}");
    println!("  MIDI Map:   {}", shared.midi_map_path.display());
    println!("  Active IR:  {active_ir}");
    println!("  Config Dir: {}", shared.config_dir.display());
    let tlog_st = shared.telemetry_log.status();
    if tlog_st.enabled {
        println!("  Telemetry:  ON  -> {}", tlog_st.file_pattern);
    } else {
        println!("  Telemetry:  OFF (pass --telemetry-log or toggle in PWA Tone Lab)");
    }
    let rec_st = shared.recorder.status();
    if rec_st.enabled {
        let mode = if rec_st.record_dry_di {
            "Wet+DI 24-bit"
        } else {
            "Wet 24-bit"
        };
        println!("  Recorder:   ON  ({mode}) -> {}", rec_st.dir);
    } else {
        println!(
            "  Recorder:   OFF -> {} (pass --record or toggle in PWA)",
            rec_st.dir
        );
    }
    println!("  (Open on Android Chrome -> Menu -> 'Add to Home screen')");
    println!("============================================================");

    sd_notify("READY=1");

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shared.recorder.shutdown();
            shared.telemetry_log.shutdown();
            shared.save_last_state();
            println!("\nSaved state & shut down Obsidian-7 Rack.");
        })
        .await
        .expect("HTTP server exited with error");
}

fn detect_lan_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}
