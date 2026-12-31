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
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::time::Duration;

fn print_usage() {
    println!(
        "Obsidian-7 Standalone Rack + Android PWA

USAGE:
  obsidian-rack [OPTIONS]

OPTIONS:
  -h, --help                 Print this help message and exit
  -p, --port <PORT>          HTTP/WebSocket server port (default: 8080; 0 = ephemeral)
      --bind <IP>            Bind IPv4/IPv6 address (default: 127.0.0.1 on macOS/Windows, 0.0.0.0 on Linux)
      --audio-device <HINT>  Preferred audio device substring or priority list (e.g. \"M4,Scarlett\")
      --buffer-size <FRAMES> Audio buffer size in frames, clamped 16..=2048 (default: 128)
      --sample-rate <HZ>     Sample rate in Hz, clamped 44100..=96000 (default: 48000)
      --audio-core <CPU>     Linux CPU core index for audio thread pinning
      --config-dir <DIR>     Config directory (overrides OBSIDIAN7_CONFIG_DIR)
      --midi-map <PATH>      Custom midi_map.json path (overrides OBSIDIAN_MIDI_MAP)
      --telemetry-log        Enable buffered JSONL session telemetry logging
      --log-dir <DIR>        Telemetry log directory (overrides OBSIDIAN_LOG_DIR)
      --record               Enable always-on silence-gated 24-bit WAV recorder
      --record-dir <DIR>     Recorder output directory (overrides OBSIDIAN_RECORD_DIR)
      --record-dry           Also record paired mono dry DI WAV (default)
      --no-record-dry        Record stereo wet WAV only (skip dry DI)
      --headless, --headless-audio
                             Run internal DSP simulator without opening audio hardware
      --no-input             Output-only mode (do not open audio capture device)"
    );
}

fn non_empty_path(val: &str) -> Option<PathBuf> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn parse_bind_ip(raw: &str) -> Result<IpAddr, String> {
    let cleaned = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    cleaned
        .parse::<IpAddr>()
        .map_err(|e| format!("Invalid --bind IP address '{raw}': {e}"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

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
    let mut config_dir_override: Option<PathBuf> = None;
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

    // Normalize `--flag=value` into `["--flag", "value"]` for uniform parsing.
    let mut args: Vec<String> = Vec::new();
    for raw in std::env::args().skip(1) {
        if raw.starts_with("--")
            && let Some((flag, val)) = raw.split_once('=')
        {
            args.push(flag.to_string());
            args.push(val.to_string());
        } else {
            args.push(raw);
        }
    }

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next_val = |flag: &str, idx: usize, list: &[String]| -> String {
            if idx + 1 >= list.len() {
                eprintln!("Error: {flag} requires a value (run with --help for usage)");
                std::process::exit(2);
            }
            list[idx + 1].clone()
        };
        match arg {
            "-h" | "--help" => {
                print_usage();
                return;
            }
            "--port" | "-p" => {
                let raw = next_val(arg, i, &args);
                port = match raw.parse::<u16>() {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("Error: invalid {arg} '{raw}': {e}");
                        std::process::exit(2);
                    }
                };
                i += 2;
            }
            "--bind" => {
                bind_ip = next_val(arg, i, &args);
                i += 2;
            }
            "--audio-device" => {
                let raw = next_val(arg, i, &args);
                let trimmed = raw.trim();
                audio_opts.device_hint = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                i += 2;
            }
            "--buffer-size" => {
                let raw = next_val(arg, i, &args);
                audio_opts.buffer_size = match raw.parse::<u32>() {
                    Ok(v) => v.clamp(16, 2048),
                    Err(e) => {
                        eprintln!("Error: invalid --buffer-size '{raw}': {e}");
                        std::process::exit(2);
                    }
                };
                i += 2;
            }
            "--sample-rate" => {
                let raw = next_val(arg, i, &args);
                audio_opts.sample_rate = match raw.parse::<u32>() {
                    Ok(v) => v.clamp(44_100, 96_000),
                    Err(e) => {
                        eprintln!("Error: invalid --sample-rate '{raw}': {e}");
                        std::process::exit(2);
                    }
                };
                i += 2;
            }
            "--audio-core" => {
                let raw = next_val(arg, i, &args);
                audio_opts.audio_core = match raw.parse::<usize>() {
                    Ok(v) => Some(v),
                    Err(e) => {
                        eprintln!("Error: invalid --audio-core '{raw}': {e}");
                        std::process::exit(2);
                    }
                };
                i += 2;
            }
            "--config-dir" => {
                let raw = next_val(arg, i, &args);
                config_dir_override = non_empty_path(&raw);
                i += 2;
            }
            "--midi-map" => {
                let raw = next_val(arg, i, &args);
                midi_map_path = non_empty_path(&raw);
                i += 2;
            }
            "--telemetry-log" => {
                telemetry_log_on = true;
                i += 1;
            }
            "--log-dir" => {
                let raw = next_val(arg, i, &args);
                log_dir_path = non_empty_path(&raw);
                i += 2;
            }
            "--record" => {
                record_on = true;
                i += 1;
            }
            "--record-dir" => {
                let raw = next_val(arg, i, &args);
                record_dir_path = non_empty_path(&raw);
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
            "--headless" | "--headless-audio" => {
                audio_opts.headless = true;
                i += 1;
            }
            "--no-input" => {
                audio_opts.no_input = true;
                i += 1;
            }
            unknown => {
                eprintln!("Error: unknown argument '{unknown}' (run with --help for usage)");
                std::process::exit(2);
            }
        }
    }

    let ip = match parse_bind_ip(&bind_ip) {
        Ok(ip) => ip,
        Err(err) => {
            eprintln!("Error: {err}");
            std::process::exit(2);
        }
    };
    let addr = SocketAddr::new(ip, port);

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
        config_dir_override.unwrap_or_else(default_config_dir),
        midi_override,
        log_dir_path,
        record_dir_path,
    );
    let mut hw = Some(start_hardware(shared.clone(), ir_rx, ir_recycle_tx, audio_opts));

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

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(err) => {
            eprintln!("Error: failed to bind HTTP server at {addr}: {err}");
            drop(hw.take());
            shared.recorder.shutdown();
            shared.telemetry_log.shutdown();
            std::process::exit(1);
        }
    };
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);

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
    println!("  Local UI:   http://localhost:{actual_port}");
    if ip.is_loopback() {
        println!("  LAN Access: Localhost only (pass --bind 0.0.0.0 for Android Wi-Fi)");
    } else {
        println!("  Android Wi-Fi URL: http://{lan_ip}:{actual_port}");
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

    let shared_sig = shared.clone();
    let (sig_tx, sig_rx) = tokio::sync::oneshot::channel::<()>();
    let server_fut = std::future::IntoFuture::into_future(
        axum::serve(listener, app).with_graceful_shutdown(async move {
            shutdown_signal().await;
            shared_sig.trigger_shutdown();
            let _ = sig_tx.send(());
        }),
    );
    tokio::pin!(server_fut);
    tokio::select! {
        res = &mut server_fut => {
            if let Err(err) = res {
                eprintln!("HTTP server exited with error: {err}");
            }
        }
        _ = sig_rx => {
            // Allow open HTTP/WebSocket connections up to 2 s to close gracefully after trigger_shutdown().
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut server_fut).await;
        }
    }

    // 1. Stop audio/MIDI streams & watchdog FIRST so no new frames enter recorder/telemetry.
    drop(hw.take());
    // 2. Finalize recorder, flush telemetry logs, and atomically persist last state.
    shared.recorder.shutdown();
    shared.telemetry_log.shutdown();
    shared.save_last_state();
    println!("\nSaved state & shut down Obsidian-7 Rack.");
}

fn detect_lan_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_ip_parses_ipv4_and_ipv6_loopback_cleanly() {
        let v4 = parse_bind_ip("127.0.0.1").unwrap();
        assert!(v4.is_loopback());
        assert_eq!(SocketAddr::new(v4, 8080).to_string(), "127.0.0.1:8080");

        let v6 = parse_bind_ip("::1").unwrap();
        assert!(v6.is_loopback());
        assert_eq!(SocketAddr::new(v6, 8080).to_string(), "[::1]:8080");

        let v6_bracketed = parse_bind_ip("[::1]").unwrap();
        assert!(v6_bracketed.is_loopback());
        assert_eq!(v6, v6_bracketed);

        let any_v6 = parse_bind_ip("::").unwrap();
        assert!(!any_v6.is_loopback());
        assert!(parse_bind_ip("not_an_ip").is_err());
    }

    #[test]
    fn empty_path_flags_are_filtered_to_none() {
        assert!(non_empty_path("").is_none());
        assert!(non_empty_path("   ").is_none());
        assert_eq!(
            non_empty_path("/tmp/rec"),
            Some(PathBuf::from("/tmp/rec"))
        );
    }
}
