import re,struct,subprocess,pathlib
out=pathlib.Path("static/offline");out.mkdir(parents=True,exist_ok=True)
for fps,cap in [(60,6),(60,12),(30,6)]:
 raw=subprocess.check_output(["ffmpeg","-hide_banner","-loglevel","error","-f","lavfi","-i",f"testsrc2=size=960x540:rate={fps}","-frames:v",str(fps*2),"-an","-c:v","libx264","-preset","veryfast","-tune","zerolatency","-profile:v","main","-pix_fmt","yuv420p","-b:v",f"{cap}M","-maxrate",f"{cap}M","-bufsize",f"{cap//2}M","-x264-params",f"keyint={fps}:min-keyint={fps}:scenecut=0:bframes=0:ref=1:aud=1:repeat-headers=1","-f","h264","-"])
 frames=[];cur=[]
 for n in re.split(rb"\x00\x00(?:\x00)?\x01",raw):
  if not n:continue
  if n[0]&31==9 and cur:frames.append(cur);cur=[]
  cur.append(n)
 if cur:frames.append(cur)
 assert len(frames)==2*fps
 assert all(any(n[0]&31==5 for n in frames[i]) for i in range(0,len(frames),fps))
 with (out/f"{fps}-{cap}.bin").open("wb") as f:
  f.write(b"GV15AU01"+struct.pack("<II",fps,len(frames)))
  for au in frames:
   packets=[]
   for n in au:
    if len(n)<=1200:packets.append(n);continue
    chunks=[n[i:i+1198] for i in range(1,len(n),1198)]
    for j,c in enumerate(chunks):packets.append(bytes([(n[0]&224)|28,(n[0]&31)|(128 if j==0 else 0)|(64 if j==len(chunks)-1 else 0)])+c)
   assert 0<len(packets)<2048
   f.write(struct.pack("<H",len(packets)))
   for packet in packets:f.write(struct.pack("<H",len(packet)));f.write(packet)
 print(f"fixture {fps} {cap} actual Mbps {len(raw)*4/1e6:.3f}")
