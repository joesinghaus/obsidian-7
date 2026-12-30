//! Opt-in, RT-safe, buffered structured telemetry logger for `obsidian-rack`.
//!
//! Architecture:
//! - **Inactive by default** (`telemetry_log_enabled = false`): the audio thread checks a single
//!   `AtomicBool::load(Ordering::Relaxed)` per callback — zero extra DSP math, zero allocations,
//!   and zero disk I/O when off.
//! - **Audio-thread safe when active:** `TelemetryWindowAccum` summarizes 100 ms (10 Hz) blocks
//!   of peaks, RMS, clip counts, zero-gap dropouts, GRs, CPU load, and XRUN/NaN counters into a
//!   fixed-size `Copy` struct and pushes it into a bounded lock-free `rtrb` ring buffer.
//! - **Buffered standard Rust logging:** a background writer backed by `tracing` +
//!   `tracing-subscriber` + `tracing-appender::non_blocking` (daily-rotating JSONL file) drains
//!   the ring buffer and emits pure JSON Lines records (`kind: "window"` and `kind: "event"`),
//!   flushing cleanly on shutdown via `WorkerGuard`.

use crate::dsp::amp::AmpChannel;
use serde::Serialize;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{Event, Subscriber};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

/// Capacity of the lock-free audio->logger ring buffer (256 x 100 ms = 25.6 s of headroom).
pub const TELEMETRY_RING_CAPACITY: usize = 256;

/// Target window duration for active audio telemetry summaries (100 ms -> 10 Hz).
pub const WINDOW_SECS: f32 = 0.100;

/// Fixed-size `Copy` telemetry window pushed from the audio thread into an `rtrb` ring buffer.
/// Contains zero heap allocations so pushing is strictly wait-free and RT-safe.
#[derive(Debug, Clone, Copy, Default)]
pub struct TelemetryWindow {
    pub frames: u32,
    pub sample_rate: u32,
    pub raw_di_peak: f32,
    pub raw_di_sum_sq: f64,
    pub pre_cab_peak: f32,
    pub pre_cab_sum_sq: f64,
    pub post_cab_peak: f32,
    pub post_cab_sum_sq: f64,
    pub foh_peak: f32,
    pub foh_sum_sq: f64,
    pub iem_peak: f32,
    pub iem_sum_sq: f64,
    pub cpu_sum: f32,
    pub cpu_max: f32,
    pub cpu_blocks: u32,
    pub max_comp_gr_db: f32,
    pub max_chug_gr_db: f32,
    pub max_lim_gr_db: f32,
    pub out_clips: u32,
    pub active_zero_glitches: u32,
    pub xrun_total: u32,
    pub nan_total: u32,
    pub channel_idx: u8,
    pub boost: bool,
    pub comp_enabled: bool,
    pub input_db: f32,
    pub gain: f32,
    pub output_db: f32,
}

impl TelemetryWindow {
    pub fn channel_str(&self) -> &'static str {
        match self.channel_idx {
            0 => "acoustic",
            1 => "clean",
            2 => "crunch",
            3 => "rhythm",
            4 => "lead",
            _ => "rhythm",
        }
    }
}

pub fn channel_to_idx(ch: AmpChannel) -> u8 {
    match ch {
        AmpChannel::Acoustic => 0,
        AmpChannel::Clean => 1,
        AmpChannel::Crunch => 2,
        AmpChannel::Rhythm => 3,
        AmpChannel::Lead => 4,
    }
}

/// Zero-allocation audio-thread accumulator that folds per-sample & per-block telemetry into
/// 100 ms `TelemetryWindow` packets.
#[derive(Debug, Clone)]
pub struct TelemetryWindowAccum {
    cur: TelemetryWindow,
    target_frames: u32,
    // Active zero-gap dropout detector state (carried across block boundaries)
    zero_run: u32,
    prev_out_env: f32,
}

