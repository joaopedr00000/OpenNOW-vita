// Adapted from green-vita (MPL-2.0, https://github.com/Day-OS/green-vita)
// src/streaming/video/mod.rs - the decoder/render-thread synchronization for the direct
// video-texture path, plus the hardware decoder pieces in the submodules.
// See THIRD_PARTY_NOTICES.md.

mod decoder;
mod au_normalize;
#[cfg(target_os = "vita")]
mod memory;
mod worker;
mod timing;
pub mod lab;

#[cfg(target_os = "vita")]
pub use memory::reserve_decoder_cdram;
pub use worker::VideoDecodeWorker;

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

/// How many reference frames the Vita's hardware decoder is initialized to retain.
pub const AVCDEC_NUM_REF_FRAMES: u32 = 1;

#[allow(dead_code)] // used by Vita Internal decoder path (`cfg(target_os = "vita")`)
pub const AU_PTS_STEP: u64 = 1500;

/// Pixel format negotiated between the render thread (which knows what SDL texture formats the
/// platform supports) and the decoder (which asks sceAvcdec for matching output).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VideoPixelFormat {
    Bgr565,
    Iyuv,
    Rgba8888,
    Nv12,
}

/// How many textures the decoder and the render thread pass between them.
///
/// Two is the intuitive answer - one on screen, one being drawn - but it makes the handoff
/// lock-step: with both slots occupied the decoder has nowhere to write and parks until the
/// shell's next iteration hands one back. Measured on hardware that was 14.5 ms of waiting per
/// 2.8 ms of decoding. The third texture is the slack that lets the decoder keep working while
/// one frame is displayed and another waits its turn; it costs ~1 MiB.
pub const VIDEO_TEXTURE_COUNT: usize = 3;

/// One SDL streaming texture's writable memory, registered by the shell (`shell::surface`).
#[derive(Clone, Copy)]
pub struct VideoTextureTarget {
    pub ptr: usize,
    pub pitch: u32,
    pub capacity: u32,
}

struct DirectVideoOutputState {
    targets: Option<Vec<VideoTextureTarget>>,
    retired_texture:Option<usize>,
    displayed: Option<usize>,
    previous_displayed: Option<usize>,
    /// Decoded and waiting to be shown. Newest-wins rather than a queue: an undisplayed frame that
    /// has already been superseded is worth less than the latency a queue would add.
    pending: Option<(usize, u64)>,
    pending_published_at: Option<Instant>,
    pending_au_at: Option<Instant>,
    replaced: u64,
    /// Handed out to the decode thread and being written into right now.
    writing: Option<usize>,
    retiring: bool,
    next_generation: u64,
}

impl DirectVideoOutputState {
    /// The first texture nobody is displaying, holding for display, or writing into.
    fn free_slot(&self) -> Option<usize> {
        (0..self.targets.as_ref().map_or(0,|targets|targets.len())).find(|index| {
            self.displayed != Some(*index)
                && self.previous_displayed != Some(*index)
                && self.retired_texture != Some(*index)
                && self.pending.map(|(slot, _)| slot) != Some(*index)
                && self.writing != Some(*index)
        })
    }
}

/// Synchronizes the frame-producer thread with the two SDL/GXM textures owned by the render
/// thread.
pub struct DirectVideoOutput {
    state: Mutex<DirectVideoOutputState>,
    frame_displayed: Condvar,
    pub decoder_ready: AtomicBool,
    pixel_format: AtomicU8,
    /// Set by the decode thread when Bgr565 keeps decoding "successfully" but the output is
    /// suspiciously blank - Vita3K's HLE AVCDEC silently zeroes RGB565 output instead of erroring
    /// (see `worker::BLANK_FRAME_FALLBACK_STREAK`), so a decode error is not a reliable signal
    /// there.
    format_fallback_requested: AtomicBool,
    pub width: u32,
    pub height: u32,
    pub lab_select: lab::LabTiming,
    pub lab_present: lab::LabTiming,
    pub lab_pipeline: lab::LabTiming,
    pub frame_ready: tokio::sync::Notify,
    pub lab_profile: AtomicU8,
    pub presented_unique: AtomicU64,
    pub gv16_under15: AtomicU64,
    pub presented_repeat: AtomicU64,
    pub direct_wakes: AtomicU64,
    pub lab_present_interval: lab::LabTiming,
}

