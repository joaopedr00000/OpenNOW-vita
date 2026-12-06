// Adapted from green-vita (MPL-2.0, https://github.com/Day-OS/green-vita)
// src/streaming/video/mod.rs - the decoder/render-thread synchronization for the direct
// video-texture path, plus the hardware decoder pieces in the submodules.
// See THIRD_PARTY_NOTICES.md.

mod decoder;
mod au_normalize;
#[cfg(target_os = "vita")]
mod memory;
mod worker;
pub mod lab;

#[cfg(target_os = "vita")]
pub use memory::reserve_decoder_cdram;
pub use worker::VideoDecodeWorker;

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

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

const MAX_PENDING_TEXTURE_WAIT: Duration = Duration::from_millis(34);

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
    targets: Option<[VideoTextureTarget; VIDEO_TEXTURE_COUNT]>,
    displayed: Option<usize>,
    /// Decoded and waiting to be shown. Newest-wins rather than a queue: an undisplayed frame that
    /// has already been superseded is worth less than the latency a queue would add.
    pending: Option<(usize, u64)>,
    pending_published_at: Option<Instant>,
    pending_au_at: Option<Instant>,
    replaced: u64,
    /// Handed out to the decode thread and being written into right now.
    writing: Option<usize>,
    next_generation: u64,
}

impl DirectVideoOutputState {
    /// The first texture nobody is displaying, holding for display, or writing into.
    fn free_slot(&self) -> Option<usize> {
        (0..VIDEO_TEXTURE_COUNT).find(|index| {
            self.displayed != Some(*index)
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
    pub presented_repeat: AtomicU64,
    pub lab_present_interval: lab::LabTiming,
}

impl DirectVideoOutput {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            state: Mutex::new(DirectVideoOutputState {
                targets: None,
                displayed: None,
                pending: None,
                pending_published_at: None,
                pending_au_at: None,
                replaced: 0,
                writing: None,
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
            presented_repeat: AtomicU64::new(0),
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

    pub fn set_targets(&self, targets: [VideoTextureTarget; VIDEO_TEXTURE_COUNT]) {
        if let Ok(mut state) = self.state.lock() {
            state.targets = Some(targets);
            state.displayed = None;
            state.pending = None;
            state.pending_published_at = None;
            state.pending_au_at = None;
            state.writing = None;
        }
    }

    pub fn clear_targets(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.targets = None;
            state.displayed = None;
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
        let (index, generation) = state.pending?;
        let published_at = state.pending_published_at.take()?;
        let au_at = state.pending_au_at.take();
        state.displayed = Some(index);
        state.pending = None;
        drop(state);
        self.lab_select.record(published_at.elapsed());
        self.frame_displayed.notify_one();
        Some((index, generation, published_at, au_at))
    }

    pub fn has_pending(&self) -> bool {
        self.state.try_lock().map(|state| state.pending.is_some()).unwrap_or(false)
    }

    pub fn take_replaced(&self) -> u64 {
        self.state.lock().map(|mut state| std::mem::take(&mut state.replaced)).unwrap_or(0)
    }

    /// Blocks (bounded by `MAX_PENDING_TEXTURE_WAIT`) until a texture is free to write into.
    #[allow(dead_code)]
    pub fn lock_decode_target(
        &self,
        stalls: &AtomicU64,
    ) -> Option<DirectVideoTargetGuard<'_>> {
        let mut state = self.state.lock().ok()?;
        if state.free_slot().is_none() {
            let (waited_state, timeout) = self
                .frame_displayed
                .wait_timeout_while(state, MAX_PENDING_TEXTURE_WAIT, |state| {
                    state.targets.is_some() && state.free_slot().is_none()
                })
                .ok()?;
            if timeout.timed_out() {
                stalls.fetch_add(1, Ordering::Relaxed);
            }
            state = waited_state;
        }
        let targets = state.targets?;
        // On timeout there is still no free slot, so fall back to overwriting the undisplayed
        // pending frame - dropping a decoded frame beats dropping an access unit, which would cost
        // reference frames and force a resync.
        let index = match state.free_slot() {
            Some(index) => index,
            None => state.pending.map(|(index, _)| index)?,
        };
        state.writing = Some(index);
        Some(DirectVideoTargetGuard {
            state,
            target: targets[index],
            index,
            published: false,
        })
    }

    pub fn try_lock_decode_target(&self) -> Option<DirectVideoTargetGuard<'_>> {
        let mut state = self.state.lock().ok()?;
        let targets = state.targets?;
        let index = state.free_slot()?;
        state.writing = Some(index);
        Some(DirectVideoTargetGuard {
            state,
            target: targets[index],
            index,
            published: false,
        })
    }
}

pub struct DirectVideoTargetGuard<'a> {
    state: MutexGuard<'a, DirectVideoOutputState>,
    target: VideoTextureTarget,
    index: usize,
    published: bool,
}

impl Drop for DirectVideoTargetGuard<'_> {
    fn drop(&mut self) {
        // The decode path abandons a guard without publishing whenever the access unit turns out
        // to be stale. Releasing the slot here keeps that from permanently retiring a texture.
        if !self.published {
            self.state.writing = None;
        }
    }
}

impl DirectVideoTargetGuard<'_> {
    pub fn target(&self) -> VideoTextureTarget {
        self.target
    }

    pub fn publish(mut self, au_at: Option<Instant>) -> (usize, u64) {
        self.state.next_generation = self.state.next_generation.wrapping_add(1);
        let generation = self.state.next_generation;
        if self.state.pending.is_some() {
            self.state.replaced = self.state.replaced.saturating_add(1);
        }
        self.state.pending = Some((self.index, generation));
        self.state.pending_au_at = au_at;
        self.state.pending_published_at = Some(Instant::now());
        self.state.writing = None;
        self.published = true;
        (self.index, generation)
    }
}

/// Counters for every place a frame can be lost between RTP and the screen.
#[derive(Default)]
pub struct VideoMetrics {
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
