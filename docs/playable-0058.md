# OpenNOW Vita 00.58 (GV20 online)

Tester build based on GV19 plus pending menu changes. Same OPENNOWT1 and local settings. SELECT hold 2 s; short tap forwards SELECT. Collapsed arrow visible for 5 s at first video and after front touch, expanded toolbar stays open. A touch waking the arrow retains its original routing.

Experimental render pacing: minimum spacing 6 ms instead of 8 ms; fast path poll fallback 2 ms instead of 4 ms. Keep bounded stall sleeps, NV12, internal AVCDEC, recovery budget, audio and reliable gamepad routing unchanged. No change to decoder retention; latency gain not established.

Input experiments: accumulate fractional touch movement, isolate first front finger for UI/mouse while retaining stick-zone sampling, filter SDL touch-synthesized mouse duplicates while streaming. Keep ordered key transitions until successful send; maximum 128 queued transitions, terminate session on saturation rather than silently lose releases. This addresses candidate causes, not proven native bug fixes. No changes to encoding or IME. Test short taps, multi-touch, keyboard, menu and latency on hardware. Logs in ux0:/data/opennow-vita-test/logs/playable/<session>/. No upstream changes or official release.