impl TelemetryWindowAccum {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        Self {
            cur: TelemetryWindow {
                sample_rate: sr.round() as u32,
                ..Default::default()
            },
            target_frames: (sr * WINDOW_SECS).round().max(128.0) as u32,
            zero_run: 0,
            prev_out_env: 0.0,
        }
    }

    pub fn reset(&mut self) {
        let sr = self.cur.sample_rate;
        self.cur = TelemetryWindow {
            sample_rate: sr,
            ..Default::default()
        };
        self.zero_run = 0;
        self.prev_out_env = 0.0;
    }

    #[inline(always)]
    pub fn has_pending(&self) -> bool {
        self.cur.frames > 0
    }

    /// Accumulate one processed audio block. Returns `Some(window)` once `~100 ms` of frames
    /// have been folded, ready for wait-free push into `rtrb`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_block(
        &mut self,
        raw_di: &[f32],
        pre_cab: &[f32],
        post_cab: &[f32],
        out_interleaved: &[f32],
        out_channels: usize,
        frames: usize,
        cpu_pct: f32,
        max_comp_gr_db: f32,
        max_chug_gr_db: f32,
        max_lim_gr_db: f32,
        xrun_total: u32,
        nan_total: u32,
        channel: AmpChannel,
        boost: bool,
        comp_enabled: bool,
        input_db: f32,
        gain: f32,
        output_db: f32,
    ) -> Option<TelemetryWindow> {
        let split_iem = out_channels >= 4;
        let n = frames
            .min(raw_di.len())
            .min(pre_cab.len())
            .min(post_cab.len());
        let finite_or_zero = |v: f32| if v.is_finite() { v } else { 0.0 };
        for i in 0..n {
            let di = finite_or_zero(raw_di[i]);
            let pre = finite_or_zero(pre_cab[i]);
            let post = finite_or_zero(post_cab[i]);
            let di_a = di.abs();
            let pre_a = pre.abs();
            let post_a = post.abs();

            if di_a > self.cur.raw_di_peak {
                self.cur.raw_di_peak = di_a;
            }
            if pre_a > self.cur.pre_cab_peak {
                self.cur.pre_cab_peak = pre_a;
            }
            if post_a > self.cur.post_cab_peak {
                self.cur.post_cab_peak = post_a;
            }
            self.cur.raw_di_sum_sq += (di as f64) * (di as f64);
            self.cur.pre_cab_sum_sq += (pre as f64) * (pre as f64);
            self.cur.post_cab_sum_sq += (post as f64) * (post as f64);

            let base = i * out_channels;
            let fl = finite_or_zero(out_interleaved.get(base).copied().unwrap_or(0.0));
            let fr = if out_channels >= 2 {
                finite_or_zero(out_interleaved.get(base + 1).copied().unwrap_or(fl))
            } else {
                fl
            };
            let (il, ir) = if split_iem {
                (
                    finite_or_zero(out_interleaved.get(base + 2).copied().unwrap_or(fl)),
                    finite_or_zero(out_interleaved.get(base + 3).copied().unwrap_or(fr)),
                )
            } else {
                (fl, fr)
            };

            let f_a = fl.abs().max(fr.abs());
            let i_a = il.abs().max(ir.abs());
            if f_a > self.cur.foh_peak {
                self.cur.foh_peak = f_a;
            }
            if i_a > self.cur.iem_peak {
                self.cur.iem_peak = i_a;
            }
            self.cur.foh_sum_sq += 0.5 * ((fl as f64) * (fl as f64) + (fr as f64) * (fr as f64));
            self.cur.iem_sum_sq += 0.5 * ((il as f64) * (il as f64) + (ir as f64) * (ir as f64));

            if f_a >= 0.999 || i_a >= 0.999 {
                self.cur.out_clips = self.cur.out_clips.saturating_add(1);
            }

            // Detect mid-signal zero-gap dropouts (8..=2048 consecutive near-zeros across active FOH/IEM audio).
            // Decay `prev_out_env` during silence so mutes/pauses never trigger false-positive glitches on resume.
            let bus_a = f_a.max(i_a);
            if bus_a < 1e-7 {
                self.zero_run = self.zero_run.saturating_add(1);
                self.prev_out_env *= 0.995;
            } else {
                if (8..=2048).contains(&self.zero_run) && self.prev_out_env > 0.004 && bus_a > 0.004
                {
                    self.cur.active_zero_glitches = self.cur.active_zero_glitches.saturating_add(1);
                }
                self.zero_run = 0;
                self.prev_out_env = self.prev_out_env * 0.995 + bus_a * 0.005;
            }
        }

        let cpu_pct = finite_or_zero(cpu_pct);
        let max_comp_gr_db = finite_or_zero(max_comp_gr_db);
        let max_chug_gr_db = finite_or_zero(max_chug_gr_db);
        let max_lim_gr_db = finite_or_zero(max_lim_gr_db);

        self.cur.frames = self.cur.frames.saturating_add(n as u32);
        self.cur.cpu_sum += cpu_pct;
        if cpu_pct > self.cur.cpu_max {
            self.cur.cpu_max = cpu_pct;
        }
        self.cur.cpu_blocks = self.cur.cpu_blocks.saturating_add(1);
        self.cur.max_comp_gr_db = self.cur.max_comp_gr_db.max(max_comp_gr_db);
        self.cur.max_chug_gr_db = self.cur.max_chug_gr_db.max(max_chug_gr_db);
        self.cur.max_lim_gr_db = self.cur.max_lim_gr_db.max(max_lim_gr_db);
        self.cur.xrun_total = xrun_total;
        self.cur.nan_total = nan_total;
        self.cur.channel_idx = channel_to_idx(channel);
        self.cur.boost = boost;
        self.cur.comp_enabled = comp_enabled;
        self.cur.input_db = finite_or_zero(input_db);
        self.cur.gain = finite_or_zero(gain);
        self.cur.output_db = finite_or_zero(output_db);

        if self.cur.frames >= self.target_frames {
            let done = self.cur;
            let sr = self.cur.sample_rate;
            self.cur = TelemetryWindow {
                sample_rate: sr,
                ..Default::default()
            };
            Some(done)
        } else {
            None
        }
    }
}

