# OpenNOW Vita — independent tester build 00.55

Unofficial fork of OpenCloudGaming/OpenNOW-vita (MPL-2.0), not an upstream release. Preserves original app name, icon and online client; separate title ID OPENNOWT1 and account/settings directory ux0:data/opennow-vita-test to avoid replacing the upstream app or sharing its local credentials. Sign in again. Built from the online GV15 branch, not an offline lab. Internal AVCDEC, three NV12 textures (BGR565 fallback), 960x544, 60 FPS default, strict IDR recovery with decoder reuse and real returned PTS; retains normalization, reliable input, audio improvements and adaptive network policy. No idle GET experiment or offline fixtures. Long SELECT (5 seconds) toggles the streaming toolbar; short SELECT is forwarded as a short pulse upon release; long SELECT is consumed locally. Existing close button stays visible only when the toolbar is open.

## Test checklist
- Login, catalog, start a real game, video and audio, every input including SELECT tap and hold, reconnect and repeated sessions.
- Test 10-15 minutes and watch for corrupt colors, audio stutter, frozen video, input lag; send logs if problems occur.
- Logs: ux0:/data/opennow-vita-test/logs/playable/<session>/stream.log and stream-frames.log. Review and redact account/session identifiers before sharing. No raw SDP dumps written by this build.
- Offline latency about 20–21 ms is AU-to-SDL-present, not network or input-to-photon. Online behavior and SELECT on hardware are not yet validated; 15 ms was not achieved. No official release.
