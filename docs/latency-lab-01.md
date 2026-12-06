# OpenNOW Vita Latency Lab 0.1 — baseline

Experimental branch only. No release, title ID, branding, queue limits, stream profile, decoder mode, input transport or recovery policy changes. Install over the original only after backing up its data: the title ID is deliberately unchanged. The same identity does not guarantee rollback compatibility; retain the original VPK and data backup.

Base: OpenNOW Vita 0.3.5, f133d2556b7ba2e09880eb534dc5a24306cef987.

## Build
Use the upstream build requirements (VitaSDK with SDL2/Opus, Rust nightly, cargo-vita and pkg-config), then run `make vpk`. Rename the resulting `target/armv7-sony-vita-newlibeabihf/release/opennow-vita.vpk` locally to OpenNOW-Latency-Lab-0.1.vpk if desired. No binary is committed. For the dependency-free timing module tests: `rustc --edition=2024 --test src/streaming/video/lab.rs -o /tmp/opennow-lab-test && /tmp/opennow-lab-test`.

## Quick baseline (5 minutes after the game appears)
1. Keep the same game, server region, Wi-Fi, resolution (960x544 if offered), 60 FPS and 12 Mbps ceiling for baseline and later variants. Record provider/region, console model and plugins (especially overclock/CapUnlocker). No changes mid-run.
2. 60 seconds idle; 120 seconds repeated analog/camera movement; 120 seconds normal play. Note freezes and when they happen. For input-to-photon, film stick and screen together (120/240 fps or better), repeat abrupt movement at least 20 times. Count frames from physical movement to first visible response. Do not equate client timings or RTT with input-to-photon.
3. Close the app normally and copy ux0:/data/opennow/logs/opennow_latest.log before reopening. The logger rotates the previous file. Do not share credentials or raw SDP. Inspect and redact any session identifiers from original log lines before sharing publicly.

## Metrics
Existing STREAM lines remain. Existing dec now measures submit call wall time, wait measures successful target acquisition wall time. Neither is total hardware decode latency. LAB01 is logged every ~5 s; each stage has count/mean_us/p95_bucket_upper_us/max_us. A dash means no samples. >125000 means the p95 exceeded the last histogram bound. Windows are independently drained and do not correlate individual pictures to input. No allocations in timing record; formatting only in report.

- au_queue: enqueue to just before submit, includes any decoder rebuild; excludes discarded AUs.
- submit: wall time of submit_access_unit, including errors; the public API path may only copy an AU.
- get_picture: wall time of all picture polls.
- picture_ready: get_picture calls returning Some, including potentially stale output.
- target_acquire: all target acquisition attempts, including lock contention and failed slot acquisition.
- publish_to_select: matching published texture to render-thread selection, not physical scanout; superseded frames excluded.
- input_enqueue_to_channel: gamepad command enqueue to successful data-channel send call; not physical polling, UDP transmission, network or server latency.
- input_coalesced / input_send_errors: per window; commands rejected before channel availability are not counted.
- Existing FRAME logs report shell paint/present, not hardware scanout. Existing STREAM RTT is transport telemetry, not input-to-photon. Loss/NACK accounting is not changed.
- These measurements add clock reads and bounded mutex work; compare with original VPK for observer effect. No timings are logged per frame. No automatic game control or ad modifications.

## Acceptance
Compare both baseline and later variant under matching conditions. Capture sample counts, mean and p95 for each stage, plus FPS, stalls, drops, RTT, bitrate and camera-based input-to-photon. Investigate long tail spikes and missing samples. Do not present a change as improvement before real hardware validation.
