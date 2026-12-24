//! Standalone headless **Obsidian-7 Rack** server + embedded Android PWA.
//!
//! Runs identically on macOS (for local testing with your Android phone over Wi-Fi)
//! and on Raspberry Pi 5 Linux (for a dedicated 2U live IEM guitar rack).
//!
//! Usage:
//!   cargo run --release --features rack --bin obsidian-rack -- --port 8080
//!   cargo run --release --features rack --bin obsidian-rack -- --port 8080 --headless-audio

use obsidian_7::rack::engine::start_hardware;
use obsidian_7::rack::server::build_router;
use obsidian_7::rack::state::RackShared;
use std::net::{SocketAddr, UdpSocket};

#[tokio::main]
async fn main() {
    let mut port: u16 = 8080;
    let mut bind_ip = "0.0.0.0".to_string();
    let mut headless_audio = false;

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
            "--headless-audio" => {
                headless_audio = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let (shared, ir_rx, ir_recycle_tx) = RackShared::new();
    let _hw = start_hardware(shared.clone(), ir_rx, ir_recycle_tx, headless_audio);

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

    println!("============================================================");
    println!("  OBSIDIAN-7 STANDALONE RACK + ANDROID PWA");
    println!("============================================================");
    println!("  Local UI:   http://localhost:{port}");
    println!("  Android Wi-Fi URL: http://{lan_ip}:{port}");
    println!("  Audio I/O:  {audio_dev}");
    println!("  MIDI I/O:   {midi_dev}");
    println!("  (Open on Android Chrome -> Menu -> 'Add to Home screen')");
    println!("============================================================");

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            println!("\nShutting down Obsidian-7 Rack...");
        })
        .await
        .expect("HTTP server exited with error");
}

fn detect_lan_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}
