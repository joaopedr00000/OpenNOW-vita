// Adapted from green-vita (MPL-2.0, https://github.com/Day-OS/green-vita)
// src/streaming/video/worker.rs - dedicated decode thread pulling H.264 access units from a

use super::decoder::HwVideoDecoder;
use super::{
    DecodedFrame, DecoderConfig, DirectVideoOutput, VideoMetrics, VideoPixelFormat,
    VideoTextureTarget, AU_PTS_STEP,
};
use anyhow::{Context, Result};
use crossbeam_channel::{
    Receiver, Sender, TryRecvError, TrySendError, after, bounded, never, select, unbounded,
};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AU_QUEUE_CAP: usize = 8; // B429 burst headroom; original recovery still applies
const AU_QUEUE_FLOOR: usize = 1;
const PICTURE_POLL_INTERVAL: Duration = Duration::from_millis(1);
// Bounded extra polls only after a fresh AU; do not spin on reorder-held pictures.
const EMPTY_POLL_RETRIES: u8 = 0;

const BLANK_FRAME_FALLBACK_STREAK: u32 = 30;
const BLANK_FRAME_SAMPLE_BYTES: usize = 512;

fn output_looks_blank(target: VideoTextureTarget) -> bool {
    let len = (target.capacity as usize).min(BLANK_FRAME_SAMPLE_BYTES);
    if len == 0 {
        return false;
    }
    let sample = unsafe { std::slice::from_raw_parts(target.ptr as *const u8, len) };
    sample.iter().all(|&byte| byte == 0)
}

struct QueuedAccessUnit {
    data: Vec<u8>,
    enqueued_at: Instant,
    generation: u64,
}

enum DecoderCommand {
    Reset,
    Stop,
}

#[derive(Default)]
struct DecoderOutputState {
    latest_published_pts: u64,
    blank_streak: u32,
    blank_check_active: bool,
    picture_pending: bool,
    empty_retries: u8,
    retrying_empty: bool,
    // Bounded PTS -> (AU enqueue time, decoder submission start).
    pts_times: VecDeque<(u64, Instant, Instant)>,
}

pub struct VideoDecodeWorker {
    access_units: Sender<QueuedAccessUnit>,
    drop_oldest: Receiver<QueuedAccessUnit>,
    commands: Sender<DecoderCommand>,
    generation: Arc<AtomicU64>,
    metrics: Arc<VideoMetrics>,
    preferred_fps: u32,
    /// decode_errors already reported to the RTP side via take_decode_failure.
    acked_decode_errors: AtomicU64,
}

impl VideoDecodeWorker {
    /// Spawns the decode thread.
    pub fn spawn(
        config: DecoderConfig,
        direct_output: Arc<DirectVideoOutput>,
        latest_frame: Arc<Mutex<Option<(u64, DecodedFrame)>>>,
    ) -> Result<Self> {
        let preferred_fps = crate::gfn::stream_prefs::fps_value();
        let decoder =
            HwVideoDecoder::new(config).context("failed to create hardware H264 decoder")?;
        direct_output.decoder_ready.store(true, Ordering::Release);
        let (access_units, worker_access_units) = bounded(AU_QUEUE_CAP);
        let drop_oldest = worker_access_units.clone();
        let (commands, worker_commands) = unbounded();
        let generation = Arc::new(AtomicU64::new(0));
        let worker_generation = Arc::clone(&generation);
        let metrics = Arc::new(VideoMetrics::default());
        metrics.decoder_backend.store(decoder.backend_id(), Ordering::Release);
        metrics.decoder_rebuilds.fetch_add(1, Ordering::Relaxed);
        let worker_metrics = Arc::clone(&metrics);

        std::thread::Builder::new()
            .name("opennow-vita-video-decode".to_owned())
            .spawn(move || {
                crate::thread_affinity::pin_current_thread(
                    crate::thread_affinity::VitaCore::Media,
                    "video decode",
                );
                // decode is the latency-critical producer: outrank the UI thread on its core
                #[cfg(target_os = "vita")]
                unsafe {
                    sdl2::sys::SDL_SetThreadPriority(
                        sdl2::sys::SDL_ThreadPriority::SDL_THREAD_PRIORITY_HIGH,
                    );
                }
                run_decode_loop(
                    worker_access_units,
                    worker_commands,
                    worker_generation,
                    latest_frame,
                    decoder,
                    config,
                    direct_output,
                    worker_metrics,
                )
            })
            .context("failed to spawn video decode worker")?;

        Ok(Self {
            access_units,
            drop_oldest,
            commands,
            generation,
            metrics,
            preferred_fps,
            acked_decode_errors: AtomicU64::new(0),
        })
    }

