// Direct-texture video path adapted from green-vita (MPL-2.0,
// https://github.com/Day-OS/green-vita) src/shell/surface.rs. See THIRD_PARTY_NOTICES.md.

use crate::gfn::peer::PeerEngine;
use crate::shell::egui_painter::{PaintStats, SdlEguiPainter};
use crate::streaming::video::{
    DirectVideoOutput, VIDEO_TEXTURE_COUNT, VideoPixelFormat, VideoTextureTarget,
};
use anyhow::{Context, Result};
use sdl2::pixels::PixelFormatEnum;
use sdl2::render::{Canvas, Texture};
use sdl2::video::Window;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[derive(Default, Clone, Copy)]
pub struct FramePaintStats {
    pub texture_apply_secs: f64,
    pub geometry_secs: f64,
    pub present_secs: f64,
    pub draw_calls: u32,
    pub textures_uploaded: u32,
    pub vertices_drawn: u32,
}

pub const WIDTH: u32 = 960;
pub const HEIGHT: u32 = 544;

/// Owns the SDL window/canvas, the egui painter, and the two streaming BGR565 video textures that
/// the frame producer (`gfn::peer`) writes into directly - the video never round-trips through
/// egui, which is what keeps the Vita inside its VRAM budget.
pub struct VitaSurface {
    canvas: Canvas<Window>,
    video_textures: Option<Vec<Texture>>,
    displayed_video_texture: Option<usize>,
    direct_video_output: Option<Arc<DirectVideoOutput>>,
    video_width: u32,
    video_height: u32,
    last_frame_id: u64,
    selected_timing: Option<(std::time::Instant, Option<std::time::Instant>)>,
    last_unique_present: Option<std::time::Instant>,
    egui_painter: SdlEguiPainter,
    /// Set once the decode thread reports Bgr565 is producing blank frames (Vita3K's HLE AVCDEC
    /// gap - see `streaming::video::worker::BLANK_FRAME_FALLBACK_STREAK`).
    force_iyuv: bool,
}

impl VitaSurface {
    pub fn new(video: &sdl2::VideoSubsystem) -> Result<Self> {
        sdl2::hint::set("SDL_RENDER_SCALE_QUALITY", "1");

        let window = video
            .window("OpenNOW Vita", WIDTH, HEIGHT)
            .position_centered()
            .build()
            .context("failed to create SDL Vita window")?;
        let mut canvas = window
            .into_canvas()
            .accelerated()
            .build()
            .map_err(anyhow::Error::msg)
            .context("failed to create SDL Vita renderer")?;
        canvas
            .set_logical_size(WIDTH, HEIGHT)
            .map_err(anyhow::Error::msg)
            .context("failed to set Vita logical render size")?;

        Ok(Self {
            canvas,
            video_textures: None,
            displayed_video_texture: None,
            direct_video_output: None,
            video_width: 0,
            video_height: 0,
            last_frame_id: 0,
            selected_timing: None,
            last_unique_present: None,
            egui_painter: SdlEguiPainter::default(),
            force_iyuv: false,
        })
    }

    /// Where the video quad lands on screen - accounts for letterboxing, see `fit_rect`.
    fn video_rect(&self) -> sdl2::rect::Rect {
        Self::fit_rect(self.video_width, self.video_height, WIDTH, HEIGHT)
    }

    /// Registers/releases the direct video textures as streaming starts/stops and flips to the
    /// most recently published frame.
    pub fn sync_video_frame(
        &mut self,
        streaming: Option<&PeerEngine>,
        latest_video: Option<&(u64, crate::streaming::video::DecodedFrame)>,
    ) -> Result<()> {
        let Some(streaming) = streaming else {
            self.detach_direct_video_output();
            return Ok(());
        };
        if !self.force_iyuv
            && let Some(output) = &self.direct_video_output
            && output.take_format_fallback_request()
        {
            self.force_iyuv = true;
            self.detach_direct_video_output();
        }
        self.ensure_direct_video_output(streaming)?;

        let _ = latest_video;
        self.claim_pending()
    }