impl DirectVideoOutput {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            state: Mutex::new(DirectVideoOutputState {
                targets: None,
                retired_texture:None,
                displayed: None,
                previous_displayed: None,
                pending: None,
                pending_published_at: None,
                pending_au_at: None,
                replaced: 0,
                writing: None,
                retiring: false,
                next_generation: 0,
            }),
            frame_displayed: Condvar::new(),
            decoder_ready: AtomicBool::new(false),
            pixel_format: AtomicU8::new(0),
            format_fallback_requested: AtomicBool::new(false),
            width,
            height,
            lab_select: lab::LabTiming::default(),
            lab_present: lab::LabTiming::default(),
            lab_pipeline: lab::LabTiming::default(),
            frame_ready: tokio::sync::Notify::new(),
            lab_profile: AtomicU8::new(lab::WAKE | lab::DRAIN),
            presented_unique: AtomicU64::new(0),
            gv16_under15: AtomicU64::new(0),
            presented_repeat: AtomicU64::new(0),
            direct_wakes: AtomicU64::new(0),
            lab_present_interval: lab::LabTiming::default(),
        }
    }

    /// Called by the decode thread once it's confident Bgr565 isn't actually working here (see
    /// `worker::BLANK_FRAME_FALLBACK_STREAK`).
    pub fn request_format_fallback(&self) {
        self.format_fallback_requested.store(true, Ordering::Release);
    }

    /// Polled once per frame by the render thread; clears the flag on read.
    pub fn take_format_fallback_request(&self) -> bool {
        self.format_fallback_requested.swap(false, Ordering::AcqRel)
    }

    pub fn set_pixel_format(&self, format: VideoPixelFormat) {
        let value = match format {
            VideoPixelFormat::Bgr565 => 1,
            VideoPixelFormat::Iyuv => 2,
            VideoPixelFormat::Rgba8888 => 3,
            VideoPixelFormat::Nv12 => 4,
        };
        self.pixel_format.store(value, Ordering::Release);
    }

    pub fn pixel_format(&self) -> Option<VideoPixelFormat> {
        match self.pixel_format.load(Ordering::Acquire) {
            1 => Some(VideoPixelFormat::Bgr565),
            2 => Some(VideoPixelFormat::Iyuv),
            3 => Some(VideoPixelFormat::Rgba8888),
            4 => Some(VideoPixelFormat::Nv12),
            _ => None,
        }
    }

    pub fn set_targets(&self, targets: Vec<VideoTextureTarget>) {
        if let Ok(mut state) = self.state.lock() {
            state.retiring = true;
            let mut state = self.frame_displayed.wait_while(state, |s| s.writing.is_some()).unwrap_or_else(|e|e.into_inner());
            state.targets = Some(targets);
            state.retiring = false;
            state.displayed = None;
            state.previous_displayed = None;
            state.retired_texture=None;
            state.pending = None;
            state.pending_published_at = None;
            state.pending_au_at = None;
            state.writing = None;
        }
    }

    pub fn clear_targets(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.retiring = true;
            let mut state = self.frame_displayed.wait_while(state, |s| s.writing.is_some()).unwrap_or_else(|e|e.into_inner());
            state.targets = None;
            state.retiring = false;
            state.displayed = None;
            state.previous_displayed = None;
            state.retired_texture=None;
            state.pending = None;
            state.pending_published_at = None;
            state.pending_au_at = None;
            state.writing = None;
        }
        self.frame_displayed.notify_all();
    }

    /// Claim only the exact pending generation; never select a superseded texture.
    pub fn claim_latest(&self) -> Option<(usize, u64, Instant, Option<Instant>)> {
        // Do not stall the render thread behind a hardware picture retrieval.
        let mut state = self.state.try_lock().ok()?;
        if state.retiring || state.targets.is_none() { return None; }
        if state.previous_displayed.is_some(){return None;}
        let (index, generation) = state.pending?;
        let published_at = state.pending_published_at.take()?;
        let au_at = state.pending_au_at.take();
        state.previous_displayed = state.displayed;
        state.displayed = Some(index);
        state.pending = None;
        drop(state);
        self.lab_select.record(published_at.elapsed());
        self.frame_displayed.notify_one();
        Some((index, generation, published_at, au_at))
    }

    /// Keep the previous texture reserved until SDL present returns. This is
    /// a CPU-side lifetime guard, not proof of GPU scanout completion.
    pub fn finish_present(&self){
        if let Ok(mut s)=self.state.lock(){
            let previous=s.previous_displayed.take();
            s.retired_texture=if crate::gv15_lab::texture_guard(){previous}else{None};
        }
        self.frame_displayed.notify_all();
    }

    /// Discard unpublished output from a failed generation, not the displayed texture.
    pub fn discard_pending(&self){
        if let Ok(mut state)=self.state.lock(){
            state.pending=None;state.pending_published_at=None;state.pending_au_at=None;
        }
        self.frame_displayed.notify_all();
    }

    pub fn has_pending(&self) -> bool {
        self.state.try_lock().map(|state| !state.retiring && state.pending.is_some()).unwrap_or(false)
    }

    pub fn take_replaced(&self) -> u64 {
        self.state.lock().map(|mut state| std::mem::take(&mut state.replaced)).unwrap_or(0)
    }

    // B429: reserve while locked, then release the mutex during AVCDEC.
    // Teardown waits for the reservation; pending/displayed slots are never written.
    pub fn try_lock_decode_target(&self) -> Option<DirectVideoTargetGuard<'_>> {
        let mut state = self.state.try_lock().ok()?;
        if state.retiring || state.writing.is_some() { return None; }
        let index = state.free_slot()?;
        let target=*state.targets.as_ref()?.get(index)?;
        let format = self.pixel_format()?;
        state.writing = Some(index);
        drop(state);
        Some(DirectVideoTargetGuard { output:self, target, index, format, active:true })
    }
}
pub struct DirectVideoTargetGuard<'a> {
    output: &'a DirectVideoOutput,
    target: VideoTextureTarget,
    index: usize,
    format: VideoPixelFormat,
    active: bool,
}
impl Drop for DirectVideoTargetGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut state=self.output.state.lock().unwrap_or_else(|e|e.into_inner());
            debug_assert_eq!(state.writing,Some(self.index));
            state.writing=None;
            drop(state);
            self.output.frame_displayed.notify_all();
        }
    }
}
impl DirectVideoTargetGuard<'_> {
    pub fn target(&self) -> VideoTextureTarget { self.target }
    pub fn format(&self) -> VideoPixelFormat { self.format }
    pub fn publish(mut self, au_at: Option<Instant>) -> (usize, u64) {
        let mut state=self.output.state.lock().unwrap_or_else(|e|e.into_inner());
        debug_assert_eq!(state.writing,Some(self.index));
        state.next_generation=state.next_generation.wrapping_add(1);
        let generation=state.next_generation;
        if !state.retiring {
            if state.pending.is_some() { state.replaced=state.replaced.saturating_add(1); }
            state.pending=Some((self.index,generation));
            state.pending_au_at=au_at;
            state.pending_published_at=Some(Instant::now());
        }
        state.writing=None;
        self.active=false;
        drop(state);
        self.output.frame_displayed.notify_all();
        self.output.frame_ready.notify_one();
        (self.index,generation)
    }
}

