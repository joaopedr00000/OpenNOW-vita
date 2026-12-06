import sys
from pathlib import Path
from collections import defaultdict
def fields(s): return dict(x.split("=",1) for x in s.split() if "=" in x)
def report(path):
    phases=defaultdict(list)
    row=None
    for line in Path(path).read_text(errors="replace").splitlines():
        if "LABDEF window " in line:
            row=fields(line.split("LABDEF window ",1)[1])
        elif row is not None and "LAB01 window_ms=" in line:
            row.update(fields(line.split("LAB01 ",1)[1]))
        elif row is not None and "LAB02 window_ms=" in line:
            row.update(fields(line.split("LAB02 ",1)[1]))
            if row.get("active")=="1" and row.get("warmup")=="0" and "picture_ready" in row:
                phases[int(row["phase"])].append(row)
            row=None
    complete={p:r for p,r in phases.items() if len(r)==5 and {int(x["index"]) for x in r}==set(range(2,7))}
    print(f"Complete phases: {len(complete)}/10; partial phases excluded")
    grouped=defaultdict(list)
    for r in complete.values(): grouped[r[0]["profile"]].extend(r)
    for name in ("fixed","wake","drain","input","combined"):
        r=grouped[name]
        print(f"\n{name}: {len(r)//5}/2 phases")
        if not r: continue
        for key in ("au_queue","decoder_age","publish_to_select","publish_to_present","au_to_present","input_enqueue_to_channel"):
            a=[x[key].split("/") for x in r if int(x[key].split("/")[0])>0]
            n=sum(int(x[0]) for x in a)
            if n:
                p=max((int(x[2].lstrip(">")),x[2].startswith(">")) for x in a)
                print(f"  {key}: n={n} mean={sum(int(x[0])*int(x[1]) for x in a)/n/1000:.3f}ms max={max(int(x[3]) for x in a)/1000:.3f}ms worst-window-p95={'>' if p[1] else ''}{p[0]/1000:g}ms")
        ready=sum(int(x["picture_ready"].split("/")[0]) for x in r)
        shown=sum(int(x["publish_to_present"].split("/")[0]) for x in r)
        print(f"  ready={ready} presented={shown} replaced={sum(int(x['replaced']) for x in r)} unmatched={sum(int(x['unmatched_pts']) for x in r)}")
        if ready: print(f"  present/ready={shown/ready:.2%}")
        print(f"  coalesced={sum(int(x['input_coalesced']) for x in r)} input_errors={sum(int(x['input_send_errors']) for x in r)}")
        for key in ("rtt_ms","fps","kbps","jitter_ms"):
            v=[float(x[key]) for x in r if x[key]!="-"]
            if v: print(f"  {key}: sampled mean={sum(v)/len(v):.2f} range={min(v):.2f}..{max(v):.2f}")
    print("\nNo automatic winner. Worst-window p95 bound is not pooled p95.")
if __name__=="__main__": report(sys.argv[1])
