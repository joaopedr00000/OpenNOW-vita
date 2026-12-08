# OpenNOW Vita 00.56 (GV18 online)

Independent tester build based on 00.55, same title ID OPENNOWT1 and isolated local data. Keeps the original visible name, online client, SELECT gesture, internal AVCDEC/NV12, three textures, strict IDR recovery and reliable input. No offline fixtures.

00.55 logs showed zero decoder errors and substantial audio queue starvation in the long session. Audio: 75 ms initial SDL queue target, 65–110 ms adaptive bounds, low-water raises with a cooldown, 45 s healthy decay, 12 ms sustained empty queue before pause/refill, 2 ms worker timeout, stereo-preserving +/-1–2% clock-drift correction, explicit stretch/rebuffer/reset counters. This trades some audio latency for continuity; it is not a measured improvement yet.

Video: 8 ms minimum paint spacing and 20 ms bounded frame-ready wait, with cooperative sleeping when no frame is ready to avoid a render-core busy loop during stalls. Decoder scheduler and proven recovery path unchanged.

Transport: distinguish video RTP inactivity from a live RTP/decoder stall; retain transiently disconnected sessions up to 15 s, send bounded watchdog PLIs only while video RTP is active. Terminal Failed/Closed still exits. No ICE restart or automatic new server session is implemented. REMB is not forced when unnegotiated; the recommendation is diagnostic only. No promise of reduced RTT.

Test a 15–30 minute real game, audio continuity, frame cadence, SELECT, and transient loss. Logs ux0:/data/opennow-vita-test/logs/playable/<session>/stream.log and stream-frames.log. Compare underflow rate, rebuffer count, frame intervals, AU-to-present, video recovery and input telemetry. Do not share raw session identifiers. Not an official release; hardware validation pending.