/// Custom `tracing_subscriber` formatter that emits the raw pre-serialized JSON string on its own
/// line (pure JSONL, zero ANSI escapes or text prefixes).
struct RawJsonLineFormat;

impl<S, N> FormatEvent<S, N> for RawJsonLineFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        struct MsgVisitor<'a, 'b> {
            writer: &'a mut Writer<'b>,
            err: fmt::Result,
        }
        impl tracing::field::Visit for MsgVisitor<'_, '_> {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "json" && self.err.is_ok() {
                    self.err = self.writer.write_str(value);
                }
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
                if field.name() == "json" && self.err.is_ok() {
                    self.err = write!(self.writer, "{value:?}");
                }
            }
        }

        let mut visitor = MsgVisitor {
            writer: &mut writer,
            err: Ok(()),
        };
        event.record(&mut visitor);
        visitor.err?;
        writeln!(writer)
    }
}

struct ActiveWriter {
    dispatch: tracing::Dispatch,
    _guard: WorkerGuard,
    log_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelemetryLogStatus {
    pub enabled: bool,
    pub log_dir: String,
    pub file_pattern: String,
    pub windows_logged: u64,
    pub events_logged: u64,
    pub dropped_windows: u64,
}

/// Manages opt-in buffered JSONL telemetry logging using `tracing` + `tracing-appender`.
///
/// Lazy initialization: no background writer thread and no log files are created unless
/// telemetry logging is explicitly enabled via CLI/env or the PWA API.
type DrainHook = Arc<dyn Fn() + Send + Sync>;

pub struct TelemetryLogController {
    pub enabled: AtomicBool,
    preferred_dir: PathBuf,
    last_log_dir: Mutex<Option<PathBuf>>,
    writer: Mutex<Option<ActiveWriter>>,
    drain_hook: Mutex<Option<DrainHook>>,
    pub windows_logged: AtomicU64,
    pub events_logged: AtomicU64,
    pub dropped_windows: AtomicU64,
    // State for delta tracking & silence-heartbeat collapsing in the consumer loop
    consumer_state: Mutex<ConsumerState>,
}

#[derive(Default)]
struct ConsumerState {
    initialized: bool,
    last_xrun_total: u32,
    last_nan_total: u32,
    last_throttled: bool,
    idle_streak: u32,
}

impl TelemetryLogController {
    pub fn new(preferred_dir: PathBuf) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            preferred_dir,
            last_log_dir: Mutex::new(None),
            writer: Mutex::new(None),
            drain_hook: Mutex::new(None),
            windows_logged: AtomicU64::new(0),
            events_logged: AtomicU64::new(0),
            dropped_windows: AtomicU64::new(0),
            consumer_state: Mutex::new(ConsumerState::default()),
        }
    }

    fn set_drain_hook(&self, hook: DrainHook) {
        if let Ok(mut g) = self.drain_hook.lock() {
            *g = Some(hook);
        }
    }

    fn run_drain_hook(&self) {
        let hook = self.drain_hook.lock().ok().and_then(|g| g.clone());
        if let Some(f) = hook {
            f();
        }
    }

    #[inline(always)]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Resolve a writable directory for telemetry logs (falling back to `$TMPDIR/obsidian-7-logs`
    /// when `<config_dir>/logs` sits on a read-only Pi 5 OverlayFS root).
    fn resolve_writable_dir(preferred: &Path) -> Result<PathBuf, String> {
        if try_dir_writable(preferred) {
            return Ok(preferred.to_path_buf());
        }
        let fallback = std::env::temp_dir().join("obsidian-7-logs");
        if try_dir_writable(&fallback) {
            return Ok(fallback);
        }
        Err(format!(
            "Neither '{}' nor fallback '{}' is writable for telemetry logs",
            preferred.display(),
            fallback.display()
        ))
    }

    /// Enable or disable telemetry logging at runtime. Turning it ON lazily initializes the
    /// buffered `tracing_appender::non_blocking` daily-rotating JSONL writer.
    pub fn set_enabled(&self, enable: bool, meta: Option<serde_json::Value>) -> Result<TelemetryLogStatus, String> {
        if enable {
            {
                let mut guard = self.writer.lock().map_err(|_| "logger lock poisoned".to_string())?;
                if guard.is_none() {
                    let log_dir = Self::resolve_writable_dir(&self.preferred_dir)?;
                    let file_appender = RollingFileAppender::builder()
                        .rotation(Rotation::DAILY)
                        .filename_prefix("telemetry")
                        .filename_suffix("jsonl")
                        .build(&log_dir)
                        .map_err(|e| format!("Failed creating rolling telemetry log in {}: {e}", log_dir.display()))?;
                    let (non_blocking, worker_guard) = tracing_appender::non_blocking(file_appender);
                    let subscriber = tracing_subscriber::fmt()
                        .with_writer(non_blocking)
                        .with_ansi(false)
                        .event_format(RawJsonLineFormat)
                        .finish();
                    if let Ok(mut ld) = self.last_log_dir.lock() {
                        *ld = Some(log_dir.clone());
                    }
                    *guard = Some(ActiveWriter {
                        dispatch: tracing::Dispatch::new(subscriber),
                        _guard: worker_guard,
                        log_dir,
                    });
                }
            }
            if let Ok(mut st) = self.consumer_state.lock() {
                *st = ConsumerState::default();
            }
            self.enabled.store(true, Ordering::Release);
            self.emit_event("telemetry_log_started", meta.unwrap_or_else(|| serde_json::json!({})));
        } else {
            let was_on = self.enabled.swap(false, Ordering::AcqRel);
            if was_on {
                self.emit_event_forced(
                    "telemetry_log_stopped",
                    meta.unwrap_or_else(|| serde_json::json!({})),
                );
            }
            if let Ok(mut st) = self.consumer_state.lock() {
                *st = ConsumerState::default();
            }
            if let Ok(mut guard) = self.writer.lock() {
                // Dropping `WorkerGuard` flushes all buffered JSONL lines and closes the worker & FD.
                let _ = guard.take();
            }
        }
        Ok(self.status())
    }

    pub fn status(&self) -> TelemetryLogStatus {
        let dir = self
            .writer
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|w| w.log_dir.clone()))
            .or_else(|| self.last_log_dir.lock().ok().and_then(|g| g.clone()))
            .unwrap_or_else(|| self.preferred_dir.clone());
        TelemetryLogStatus {
            enabled: self.is_enabled(),
            log_dir: dir.to_string_lossy().to_string(),
            file_pattern: dir.join("telemetry.YYYY-MM-DD.jsonl").to_string_lossy().to_string(),
            windows_logged: self.windows_logged.load(Ordering::Relaxed),
            events_logged: self.events_logged.load(Ordering::Relaxed),
            dropped_windows: self.dropped_windows.load(Ordering::Relaxed),
        }
    }

    /// Emit a discrete JSONL event (`channel_change`, `preset_load`, `midi_action`, etc.).
    /// Fast-returns immediately when telemetry logging is disabled.
    pub fn emit_event(&self, event: &str, detail: serde_json::Value) {
        if !self.is_enabled() {
            return;
        }
        self.emit_event_forced(event, detail);
    }

    fn emit_event_forced(&self, event: &str, detail: serde_json::Value) {
        let mut obj = match detail {
            serde_json::Value::Object(m) => m,
            other => {
                let mut m = serde_json::Map::new();
                m.insert("detail".to_string(), other);
                m
            }
        };
        obj.insert("ts_ms".to_string(), serde_json::json!(now_ms()));
        obj.insert("kind".to_string(), serde_json::json!("event"));
        obj.insert("event".to_string(), serde_json::json!(event));
        if let Ok(line) = serde_json::to_string(&serde_json::Value::Object(obj)) {
            self.write_json_line(&line);
            self.events_logged.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Consume one `TelemetryWindow` drained from the lock-free audio ring buffer and write a
    /// compact JSONL line (collapsing continuous silence to a 1 Hz heartbeat).
    pub fn record_window(
        &self,
        w: &TelemetryWindow,
        preset_name: &str,
        cpu_temp_c: f32,
        throttled: bool,
    ) {
        if !self.is_enabled() || w.frames == 0 {
            return;
        }

        let n = w.frames as f64;
        let di_pk = lin_to_db(w.raw_di_peak);
        let di_rms = lin_to_db((w.raw_di_sum_sq / n).sqrt() as f32);
        let pre_pk = lin_to_db(w.pre_cab_peak);
        let pre_rms = lin_to_db((w.pre_cab_sum_sq / n).sqrt() as f32);
        let post_pk = lin_to_db(w.post_cab_peak);
        let post_rms = lin_to_db((w.post_cab_sum_sq / n).sqrt() as f32);
        let foh_pk = lin_to_db(w.foh_peak);
        let foh_rms = lin_to_db((w.foh_sum_sq / n).sqrt() as f32);
        let iem_pk = lin_to_db(w.iem_peak);
        let iem_rms = lin_to_db((w.iem_sum_sq / n).sqrt() as f32);

        let (xrun_delta, nan_delta, throttle_edge, emit_window) = {
            let mut st = match self.consumer_state.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let (xd, nd, te) = if !st.initialized {
                st.initialized = true;
                st.last_xrun_total = w.xrun_total;
                st.last_nan_total = w.nan_total;
                st.last_throttled = throttled;
                (0u32, 0u32, throttled)
            } else {
                let xd = w.xrun_total.saturating_sub(st.last_xrun_total);
                let nd = w.nan_total.saturating_sub(st.last_nan_total);
                let te = throttled && !st.last_throttled;
                st.last_xrun_total = w.xrun_total;
                st.last_nan_total = w.nan_total;
                st.last_throttled = throttled;
                (xd, nd, te)
            };

            let active = di_pk > -65.0 || foh_pk > -65.0 || iem_pk > -65.0;
            let anomaly = xd > 0
                || nd > 0
                || w.out_clips > 0
                || w.active_zero_glitches > 0
                || w.max_lim_gr_db > 0.5
                || throttled;
            let emit = if active || anomaly {
                st.idle_streak = 0;
                true
            } else {
                st.idle_streak = st.idle_streak.saturating_add(1);
                // 1 Hz heartbeat during sustained silence (every 10th 100 ms window)
                st.idle_streak == 1 || st.idle_streak.is_multiple_of(10)
            };
            (xd, nd, te, emit)
        };

        if xrun_delta > 0 {
            self.emit_event(
                "xrun_burst",
                serde_json::json!({
                    "delta": xrun_delta,
                    "total": w.xrun_total,
                    "channel": w.channel_str(),
                    "preset": preset_name,
                }),
            );
        }
        if nan_delta > 0 {
            self.emit_event(
                "nan_recovery",
                serde_json::json!({
                    "delta": nan_delta,
                    "total": w.nan_total,
                    "channel": w.channel_str(),
                    "preset": preset_name,
                }),
            );
        }
        if throttle_edge {
            self.emit_event(
                "thermal_throttle",
                serde_json::json!({
                    "cpu_temp_c": r1(cpu_temp_c),
                    "channel": w.channel_str(),
                }),
            );
        }

        if !emit_window {
            return;
        }

        let active = di_pk > -65.0 || foh_pk > -65.0 || iem_pk > -65.0;
        let dur_ms = if w.sample_rate > 0 {
            ((w.frames as f32 / w.sample_rate as f32) * 1000.0).round() as u32
        } else {
            100
        };
        let cpu_avg = if w.cpu_blocks > 0 {
            w.cpu_sum / w.cpu_blocks as f32
        } else {
            0.0
        };

        #[derive(Serialize)]
        struct WindowRecord<'a> {
            ts_ms: u64,
            kind: &'static str,
            active: bool,
            dur_ms: u32,
            channel: &'static str,
            preset: &'a str,
            input_db: f32,
            gain: f32,
            output_db: f32,
            boost: bool,
            comp_on: bool,
            di_pk: f32,
            di_rms: f32,
            di_crest: f32,
            pre_pk: f32,
            pre_rms: f32,
            pre_crest: f32,
            post_pk: f32,
            post_rms: f32,
            foh_pk: f32,
            foh_rms: f32,
            iem_pk: f32,
            iem_rms: f32,
            comp_gr: f32,
            chug_gr: f32,
            lim_gr: f32,
            cpu_avg: f32,
            cpu_max: f32,
            out_clips: u32,
            glitches: u32,
            xrun_delta: u32,
            xrun_total: u32,
            nan_delta: u32,
            cpu_temp_c: f32,
            throttled: bool,
        }

        let rec = WindowRecord {
            ts_ms: now_ms(),
            kind: "window",
            active,
            dur_ms,
            channel: w.channel_str(),
            preset: preset_name,
            input_db: r1(w.input_db),
            gain: r2(w.gain),
            output_db: r1(w.output_db),
            boost: w.boost,
            comp_on: w.comp_enabled,
            di_pk: r1(di_pk),
            di_rms: r1(di_rms),
            di_crest: r1((di_pk - di_rms).max(0.0)),
            pre_pk: r1(pre_pk),
            pre_rms: r1(pre_rms),
            pre_crest: r1((pre_pk - pre_rms).max(0.0)),
            post_pk: r1(post_pk),
            post_rms: r1(post_rms),
            foh_pk: r1(foh_pk),
            foh_rms: r1(foh_rms),
            iem_pk: r1(iem_pk),
            iem_rms: r1(iem_rms),
            comp_gr: r1(w.max_comp_gr_db),
            chug_gr: r1(w.max_chug_gr_db),
            lim_gr: r1(w.max_lim_gr_db),
            cpu_avg: r1(cpu_avg),
            cpu_max: r1(w.cpu_max),
            out_clips: w.out_clips,
            glitches: w.active_zero_glitches,
            xrun_delta,
            xrun_total: w.xrun_total,
            nan_delta,
            cpu_temp_c: r1(cpu_temp_c),
            throttled,
        };

        if let Ok(line) = serde_json::to_string(&rec) {
            self.write_json_line(&line);
            self.windows_logged.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn write_json_line(&self, line: &str) {
        if let Ok(guard) = self.writer.lock()
            && let Some(active) = guard.as_ref()
        {
            tracing::dispatcher::with_default(&active.dispatch, || {
                tracing::info!(target: "obsidian_telemetry", json = %line);
            });
        }
    }

    /// Drain any pending ring-buffer windows, emit stop event, and flush/drop the buffered
    /// non-blocking `tracing-appender` worker cleanly on shutdown.
    pub fn shutdown(&self) {
        if self.is_enabled() {
            self.run_drain_hook();
            let _ = self.set_enabled(false, Some(serde_json::json!({"reason": "shutdown"})));
        }
        if let Ok(mut guard) = self.writer.lock() {
            // Dropping `WorkerGuard` flushes all buffered JSONL records to disk before exit.
            let _ = guard.take();
        }
    }
}

fn drain_telemetry_windows_once(shared: &crate::rack::state::RackShared) -> bool {
    let mut drained = false;
    if let Ok(mut rx_guard) = shared.telemetry_log_rx.lock()
        && let Some(rx) = rx_guard.as_mut()
    {
        while let Ok(win) = rx.pop() {
            drained = true;
            if shared.telemetry_log.is_enabled() {
                let preset_name = shared
                    .params
                    .read()
                    .ok()
                    .and_then(|p| p.tone.name.clone())
                    .unwrap_or_default();
                let cpu_temp = shared.telemetry.cpu_temp_c.load(Ordering::Relaxed);
                let throttled = shared
                    .telemetry
                    .throttled_or_undervolt
                    .load(Ordering::Relaxed);
                shared.telemetry_log.record_window(
                    &win,
                    &preset_name,
                    cpu_temp,
                    throttled,
                );
            }
        }
    }
    drained
}

/// Spawn a lightweight background thread that drains `TelemetryWindow` packets from
/// `shared.telemetry_log_rx` (surviving audio hot-plug reconnects) and hands them to
/// `TelemetryLogController`. Exits cleanly when `stop` becomes `true`.
pub fn spawn_telemetry_log_drain(
    shared: Arc<crate::rack::state::RackShared>,
    stop: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let weak = Arc::downgrade(&shared);
    shared.telemetry_log.set_drain_hook(Arc::new(move || {
        if let Some(s) = weak.upgrade() {
            let _ = drain_telemetry_windows_once(&s);
        }
    }));
    std::thread::Builder::new()
        .name("obsidian-tlog".to_string())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let drained = drain_telemetry_windows_once(&shared);
                std::thread::sleep(std::time::Duration::from_millis(if drained { 20 } else { 50 }));
            }
            // Final drain pass so buffered windows are never dropped on thread stop.
            let _ = drain_telemetry_windows_once(&shared);
        })
        .ok()
}