/// Counters for every place a frame can be lost between RTP and the screen.
#[derive(Default)]
pub struct VideoMetrics {
    // Actual successfully created decoder, not the requested preference.
    // 0 = unavailable, 1 = public, 2 = internal.
    pub decoder_backend: AtomicU8,
    pub public_pulls: AtomicU64,
    pub public_pull_hits: AtomicU64,
    pub public_pull_faults: AtomicU64,
    pub public_pull_skipped: AtomicU64,
    pub public_paced_us: AtomicU64,
    pub public_recovery: AtomicU64,
    pub public_unknown_pts: AtomicU64,
    pub public_target_misses: AtomicU64,
    pub gv08_feed_saved_us: AtomicU64,
    pub gv08_feed_accelerated: AtomicU64,
    pub gv08_fast_pulls: AtomicU64,
    pub gv08_fast_hits: AtomicU64,
    pub gv09_internal_submit_n: AtomicU64,
    pub gv09_internal_submit_us: AtomicU64,
    pub gv09_internal_get_n: AtomicU64,
    pub gv09_internal_get_us: AtomicU64,
    pub gv10_drain_calls: AtomicU64,
    pub gv10_drain_hits: AtomicU64,
    pub gv10_drain_empty: AtomicU64,
    pub gv10_drain_faults: AtomicU64,
    pub gv10_drain_target_busy: AtomicU64,
    pub gv13_recovery_requests: AtomicU64,
    pub gv13_queue_purged: AtomicU64,
    pub gv13_stale_pictures: AtomicU64,
    pub gv16_probe_calls: AtomicU64,
    pub gv16_probe_hits: AtomicU64,
    pub gv16_probe_unmatched: AtomicU64,
    pub gv16_reused: AtomicU64,
    pub gv17_checked: AtomicU64,
    pub gv17_abs_error: AtomicU64,
    pub gv17_flat: AtomicU64,
    pub gv17_mismatch: AtomicU64,
    pub gv17_same_au: AtomicU64,
    pub gv13_stale_queue: AtomicU64,
    pub gv13_blocked_aus: AtomicU64,
    /// Access units accepted into the decode queue.
    pub submitted: AtomicU64,
    /// Access units rejected because the queue was already full - i.e.
    pub queue_full: AtomicU64,
    pub decode_calls: AtomicU64,
    pub decode_us: AtomicU64,
    /// Decoder consumed the access unit but produced no picture (needs more data).
    pub no_frame: AtomicU64,
    /// Decode returned an error (or panicked); each one forces a decoder rebuild.
    pub decode_errors: AtomicU64,
    pub decoder_rebuilds: AtomicU64,
    pub target_stalls: AtomicU64,
    ///
    pub target_wait_us: AtomicU64,
    pub target_wait_calls: AtomicU64,
    pub lab_queue: lab::LabTiming,
    pub lab_submit: lab::LabTiming,
    pub lab_picture: lab::LabTiming,
    pub lab_picture_ready: lab::LabTiming,
    pub lab_target: lab::LabTiming,
    pub lab_decoder_age: lab::LabTiming,
    pub lab_unmatched: AtomicU64,
    pub retry_polls: AtomicU64,
    pub retry_hits: AtomicU64,
    pub au_normalized: AtomicU64,
    pub au_bypassed: AtomicU64,
    pub au_normalization_disabled: AtomicBool,
    pub lab_pts_distance: lab::LabTiming,
}

#[derive(Clone, Copy)]
pub struct DecodedFrame {
    pub texture_index: usize,
    pub generation: u64,
}

#[derive(Clone, Copy)]
pub struct DecoderConfig {
    pub decode_width: u32,
    pub decode_height: u32,
    pub output_width: u32,
    pub output_height: u32,
}
