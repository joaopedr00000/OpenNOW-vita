"""GV17 reproducible AVC fixtures + software-decoded 8x8 luma references."""
import re, struct, subprocess, pathlib, hashlib
out=pathlib.Path("static/offline")
out.mkdir(parents=True,exist_ok=True)
W,H=960,540
def nals(raw):
    return [n for n in re.split(rb"\x00\x00(?:\x00)?\x01",raw) if n]
def annexb(ns):
    return b"".join(b"\x00\x00\x00\x01"+n for n in ns)
def trace(raw):
    p=subprocess.run(["ffmpeg","-hide_banner","-loglevel","info","-f","h264","-i","pipe:0","-c","copy","-bsf:v","trace_headers","-f","null","-"],input=raw,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE,check=True)
    return p.stderr.decode(errors="replace")
def fields(t,key):
    return [(int(a),int(b)) for a,b in re.findall(r"\]\s+(\d+)\s+"+key+r"\s+[01]+\s+=\s+(\d+)",t)]
def strip_restriction(raw):
    tr=trace(raw)
    flags=fields(tr,"bitstream_restriction_flag")
    assert flags and len(set(flags))==1 and flags[0][1]==1,flags
    pos=flags[0][0]
    old=[n for n in nals(raw) if n[0]&31==7]
    assert old and len(set(old))==1,"fixture has multiple SPS layouts"
    def rewrite(n):
        rbsp=n[:1]+n[1:].replace(b"\x00\x00\x03",b"\x00\x00")
        bits="".join(f"{v:08b}" for v in rbsp)
        assert bits[pos]=="1"
        bits=bits[:pos]+"01" # restriction absent + rbsp_stop_one_bit
        bits+="0"*((-len(bits))%8)
        data=bytes(int(bits[i:i+8],2) for i in range(0,len(bits),8))
        result=bytearray(data[:1]);zeros=0
        for b in data[1:]:
            if zeros>=2 and b<=3:
                result.append(3);zeros=0
            result.append(b)
            zeros=zeros+1 if b==0 else 0
        return bytes(result)
    changed=annexb([rewrite(n) if n[0]&31==7 else n for n in nals(raw)])
    tr2=trace(changed)
    assert fields(tr2,"bitstream_restriction_flag") and all(v==0 for _,v in fields(tr2,"bitstream_restriction_flag"))
    assert fields(tr,"max_num_ref_frames")==fields(tr2,"max_num_ref_frames")
    return changed
def make(fps,profile,refs,slices,key):
    return subprocess.check_output(["ffmpeg","-hide_banner","-loglevel","error","-f","lavfi","-i",f"testsrc2=size={W}x{H}:rate={fps}","-frames:v",str(fps*2),"-an","-c:v","libx264","-preset","veryfast","-tune","zerolatency","-profile:v",profile,"-pix_fmt","yuv420p","-b:v","6M","-maxrate","6M","-bufsize","3M","-x264-params",f"keyint={key}:min-keyint={key}:scenecut=0:bframes=0:ref={refs}:slices={slices}:threads=1:sliced-threads=0:aud=1:repeat-headers=1","-f","h264","-"])
def decoded(raw):
    return subprocess.check_output(["ffmpeg","-hide_banner","-loglevel","error","-xerror","-f","h264","-i","pipe:0","-pix_fmt","yuv420p","-f","rawvideo","pipe:1"],input=raw)
def write(name,raw,fps,key,slices,refs,profile,restriction):
    tr=trace(raw)
    assert set(v for _,v in fields(tr,"profile_idc"))=={profile}
    assert set(v for _,v in fields(tr,"bitstream_restriction_flag"))=={restriction}
    if restriction:
        assert set(v for _,v in fields(tr,"max_num_reorder_frames"))=={0}
        assert fields(tr,"max_dec_frame_buffering") and max(v for _,v in fields(tr,"max_dec_frame_buffering"))<=refs
    assert fields(tr,"max_num_ref_frames") and max(v for _,v in fields(tr,"max_num_ref_frames"))<=refs
    frames=[];cur=[]
    for n in nals(raw):
        if n[0]&31==9 and cur:frames.append(cur);cur=[]
        cur.append(n)
    if cur:frames.append(cur)
    assert len(frames)==fps*2
    assert all(sum(n[0]&31 in (1,5) for n in au)==slices for au in frames),name
    assert all(any(n[0]&31==5 for n in frames[i]) for i in range(0,len(frames),key))
    with (out/f"{name}.bin").open("wb") as f:
        f.write(b"GV15AU01"+struct.pack("<II",fps,len(frames)))
        for au in frames:
            packets=[]
            for n in au:
                if len(n)<=1200:packets.append(n);continue
                chunks=[n[i:i+1198] for i in range(1,len(n),1198)]
                for j,c in enumerate(chunks):
                    packets.append(bytes([(n[0]&224)|28,(n[0]&31)|(128 if j==0 else 0)|(64 if j==len(chunks)-1 else 0)])+c)
            assert 0<len(packets)<2048
            f.write(struct.pack("<H",len(packets)))
            for packet in packets:f.write(struct.pack("<H",len(packet)));f.write(packet)
    pix=decoded(raw)
    stride=W*H*3//2
    assert len(pix)==fps*2*stride
    samples=bytes(pix[i*stride+((2*y+1)*H//16)*W+(2*x+1)*W//16] for i in range(fps*2) for y in range(8) for x in range(8))
    (out/f"{name}.ref.bin").write_bytes(samples)
    digest=hashlib.sha256(pix).hexdigest()
    print(f"{name}: fps={fps} profile={profile} refs={fields(tr,'max_num_ref_frames')[0][1]} slices={slices} restriction={restriction} reorder={fields(tr,'max_num_reorder_frames')[:1]} dpb={fields(tr,'max_dec_frame_buffering')[:1]} decoded_sha256={digest}",flush=True)
    return digest
main=make(60,"main",1,1,60)
main_hash=write("main",main,60,60,1,1,77,1)
assert write("no_restriction",strip_restriction(main),60,60,1,1,77,0)==main_hash,"SPS-only modification altered software-decoded pixels"
for name,fps,profile,refs,slices,key,pid in [
    ("baseline",60,"baseline",1,1,60,66),
    ("high",60,"high",1,1,60,100),
    ("slices4",60,"main",1,4,60,77),
    ("refs2",60,"main",2,1,60,77),
    ("intra",60,"main",1,1,1,77),
    ("main30",30,"main",1,1,30,77),
]:
    write(name,make(fps,profile,refs,slices,key),fps,key,slices,refs,pid,1)