fn try_dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write_probe_{}", std::process::id()));
    if std::fs::write(&probe, b"ok").is_ok() {
        let _ = std::fs::remove_file(&probe);
        true
    } else {
        false
    }
}

#[inline]
fn lin_to_db(v: f32) -> f32 {
    if !v.is_finite() || v <= 1e-6 {
        -120.0
    } else {
        20.0 * v.log10()
    }
}

#[inline]
fn r1(v: f32) -> f32 {
    if v.is_finite() {
        (v * 10.0).round() / 10.0
    } else {
        0.0
    }
}

#[inline]
fn r2(v: f32) -> f32 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_logger_creates_no_files_and_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("o7_tlog_disabled_{}", now_ms()));
        let ctrl = TelemetryLogController::new(dir.clone());
        assert!(!ctrl.is_enabled());
        ctrl.emit_event("channel_change", serde_json::json!({"channel": "rhythm"}));
        assert_eq!(ctrl.events_logged.load(Ordering::Relaxed), 0);
        assert!(!dir.exists(), "Disabled telemetry logger should not create log directory");
    }

    #[test]
    fn enabled_logger_writes_valid_jsonl_windows_and_events_and_collapses_silence() {
        let dir = std::env::temp_dir().join(format!("o7_tlog_active_{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let ctrl = TelemetryLogController::new(dir.clone());
        let st = ctrl
            .set_enabled(true, Some(serde_json::json!({"audio_device": "Test"})))
            .expect("enable telemetry log");
        assert!(st.enabled);

        // Active window via accumulator (4800 samples @ 48 kHz = 100 ms)
        let mut accum = TelemetryWindowAccum::new(48_000.0);
        let di = vec![0.25_f32; 4800];
        let pre = vec![0.40_f32; 4800];
        let post = vec![0.20_f32; 4800];
        let mut out = vec![0.18_f32; 4800 * 2];
        // Inject a 12-sample zero-gap dropout mid-signal
        for s in &mut out[1000..1024] {
            *s = 0.0;
        }
        let win = accum
            .record_block(
                &di,
                &pre,
                &post,
                &out,
                2,
                4800,
                4.2,
                1.5,
                0.8,
                0.0,
                0,
                0,
                AmpChannel::Acoustic,
                false,
                true,
                -2.0,
                0.5,
                0.0,
            )
            .expect("should emit 100 ms window");
        assert_eq!(win.active_zero_glitches, 1);
        ctrl.record_window(&win, "Acoustic Dread", 48.5, false);

        // 15 silent windows -> only window #1 and #10 should be logged (1 Hz heartbeat)
        let silent = TelemetryWindow {
            frames: 4800,
            sample_rate: 48_000,
            ..Default::default()
        };
        for _ in 0..15 {
            ctrl.record_window(&silent, "Acoustic Dread", 48.5, false);
        }

        ctrl.emit_event("channel_change", serde_json::json!({"channel": "lead"}));
        ctrl.shutdown();

        // Find the rolling JSONL file and verify every single line parses as valid JSON!
        let entries: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("read log dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("telemetry") && n.ends_with(".jsonl"))
            })
            .collect();
        assert_eq!(entries.len(), 1, "expected 1 rolling telemetry file, got {entries:?}");

        let body = std::fs::read_to_string(&entries[0]).expect("read jsonl");
        let lines: Vec<serde_json::Value> = body
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSONL '{l}': {e}")))
            .collect();
        // 3 events (started, channel_change, stopped) + 3 windows (1 active + 2 silence heartbeats)
        assert_eq!(lines.len(), 6, "unexpected JSONL line count: {lines:?}");
        let active_win = lines
            .iter()
            .find(|v| v["kind"] == "window" && v["active"] == true)
            .expect("active window record");
        assert_eq!(active_win["channel"], "acoustic");
        assert_eq!(active_win["preset"], "Acoustic Dread");
        assert_eq!(active_win["glitches"], 1);
        assert_eq!(active_win["comp_on"], true);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn telemetry_accum_sanitizes_nans_and_avoids_false_glitches_after_mute() {
        let mut accum = TelemetryWindowAccum::new(48_000.0);
        let mut di = vec![0.25_f32; 4800];
        di[10] = f32::NAN;
        let pre = vec![0.30_f32; 4800];
        let post = vec![0.20_f32; 4800];
        let mut out = vec![0.20_f32; 4800 * 4];
        // Inject a NaN on FOH/IEM and a long >2048-sample mute (2400 frames = 50 ms) followed by resume
        out[40] = f32::NAN;
        out[41] = f32::INFINITY;
        for f in 500..2900 {
            out[f * 4] = 0.0;
            out[f * 4 + 1] = 0.0;
            out[f * 4 + 2] = 0.0;
            out[f * 4 + 3] = 0.0;
        }
        let win = accum
            .record_block(
                &di,
                &pre,
                &post,
                &out,
                4,
                4800,
                f32::NAN,
                0.0,
                0.0,
                0.0,
                0,
                0,
                AmpChannel::Rhythm,
                true,
                false,
                0.0,
                0.6,
                0.0,
            )
            .expect("should emit window");
        assert!(win.raw_di_sum_sq.is_finite());
        assert!(win.foh_sum_sq.is_finite());
        assert!(win.cpu_sum.is_finite());
        assert_eq!(
            win.active_zero_glitches, 0,
            "long mute (>2048 samples) must not trigger false-positive glitch on resume"
        );
        // Verify prev_out_env was NOT poisoned to NaN by injecting a real 12-sample dropout next!
        let mut out2 = vec![0.20_f32; 4800 * 4];
        for f in 1000..1012 {
            out2[f * 4] = 0.0;
            out2[f * 4 + 1] = 0.0;
            out2[f * 4 + 2] = 0.0;
            out2[f * 4 + 3] = 0.0;
        }
        let win2 = accum
            .record_block(
                &pre,
                &pre,
                &post,
                &out2,
                4,
                4800,
                5.0,
                0.0,
                0.0,
                0.0,
                0,
                0,
                AmpChannel::Rhythm,
                true,
                false,
                0.0,
                0.6,
                0.0,
            )
            .expect("should emit second window");
        assert_eq!(
            win2.active_zero_glitches, 1,
            "real 12-sample dropout after prior NaN must still be detected"
        );
    }

    #[test]
    fn telemetry_shutdown_drains_pending_windows_and_disable_drops_writer() {
        let dir = std::env::temp_dir().join(format!("o7_tlog_shutdown_drain_{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let (shared, _ir_rx, _ir_rec) =
            crate::rack::state::RackShared::new_with_options(dir.clone(), None, Some(dir.clone()));

        let (mut tx, rx) = rtrb::RingBuffer::new(16);
        *shared.telemetry_log_rx.lock().unwrap() = Some(rx);
        shared.telemetry_log.set_enabled(true, None).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_telemetry_log_drain(shared.clone(), stop.clone()).unwrap();

        // Push a window and immediately invoke shutdown() before the drain thread wakes up!
        tx.push(TelemetryWindow {
            frames: 4800,
            sample_rate: 48_000,
            foh_peak: 0.25,
            foh_sum_sq: 4800.0 * 0.04,
            ..Default::default()
        })
        .unwrap();
        shared.telemetry_log.shutdown();
        stop.store(true, Ordering::Release);
        handle.join().unwrap();

        assert!(
            shared.telemetry_log.windows_logged.load(Ordering::Relaxed) >= 1,
            "shutdown() must drain buffered windows before closing writer"
        );
        assert!(
            shared.telemetry_log.writer.lock().unwrap().is_none(),
            "disable/shutdown must drop ActiveWriter and release WorkerGuard"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