    pub fn has_selected_video(&self) -> bool { self.selected_timing.is_some() }
    pub fn claim_pending(&mut self) -> Result<()> {
        if self.selected_timing.is_some() { return Ok(()); }
        let Some(output) = &self.direct_video_output else { return Ok(()); };
        let Some((index, generation, published_at, au_at)) = output.claim_latest() else { return Ok(()); };
        if self.video_textures.as_ref().is_none_or(|textures|index>=textures.len()) { anyhow::bail!("invalid texture index {index}"); }
        self.selected_timing = Some((published_at, au_at));
        self.displayed_video_texture = Some(index);
        self.last_frame_id = generation;
        Ok(())
    }

    fn ensure_direct_video_output(&mut self, streaming: &PeerEngine) -> Result<()> {
        self.attach_output(streaming.direct_video_output())
    }
    pub(crate) fn attach_output(&mut self,output:Arc<DirectVideoOutput>)->Result<()> {
        let output_is_current = self
            .direct_video_output
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &output));
        if !output_is_current && self.direct_video_output.is_some() {
            self.detach_direct_video_output();
        }
        if !output.decoder_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        if output_is_current && self.video_textures.is_some() {
            return Ok(());
        }

        self.detach_direct_video_output();
        let (width, height) = (output.width, output.height);
        let force_iyuv = self.force_iyuv;
        let mut format = VideoPixelFormat::Bgr565;
        let profile=crate::gv15_lab::profile();
        let texture_count=crate::gv15_lab::texture_count(if profile.texture(){VIDEO_TEXTURE_COUNT+1}else{VIDEO_TEXTURE_COUNT});
        let create_targets = |pixel_format: PixelFormatEnum| -> Result<Vec<Texture>> {
            let create_one = || {
                self.canvas
                    .create_texture_streaming(pixel_format, width, height)
                    .map_err(anyhow::Error::msg)
                    .with_context(|| format!("failed to create {pixel_format:?} video texture"))
            };
            (0..texture_count).map(|_|create_one()).collect()
        };
        // B437 stable RGB565 baseline. Keep direct NV12 available as an A/B test.
        let prefer_nv12=profile==crate::gv15_lab::Profile::Nv12;
        let force_rgb565 = !force_iyuv && !prefer_nv12;
        crate::log_stream!("GV12 image_profile={} force_iyuv={force_iyuv}",if force_rgb565{"stable_bgr565"}else{"legacy_format_selection"});
        let want_32_bit = !force_rgb565 && crate::gfn::stream_prefs::color_depth()
            == crate::gfn::stream_prefs::ColorDepth::ThirtyTwoBit;
        // NV12 first: the decoder skips RGB conversion and the GPU does colour + scaling
        // (turbo-green-vita measured this as its biggest decode-throughput win)
        let nv12 = (!force_rgb565 && !force_iyuv
            && self.canvas.info().texture_formats.contains(&PixelFormatEnum::NV12))
        .then(|| create_targets(PixelFormatEnum::NV12))
        .transpose()
        .unwrap_or_else(|error| {
            eprintln!("NV12 video textures unavailable ({error:#}); using RGB");
            None
        });
        let mut textures = if let Some(textures) = nv12 {
            unsafe {
                sdl2::sys::SDL_SetYUVConversionMode(
                    sdl2::sys::SDL_YUV_CONVERSION_MODE::SDL_YUV_CONVERSION_BT709,
                );
            }
            format = VideoPixelFormat::Nv12;
            let mut textures = textures;
            let luma = (width * height) as usize;
            let mut neutral = vec![128u8; luma * 3 / 2];
            neutral[..luma].fill(16);
            for texture in &mut textures { texture.update(None, &neutral, width as usize).map_err(anyhow::Error::msg).context("initialize NV12 texture")?; }
            textures
        } else if force_iyuv {
            format = VideoPixelFormat::Iyuv;
            create_targets(PixelFormatEnum::IYUV)?
        } else {
            let thirty_two = want_32_bit
                .then(|| create_targets(PixelFormatEnum::ABGR8888))
                .transpose()
                .unwrap_or_else(|error| {
                    eprintln!("ABGR8888 video textures unavailable ({error:#}); using BGR565");
                    None
                });
            match thirty_two {
                Some(textures) => {
                    format = VideoPixelFormat::Rgba8888;
                    textures
                }
                None => match create_targets(PixelFormatEnum::BGR565) {
                    Ok(textures) => textures,
                    Err(error) => {
                        eprintln!("BGR565 video textures unavailable ({error:#}); using IYUV");
                        format = VideoPixelFormat::Iyuv;
                        create_targets(PixelFormatEnum::IYUV)?
                    }
                },
            }
        };
        let record_targets =
            |textures: &mut [Texture]| -> Result<Vec<VideoTextureTarget>> {
                let mut targets = vec![VideoTextureTarget {
                    ptr: 0,
                    pitch: 0,
                    capacity: 0,
                }; textures.len()];
                for (index, texture) in textures.iter_mut().enumerate() {
                    texture
                        .with_lock(None, |pixels, pitch| {
                            targets[index] = VideoTextureTarget {
                                ptr: pixels.as_mut_ptr() as usize,
                                pitch: pitch as u32,
                                capacity: pixels.len().min(u32::MAX as usize) as u32,
                            };
                        })
                        .map_err(anyhow::Error::msg)
                        .context("failed to lock direct SDL video texture")?;
                }
                Ok(targets)
            };

        let mut targets = record_targets(&mut textures)?;
        if !force_iyuv
            && matches!(format, VideoPixelFormat::Iyuv | VideoPixelFormat::Nv12)
            && targets.iter().any(|target| target.pitch != width || target.capacity < width.saturating_mul(height).saturating_mul(3)/2)
        {
            eprintln!(
                "{format:?} texture pitch {} != width {width}; using BGR565",
                targets[0].pitch
            );
            format = VideoPixelFormat::Bgr565;
            textures = create_targets(PixelFormatEnum::BGR565)?;
            targets = record_targets(&mut textures)?;
        }
        crate::log_stream!("GV03 texture_format={format:?} dimensions={width}x{height} pitch={} capacity={}",targets[0].pitch,targets[0].capacity);
        crate::log_stream!("GV15 texture_count={texture_count} extra_present_guard={} actual_format={format:?}",crate::gv15_lab::texture_guard());
        output.set_pixel_format(format);
        output.set_targets(targets);
        self.video_textures = Some(textures);
        self.displayed_video_texture = None;
        self.direct_video_output = Some(output);
        self.video_width = width;
        self.video_height = height;
        self.last_frame_id = 0;
        self.selected_timing = None;
        self.last_unique_present = None;
        Ok(())
    }

    pub(crate) fn detach_direct_video_output(&mut self) {
        if let Some(output) = self.direct_video_output.take() {
            output.clear_targets();
        }
        // unsafe_textures disables automatic Texture destruction. The offline lab
        // reuses this renderer across cases, so release the old SDL textures explicitly.
        if let Some(textures) = self.video_textures.take() {
            for texture in textures { unsafe { texture.destroy() }; }
        }
        self.displayed_video_texture = None;
        self.video_width = 0;
        self.video_height = 0;
        self.last_frame_id = 0;
        self.selected_timing = None;
        self.last_unique_present = None;
    }

    pub fn draw_scene(&mut self, show_video: bool) -> Result<()> {
        self.canvas.set_draw_color(sdl2::pixels::Color::BLACK);
        self.canvas.clear();

        if (show_video || self.selected_timing.is_some())
            && let Some(index) = self.displayed_video_texture
            && let Some(texture) = self
                .video_textures
                .as_ref()
                .map(|textures| &textures[index])
        {
            let destination = self.video_rect();
            self.canvas
                .copy(texture, None, destination)
                .map_err(anyhow::Error::msg)
                .context("failed to draw direct video frame")?;
        }

        Ok(())
    }

    pub(crate) fn offline_status(&mut self, ctx:&egui::Context, title:&str, message:&str, progress:f32)->Result<()> {
        let full=ctx.run(egui::RawInput {
            screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(WIDTH as f32,HEIGHT as f32))),
            ..Default::default()
        },|ctx|{
            egui::CentralPanel::default().show(ctx,|ui|{
                ui.add_space(105.0);
                ui.vertical_centered(|ui|{
                    ui.heading(egui::RichText::new("OpenNOW / GV16L").size(34.0));
                    ui.add_space(24.0);
                    ui.label(egui::RichText::new(title).size(25.0));
                    ui.add_space(16.0);
                    ui.label(egui::RichText::new(message).size(19.0));
                    ui.add_space(24.0);
                    ui.add(egui::ProgressBar::new(progress.clamp(0.0,1.0)).desired_width(600.0));
                    ui.add_space(20.0);
                    ui.label("START: stop / Logs: ux0:/data/opennow/logs/gv16-offline/");
                });
            });
        });
        let primitives=ctx.tessellate(full.shapes,full.pixels_per_point);
        let prepared=self.prepare_egui(full.pixels_per_point,&primitives,&full.textures_delta);
        self.canvas.set_draw_color(sdl2::pixels::Color::RGB(16,24,34));
        self.canvas.clear();
        self.egui_painter.draw_prepared(&mut self.canvas,&full.textures_delta,prepared)?;
        self.canvas.present();
        // A status screen must never be counted as a decoded picture.
        if let Some(output)=&self.direct_video_output{output.finish_present();}
        Ok(())
    }

    pub(crate) fn offline_present(&mut self)->Result<()> {
        self.draw_scene(true)?;self.canvas.present();
        if let Some((published,au))=self.selected_timing.take() && let Some(output)=&self.direct_video_output{
            output.finish_present();let now=std::time::Instant::now();output.presented_unique.fetch_add(1,Ordering::Relaxed);
            if let Some(old)=self.last_unique_present.replace(now){output.lab_present_interval.record(now.saturating_duration_since(old));}
            output.lab_present.record(published.elapsed());if let Some(at)=au{let elapsed=at.elapsed();output.lab_pipeline.record(elapsed);if elapsed.as_micros()<15_000{output.gv16_under15.fetch_add(1,Ordering::Relaxed);}}
        } Ok(())
    }
    pub fn prepare_egui(&mut self,pixels_per_point:f32,primitives:&[egui::ClippedPrimitive],delta:&egui::TexturesDelta)->PaintStats {
        self.egui_painter.prepare(&mut self.canvas,[WIDTH,HEIGHT],pixels_per_point,primitives,delta)
    }
    pub fn paint_prepared(&mut self, textures_delta:&egui::TexturesDelta, prepared:PaintStats) -> Result<FramePaintStats> {
        let PaintStats {
            texture_apply_secs,
            geometry_secs,
            draw_calls,
            textures_uploaded,
            vertices_drawn,
        } = self.egui_painter.draw_prepared(&mut self.canvas,textures_delta,prepared)?;
        let present_started_at = std::time::Instant::now();
        self.canvas.present();
        let present_secs = present_started_at.elapsed().as_secs_f64();
        if let Some((published_at, au_at)) = self.selected_timing.take()
            && let Some(output) = &self.direct_video_output {
            output.finish_present();
            let now = std::time::Instant::now();
            output.presented_unique.fetch_add(1, Ordering::Relaxed);
            if let Some(previous) = self.last_unique_present.replace(now) { output.lab_present_interval.record(now.saturating_duration_since(previous)); }
            output.lab_present.record(published_at.elapsed());
            if let Some(au_at) = au_at { output.lab_pipeline.record(au_at.elapsed()); }
        } else if self.displayed_video_texture.is_some() && let Some(output) = &self.direct_video_output {
            // A repeated present also completes the extra retirement interval.
            if crate::gv15_lab::profile().texture(){output.finish_present();}
            output.presented_repeat.fetch_add(1, Ordering::Relaxed);
        }
        Ok(FramePaintStats {
            texture_apply_secs,
            geometry_secs,
            present_secs,
            draw_calls,
            textures_uploaded,
            vertices_drawn,
        })
    }

    fn fit_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> sdl2::rect::Rect {
        if src_w == 0 || src_h == 0 {
            return sdl2::rect::Rect::new(0, 0, dst_w, dst_h);
        }
        let src_aspect = src_w as f32 / src_h as f32;
        let dst_aspect = dst_w as f32 / dst_h as f32;
        if src_aspect > dst_aspect {
            let height = (dst_w as f32 / src_aspect).round() as u32;
            let y = ((dst_h - height) / 2) as i32;
            sdl2::rect::Rect::new(0, y, dst_w, height)
        } else {
            let width = (dst_h as f32 * src_aspect).round() as u32;
            let x = ((dst_w - width) / 2) as i32;
            sdl2::rect::Rect::new(x, 0, width, dst_h)
        }
    }
}