    /// Live pipeline counters, for the on-screen diagnostic readout in `gfn::peer`.
    pub fn metrics(&self) -> Arc<VideoMetrics> {
        Arc::clone(&self.metrics)
    }

    pub fn submit_access_unit(
        &self,
        data: Vec<u8>,
        source_frame_duration_us: Option<u64>,
    ) -> bool {
        let source_fps = source_frame_duration_us
            .filter(|duration| *duration > 0)
            .map(|duration| 1_000_000 / duration)
            .unwrap_or(u64::from(self.preferred_fps));
        let extra_capacity = source_fps
            .saturating_sub(30)
            .min(25)
            .saturating_mul((AU_QUEUE_CAP - AU_QUEUE_FLOOR) as u64)
            .saturating_add(12)
            / 25;
        let pending_limit = AU_QUEUE_FLOOR + extra_capacity as usize;

        let access_unit = QueuedAccessUnit {
            data,
            enqueued_at: Instant::now(),
            generation: self.generation.load(Ordering::Acquire),
        };

        if self.access_units.len() >= pending_limit {
            self.metrics.queue_full.fetch_add(1, Ordering::Relaxed);
            match self.drop_oldest.try_recv() {
                Ok(_) | Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return false,
            }
        }

        match self.access_units.try_send(access_unit) {
            Ok(()) => {
                self.metrics.submitted.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Full(access_unit)) => {
                self.metrics.queue_full.fetch_add(1, Ordering::Relaxed);
                let _ = self.drop_oldest.try_recv();
                match self.access_units.try_send(access_unit) {
                    Ok(()) => {
                        self.metrics.submitted.fetch_add(1, Ordering::Relaxed);
                        true
                    }
                    Err(_) => false,
                }
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// Drops queued frames and **recreates the hardware decoder**.
    pub fn reset_decoder(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let _ = self.commands.send(DecoderCommand::Reset);
    }

    pub fn begin_resync(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// True once per batch of new decode errors since the last call.
    pub fn take_decode_failure(&self) -> bool {
        let errors = self.metrics.decode_errors.load(Ordering::Relaxed);
        self.acked_decode_errors.swap(errors, Ordering::Relaxed) != errors
    }
}

impl Drop for VideoDecodeWorker {
    fn drop(&mut self) {
        let _ = self.commands.send(DecoderCommand::Stop);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_decode_loop(
    access_units: Receiver<QueuedAccessUnit>,
    commands: Receiver<DecoderCommand>,
    generation: Arc<AtomicU64>,
    latest_frame: Arc<Mutex<Option<(u64, DecodedFrame)>>>,
    initial_decoder: HwVideoDecoder,
    config: DecoderConfig,
    direct_output: Arc<DirectVideoOutput>,
    metrics: Arc<VideoMetrics>,
) {
    let mut decoder = Some(initial_decoder);
    metrics.au_normalization_disabled.store(std::path::Path::new("ux0:/data/opennow/original-au").exists(), Ordering::Relaxed);
    crate::log_stream!("GV02 au_normalization={} ", !metrics.au_normalization_disabled.load(Ordering::Relaxed));
    let mut frame_id: u64 = 0;
    let mut output_state = DecoderOutputState {
        blank_check_active: true,
        ..DecoderOutputState::default()
    };

    loop {
        let picture_poll = if output_state.picture_pending {
            after(PICTURE_POLL_INTERVAL)
        } else {
            never()
        };

        select! {
            recv(commands) -> command => match command {
                Ok(DecoderCommand::Reset) => {
                    metrics.decoder_backend.store(0, Ordering::Release);
                    decoder = None;
                    output_state = DecoderOutputState {
                        blank_check_active: true,
                        ..DecoderOutputState::default()
                    };
                    continue;
                }
                Ok(DecoderCommand::Stop) | Err(_) => break,
            },
            recv(access_units) -> access_unit => {
                let Ok(access_unit) = access_unit else { break };
                submit_queued_access_unit(
                    &mut decoder,
                    config,
                    &generation,
                    &latest_frame,
                    &mut frame_id,
                    access_unit,
                    &direct_output,
                    &mut output_state,
                    &metrics,
                );
            },
            recv(picture_poll) -> _ => {
                drain_picture(
                    &mut decoder,
                    &latest_frame,
                    &mut frame_id,
                    &direct_output,
                    &mut output_state,
                    &metrics,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn submit_queued_access_unit(
    decoder: &mut Option<HwVideoDecoder>,
    config: DecoderConfig,
    generation: &AtomicU64,
    latest_frame: &Mutex<Option<(u64, DecodedFrame)>>,
    frame_id: &mut u64,
    mut access_unit: QueuedAccessUnit,
    direct_output: &DirectVideoOutput,
    output_state: &mut DecoderOutputState,
    metrics: &VideoMetrics,
) {
    if access_unit.generation != generation.load(Ordering::Acquire) {
        return;
    }

    if decoder.is_none() {
        metrics.decoder_rebuilds.fetch_add(1, Ordering::Relaxed);
        output_state.pts_times.clear();
        output_state.latest_published_pts = 0;
        match HwVideoDecoder::new(config) {
            Ok(new_decoder) => {
                metrics.decoder_backend.store(new_decoder.backend_id(), Ordering::Release);
                *decoder = Some(new_decoder);
            },
            Err(error) => {
                eprintln!("failed to recreate H264 decoder: {error:#}");
                return;
            }
        }
    }

    metrics.lab_queue.record(access_unit.enqueued_at.elapsed());
    if !metrics.au_normalization_disabled.load(Ordering::Relaxed) {
        match super::au_normalize::normalize(&mut access_unit.data) {
            super::au_normalize::Normalized::Applied => { metrics.au_normalized.fetch_add(1, Ordering::Relaxed); },
            super::au_normalize::Normalized::Bypassed => { metrics.au_bypassed.fetch_add(1, Ordering::Relaxed); },
        }
    }
    let submit_started = Instant::now();
    let submit_result = catch_unwind(AssertUnwindSafe(|| {
        decoder
            .as_mut()
            .expect("decoder recreated above")
            .submit_access_unit(&access_unit.data)
    }));
    let submit_elapsed = submit_started.elapsed();
    metrics.decode_us.fetch_add(submit_elapsed.as_micros() as u64, Ordering::Relaxed);
    metrics.decode_calls.fetch_add(1, Ordering::Relaxed);
    metrics.lab_submit.record(submit_elapsed);

    match submit_result {
        Ok(Ok(())) => {
            if let Some(d) = decoder.as_ref() {
                let pts = d.submitted_sequence().saturating_mul(AU_PTS_STEP);
                if output_state.pts_times.len() >= 64 { output_state.pts_times.pop_front(); }
                output_state.pts_times.push_back((pts, access_unit.enqueued_at, submit_started));
            }
            output_state.picture_pending = true;
            output_state.empty_retries = EMPTY_POLL_RETRIES;
            output_state.retrying_empty = false;
        }
        Ok(Err(error)) => {
            eprintln!("H264 AU submit error, recreating decoder: {error:#}");
            if !metrics.au_normalization_disabled.swap(true, Ordering::Relaxed) { crate::log_stream!("GV02 disabled AU normalization after decoder error"); }
            metrics.decode_errors.fetch_add(1, Ordering::Relaxed);
            metrics.decoder_backend.store(0, Ordering::Release);
            *decoder = None;
            output_state.picture_pending = false;
            return;
        }
        Err(_) => {
            eprintln!("H264 decoder panicked on submit; recreating on next frame");
            if !metrics.au_normalization_disabled.swap(true, Ordering::Relaxed) { crate::log_stream!("GV02 disabled AU normalization after decoder error"); }
            metrics.decode_errors.fetch_add(1, Ordering::Relaxed);
            metrics.decoder_backend.store(0, Ordering::Release);
            *decoder = None;
            output_state.picture_pending = false;
            return;
        }
    }

    if access_unit.generation != generation.load(Ordering::Acquire) {
        return;
    }

    drain_picture(
        decoder,
        latest_frame,
        frame_id,
        direct_output,
        output_state,
        metrics,
    );
}

fn drain_picture(
    decoder: &mut Option<HwVideoDecoder>,
    latest_frame: &Mutex<Option<(u64, DecodedFrame)>>,
    frame_id: &mut u64,
    direct_output: &DirectVideoOutput,
    output_state: &mut DecoderOutputState,
    metrics: &VideoMetrics,
) {
    let Some(decoder_instance) = decoder.as_mut() else {
        output_state.picture_pending = false;
        return;
    };
    if decoder_instance.submitted_sequence() == 0 {
        output_state.picture_pending = false;
        return;
    }

    if direct_output.pixel_format().is_none() { return; }

    let target_started = Instant::now();
    let target = direct_output.try_lock_decode_target();
    let target_elapsed = target_started.elapsed();
    metrics.lab_target.record(target_elapsed);
    let Some(direct_target) = target else {
        metrics.target_stalls.fetch_add(1, Ordering::Relaxed);
        output_state.picture_pending = true;
        return;
    };
    let pixel_format = direct_target.format();
    metrics.target_wait_us.fetch_add(target_elapsed.as_micros() as u64, Ordering::Relaxed);
    metrics.target_wait_calls.fetch_add(1, Ordering::Relaxed);

    let retry = output_state.retrying_empty;
    if retry { metrics.retry_polls.fetch_add(1, Ordering::Relaxed); }
    let picture_started = Instant::now();
    let picture_result = catch_unwind(AssertUnwindSafe(|| {
        decoder_instance.get_picture(direct_target.target(), pixel_format)
    }));

    let picture_elapsed = picture_started.elapsed();
    metrics.lab_picture.record(picture_elapsed);
    match picture_result {
        Ok(Ok(Some(returned_pts))) => {
            metrics.lab_picture_ready.record(picture_elapsed);
            if retry { metrics.retry_hits.fetch_add(1, Ordering::Relaxed); }
            output_state.retrying_empty = false;
            if output_state.blank_check_active
                && matches!(
                    pixel_format,
                    VideoPixelFormat::Bgr565 | VideoPixelFormat::Rgba8888 | VideoPixelFormat::Nv12
                )
            {
                if output_looks_blank(direct_target.target()) {
                    output_state.blank_streak += 1;
                    if output_state.blank_streak >= BLANK_FRAME_FALLBACK_STREAK {
                        eprintln!(
                            "{pixel_format:?} decoded {BLANK_FRAME_FALLBACK_STREAK} frames in a \
                             row with blank output (Vita3K-style HLE gap); requesting Iyuv fallback"
                        );
                        direct_output.request_format_fallback();
                        output_state.blank_streak = 0;
                        output_state.blank_check_active = false;
                    }
                } else {
                    output_state.blank_streak = 0;
                    output_state.blank_check_active = false;
                }
            }

            if returned_pts <= output_state.latest_published_pts
                && output_state.latest_published_pts != 0
            {
                drop(direct_target);
                metrics.no_frame.fetch_add(1, Ordering::Relaxed);
                output_state.picture_pending = true;
                return;
            }
            output_state.latest_published_pts = returned_pts;
            let actual_pts = decoder_instance.lab_picture_pts();
            if let Some(pts) = actual_pts {
                let distance = decoder_instance.submitted_sequence().saturating_sub(pts / AU_PTS_STEP);
                // Histogram uses integer microseconds as a generic bucket; encode 1 AU as 1000us.
                metrics.lab_pts_distance.record(Duration::from_millis(distance));
            }
            let matched = actual_pts.and_then(|actual| output_state.pts_times.iter().position(|(pts, _, _)| *pts == actual))
                .and_then(|i| output_state.pts_times.remove(i));
            let au_at = matched.map(|(_, au_at, submitted_at)| {
                metrics.lab_decoder_age.record(submitted_at.elapsed());
                au_at
            });
            if au_at.is_none() { metrics.lab_unmatched.fetch_add(1, Ordering::Relaxed); }
            let (texture_index, generation) = direct_target.publish(au_at);
            *frame_id += 1;
            if let Ok(mut slot) = latest_frame.lock() {
                *slot = Some((
                    *frame_id,
                    DecodedFrame {
                        texture_index,
                        generation,
                    },
                ));
            }
            direct_output.frame_ready.notify_one();
            output_state.picture_pending = true;
        }
        Ok(Ok(None)) => {
            metrics.no_frame.fetch_add(1, Ordering::Relaxed);
            if decoder_instance.supports_picture_poll() && output_state.empty_retries > 0 && !output_state.pts_times.is_empty() {
                output_state.empty_retries -= 1;
                output_state.retrying_empty = true;
                output_state.picture_pending = true;
            } else {
                output_state.retrying_empty = false;
                output_state.picture_pending = false;
            }
        }
        Ok(Err(error)) => {
            eprintln!("H264 get_picture error, recreating decoder: {error:#}");
            if !metrics.au_normalization_disabled.swap(true, Ordering::Relaxed) { crate::log_stream!("GV02 disabled AU normalization after decoder error"); }
            metrics.decode_errors.fetch_add(1, Ordering::Relaxed);
            metrics.decoder_backend.store(0, Ordering::Release);
            *decoder = None;
            output_state.picture_pending = false;
        }
        Err(_) => {
            eprintln!("H264 decoder panicked on get_picture; recreating on next frame");
            if !metrics.au_normalization_disabled.swap(true, Ordering::Relaxed) { crate::log_stream!("GV02 disabled AU normalization after decoder error"); }
            metrics.decode_errors.fetch_add(1, Ordering::Relaxed);
            metrics.decoder_backend.store(0, Ordering::Release);
            *decoder = None;
            output_state.picture_pending = false;
        }
    }
}
