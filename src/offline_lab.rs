use anyhow::{Result,Context,ensure};
use bytes::Bytes;
use rtc::rtp::{Header,Packet};
use std::{sync::{Arc,Mutex,atomic::Ordering::Relaxed},time::{Duration,Instant},io::Write};
use crate::{gv15_lab::{self,Profile},gfn::rtp::{VideoRtp,VideoSampleStats},shell::surface::VitaSurface,streaming::video::{DecoderConfig,DirectVideoOutput,VideoDecodeWorker,VideoPixelFormat}};
const W:u32=960;const H:u32=544;const WARM:u64=5;const MEASURE:u64=30;
#[derive(Clone,Copy,Debug)]enum Link{Clean,Burst,Late,Loss}
#[derive(Clone,Copy)]struct Case(&'static str,Profile,u32,u32,Link,bool,u64,u8,u64,bool,u8,u8,bool,bool);
use Profile::{Baseline,Texture,Nv12};use Link::{Clean,Burst,Late,Loss};
const CASES:&[Case]=&[
 Case("main_control",Nv12,60,6,Clean,false,30000,3,0,true,1,1,false,false),
 Case("main_no_vui_restriction",Nv12,60,6,Clean,false,30000,3,0,true,2,1,false,false),
 Case("baseline_cavlc",Nv12,60,6,Clean,false,30000,3,0,true,3,1,false,false),
 Case("high_cabac",Nv12,60,6,Clean,false,30000,3,0,true,4,1,false,false),
 Case("main_4slices",Nv12,60,6,Clean,false,30000,3,0,true,5,1,false,false),
 Case("main_2refs",Nv12,60,6,Clean,false,30000,3,0,true,6,2,false,false),
 Case("main_2refs_pool4",Nv12,60,6,Clean,false,30000,3,0,true,6,4,false,false),
 Case("all_intra",Nv12,60,6,Clean,false,30000,3,0,true,7,1,false,false),
 Case("main_raw_au",Nv12,60,6,Clean,false,30000,3,0,true,1,1,false,true),
 Case("main_public",Nv12,60,6,Clean,false,30000,3,0,false,1,1,true,false),
 Case("baseline_public",Nv12,60,6,Clean,false,30000,3,0,false,3,1,true,false),
 Case("main_30fps",Nv12,30,6,Clean,false,30000,3,0,true,8,1,false,false),
 Case("main_strict_loss",Nv12,60,6,Loss,true,16000,3,0,true,1,1,false,false),
 Case("main_repeat",Nv12,60,6,Clean,false,30000,3,0,true,1,1,false,false)];
fn fixture_bytes(id:u8,reference:bool)->Option<&'static [u8]>{
 macro_rules! pair {($name:literal)=>{if reference{include_bytes!(concat!("../static/offline/",$name,".ref.bin")).as_slice()}else{include_bytes!(concat!("../static/offline/",$name,".bin")).as_slice()}}}
 Some(match id{1=>pair!("main"),2=>pair!("no_restriction"),3=>pair!("baseline"),4=>pair!("high"),5=>pair!("slices4"),6=>pair!("refs2"),7=>pair!("intra"),8=>pair!("main30"),_=>return None})
}
pub fn expected_luma(rtp_timestamp:u32)->Option<&'static [u8]>{
 let id=gv15_lab::gv17_fixture();let raw=fixture_bytes(id,true)?;
 let fps=if id==8{30}else{60};
 if raw.len()!=fps*2*64{return None;}
 let i=((u64::from(rtp_timestamp)*fps as u64/90_000)%(fps*2)as u64)as usize;
 raw.get(i*64..(i+1)*64)
}
fn read16(raw:&[u8],at:&mut usize)->Result<u16>{let a=raw.get(*at..*at+2).context("truncated fixture")?;*at+=2;Ok(u16::from_le_bytes(a.try_into()?))}
fn fixture(c:Case)->Result<Vec<Vec<Bytes>>>{
 let raw=fixture_bytes(c.10,false).context("unsupported fixture")?;
 ensure!(raw.len()>=16&&&raw[..8]==b"GV15AU01","bad fixture");let fps=u32::from_le_bytes(raw[8..12].try_into()?);let n=u32::from_le_bytes(raw[12..16].try_into()?);
 ensure!(fps==c.2&&n==fps*2,"fixture header");let mut at=16;let mut frames=Vec::new();
 for _ in 0..n{let count=read16(raw,&mut at)?;ensure!(count>0&&count<2048,"packet count");let mut packets=Vec::new();for _ in 0..count{let len=read16(raw,&mut at)?as usize;ensure!(len>0&&len<=1200,"packet size");let data=raw.get(at..at+len).context("truncated packet")?;at+=len;packets.push(Bytes::from_static(data));}frames.push(packets);}
 ensure!(at==raw.len(),"trailing fixture data");Ok(frames)
}
struct Arrival{at:u64,packet:Packet}
fn pkt(seq:u16,ts:u32,marker:bool,payload:Bytes)->Packet{Packet{header:Header{version:2,padding:false,extension:false,marker,payload_type:96,sequence_number:seq,timestamp:ts,ssrc:1,csrc:Vec::new(),extension_profile:0,extensions:Vec::new(),extensions_padding:0},payload}}
#[derive(Default)]struct Counts{drop:u64,rescue:u64,expire:u64,pli:u64,packets:u64,injected:u64}
impl Counts{fn add(&mut self,s:VideoSampleStats,pli:bool){self.drop+=u64::from(s.dropped);self.rescue+=u64::from(s.reorder_rescued);self.expire+=u64::from(s.reorder_expired);self.pli+=u64::from(pli);}}
fn line(report:&mut std::fs::File,s:String)->Result<()>{writeln!(report,"{s}")?;report.flush()?;crate::log_stream!("{s}");Ok(())}
#[derive(Clone,Copy,PartialEq,Eq)]enum Outcome{Complete,Skipped,Failed,Stopped}
fn stop_requested(events:&mut sdl2::EventPump)->bool{
 events.poll_iter().any(|e|matches!(e,sdl2::event::Event::Quit{..}|sdl2::event::Event::ControllerButtonDown{button:sdl2::controller::Button::Start,..}|sdl2::event::Event::KeyDown{keycode:Some(sdl2::keyboard::Keycode::Escape),..}))
}
fn run_case(c:Case,index:usize,surface:&mut VitaSurface,ui:&egui::Context,events:&mut sdl2::EventPump,report:&mut std::fs::File)->Result<Outcome>{
 gv15_lab::set_offline_profile(c.1);
 gv15_lab::set_gv16(c.7,c.8,c.9);
 gv15_lab::set_gv17(c.10,c.11,c.12,c.13);
 let title=format!("Test {}/{}: {}",index+1,CASES.len(),c.0);
 surface.offline_status(ui,&title,"Loading synthetic video...",0.0)?;
 line(report,format!("CASE_INIT {} stage=fixture",c.0))?;
 let frames=fixture(c)?;
 surface.offline_status(ui,&title,"Initializing AVCDEC hardware decoder...",0.0)?;
 line(report,format!("CASE_INIT {} stage=decoder",c.0))?;
 let out=Arc::new(DirectVideoOutput::new(W,H));let latest=Arc::new(Mutex::new(None));
 let worker=VideoDecodeWorker::spawn_for_fps(DecoderConfig{decode_width:W,decode_height:H,output_width:W,output_height:H},out.clone(),latest,c.2)?;
 surface.offline_status(ui,&title,"Allocating video textures...",0.0)?;
 line(report,format!("CASE_INIT {} stage=textures",c.0))?;
 surface.attach_output(out.clone())?;let actual=out.pixel_format();let expected=if c.1==Nv12{VideoPixelFormat::Nv12}else{VideoPixelFormat::Bgr565};let m=worker.metrics();
 line(report,format!("GV17_POLICY {} fixture={} decoder_refs={} public={} raw_au={}",c.0,c.10,c.11,c.12,c.13))?;
 line(report,format!("GV16_POLICY {} textures={} idle_probe_us={} reuse_decoder={}",c.0,c.7,c.8,c.9))?;
 line(report,format!("CASE_START {} profile={:?} requested={expected:?} actual={actual:?} backend={} fps={} cap={} link={:?} strict={} grace_us={} warmup={WARM} measure={MEASURE}",c.0,c.1,m.decoder_backend.load(Relaxed),c.2,c.3,c.4,c.5,c.6))?;
 if actual!=Some(expected)||m.decoder_backend.load(Relaxed)!=if c.12{1}else{2}{line(report,format!("CASE_SKIP {} wrong format/backend",c.0))?;drop(worker);return Ok(Outcome::Skipped);}
 let mut rtp=VideoRtp::new(W,H);rtp.set_strict_recovery(c.5);rtp.set_max_reorder_grace(c.6);
 surface.offline_status(ui,&title,"Waiting for first decoded frame...",0.0)?;
 line(report,format!("CASE_INIT {} stage=feed",c.0))?;
 let start=Instant::now();let mut first_frame=false;let mut last_status=Instant::now();let mut next=0u64;let mut seq=1u16;let mut pending:Vec<Arrival>=Vec::new();let mut cnt=Counts::default();let mut last=0;let mut measured_start=0;let mut measured_under15=0;let mut window_at=WARM;let mut last_present=Instant::now();let total=(WARM+MEASURE)*u64::from(c.2);let mut stopped=false;
 loop{
  if stop_requested(events){stopped=true;}
  if stopped{break;}
  let now=start.elapsed().as_micros()as u64;
  while next<total && next*1_000_000/u64::from(c.2)<=now{
   let at=next*1_000_000/u64::from(c.2);let frame=&frames[next as usize%frames.len()];let epoch=next%120;
   let burst=if matches!(c.4,Burst)&&(30..36).contains(&epoch){(35-epoch)*1_000_000/u64::from(c.2)}else{0};
   for(i,payload)in frame.iter().enumerate(){let s=seq;seq=seq.wrapping_add(1);
    if matches!(c.4,Loss)&&epoch==33&&i==1&&frame.len()>2{cnt.injected+=1;continue;}
    let late=if matches!(c.4,Late)&&epoch==33&&i+1==frame.len(){20_000}else{0};
    pending.push(Arrival{at:at+burst+late,packet:pkt(s,(next*90_000/u64::from(c.2))as u32,i+1==frame.len(),payload.clone())});
   }next+=1;
  }
  pending.sort_by_key(|a|a.at);let due=pending.iter().take_while(|a|a.at<=now).count().min(32);
  for a in pending.drain(..due){let mut pli=false;let stats=rtp.receive(&worker,a.packet,&mut pli,start.elapsed().as_micros()as u64);cnt.packets+=1;cnt.add(stats,pli);}
  if pending.first().is_none_or(|a|a.at>now){let mut pli=false;let stats=rtp.expire_reorder_grace_if_due(&worker,&mut pli,start.elapsed().as_micros()as u64);cnt.add(stats,pli);}
  if last_present.elapsed()>=Duration::from_millis(8){
   surface.claim_pending()?;
   if surface.has_selected_video(){
    surface.offline_present()?;last_present=Instant::now();
    if !first_frame{first_frame=true;line(report,format!("FIRST_FRAME {} elapsed_ms={} submitted={} errors={}",c.0,start.elapsed().as_millis(),m.submitted.load(Relaxed),m.decode_errors.load(Relaxed)))?;}
   }
  }
  if last_present.elapsed()>=Duration::from_secs(2)&&last_status.elapsed()>=Duration::from_millis(500){
   let msg=format!("No new frame | {}s / {}s | submitted={} | errors={} | no picture={}",start.elapsed().as_secs(),WARM+MEASURE,m.submitted.load(Relaxed),m.decode_errors.load(Relaxed),m.no_frame.load(Relaxed));
   surface.offline_status(ui,&title,&msg,start.elapsed().as_secs_f32()/(WARM+MEASURE)as f32)?;
   last_status=Instant::now();
  }
  if !first_frame && start.elapsed()>=Duration::from_secs(8){
   line(report,format!("CASE_NO_FRAME {} packets={} submitted={} decode_calls={} no_picture={} errors={} unmatched={} target_miss={} rtp_dropped={} backend={}",c.0,cnt.packets,m.submitted.load(Relaxed),m.decode_calls.load(Relaxed),m.no_frame.load(Relaxed),m.decode_errors.load(Relaxed),m.public_unknown_pts.load(Relaxed),m.public_target_misses.load(Relaxed),cnt.drop,m.decoder_backend.load(Relaxed)))?;
   drop(worker);return Ok(Outcome::Failed);
  }
  let seconds=start.elapsed().as_secs();
  if seconds>=window_at{
   let presented=out.presented_unique.load(Relaxed);let unique=presented.saturating_sub(last);last=presented;if window_at==WARM{measured_start=presented;measured_under15=out.gv16_under15.load(Relaxed);}
   line(report,format!("GV17_CHECK case={} second={} checked={} mismatch={} flat={} abs_error_sum={} same_au={}",c.0,window_at-WARM,m.gv17_checked.load(Relaxed),m.gv17_mismatch.load(Relaxed),m.gv17_flat.load(Relaxed),m.gv17_abs_error.load(Relaxed),m.gv17_same_au.load(Relaxed)))?;
   line(report,format!("GV16_WINDOW case={} second={} under15_total={} probe_calls={} probe_hits={} probe_unmatched={} decoder_reused={}",c.0,window_at-WARM,out.gv16_under15.load(Relaxed),m.gv16_probe_calls.load(Relaxed),m.gv16_probe_hits.load(Relaxed),m.gv16_probe_unmatched.load(Relaxed),m.gv16_reused.load(Relaxed)))?;
   line(report,format!("WINDOW case={} second={} source_total={} unique={} presented_total={} pipeline={} age={} queue={} submit={} get={} select={} present={} interval={} pts_lag={} drop={} rescue={} expire={} pli_flags={} injected={} packets={} errors={} rebuilds={} qfull={} stale={} recovery={} unmatched={} drain_hits={} target_miss={} replaced={}",c.0,window_at-WARM,next,unique,presented,out.lab_pipeline.take(),m.lab_decoder_age.take(),m.lab_queue.take(),m.lab_submit.take(),m.lab_picture.take(),out.lab_select.take(),out.lab_present.take(),out.lab_present_interval.take(),m.lab_pts_distance.take(),cnt.drop,cnt.rescue,cnt.expire,cnt.pli,cnt.injected,cnt.packets,m.decode_errors.load(Relaxed),m.decoder_rebuilds.load(Relaxed),m.queue_full.load(Relaxed),m.gv13_stale_pictures.load(Relaxed),m.gv13_recovery_requests.load(Relaxed),m.public_unknown_pts.load(Relaxed),m.gv10_drain_hits.load(Relaxed),m.public_target_misses.load(Relaxed),out.take_replaced()))?;
   window_at+=5;
  }
  if seconds>=WARM+MEASURE{break;}
  if due==0{std::thread::sleep(Duration::from_micros(500));}
 }
 let n=out.presented_unique.load(Relaxed).saturating_sub(measured_start);let expected_n=MEASURE*u64::from(c.2);
 let fast=out.gv16_under15.load(Relaxed).saturating_sub(measured_under15);
 line(report,format!("GV17_CHECK_END {} checked={} mismatch={} flat={} abs_error_sum={} same_au={}",c.0,m.gv17_checked.load(Relaxed),m.gv17_mismatch.load(Relaxed),m.gv17_flat.load(Relaxed),m.gv17_abs_error.load(Relaxed),m.gv17_same_au.load(Relaxed)))?;
 line(report,format!("GV16_RESULT {} under15={} measured_presented={} under15_pct={:.3} probe_calls={} probe_hits={} probe_unmatched={} decoder_reused={}",c.0,fast,n,100.0*fast as f64/n.max(1)as f64,m.gv16_probe_calls.load(Relaxed),m.gv16_probe_hits.load(Relaxed),m.gv16_probe_unmatched.load(Relaxed),m.gv16_reused.load(Relaxed)))?;
 line(report,format!("CASE_END {} complete={} measured_presented={} expected_source={} coverage_pct={:.3} submitted={} errors={} rebuilds={} qfull={} unknown_pts={} injected_loss={} rtp_dropped={} pli_flags={} recovery={} logger_dropped={}",c.0,!stopped,n,expected_n,n as f64*100.0/expected_n as f64,m.submitted.load(Relaxed),m.decode_errors.load(Relaxed),m.decoder_rebuilds.load(Relaxed),m.queue_full.load(Relaxed),m.public_unknown_pts.load(Relaxed),cnt.injected,cnt.drop,cnt.pli,m.gv13_recovery_requests.load(Relaxed),crate::logger::dropped()))?;
 drop(worker);Ok(if stopped{Outcome::Stopped}else if n==0{Outcome::Failed}else{Outcome::Complete})
}
pub fn run()->Result<()>{
 let sdl=sdl2::init().map_err(anyhow::Error::msg)?;
 let video=sdl.video().map_err(anyhow::Error::msg)?;
 let mut surface=VitaSurface::new(&video)?;
 let ui=egui::Context::default();
 surface.offline_status(&ui,"OpenNOW GV17 AVCDEC Deep Lab","Starting laboratory...",0.0)?;
 if let Err(e)=crate::input::register_vita_controller_mapping(&sdl){crate::log_stream!("LAB_CONTROLLER_MAPPING_ERROR {e}");}
 let controller=sdl.game_controller().ok();
 let _controller=controller.as_ref().and_then(crate::input::open_first_controller);
 let mut events=sdl.event_pump().map_err(anyhow::Error::msg)?;
 let result=(||->Result<String>{
  let dir=crate::logger::frame_stats_path().parent().context("missing log dir")?.to_path_buf();
  let mut report=std::fs::File::create(dir.join("GV17-offline-report.txt"))?;
  line(&mut report,format!("GV17_OFFLINE build={} cases={} no_network=true latency=assembled_AU_to_SDL_present_not_photon status_present_excluded=true",crate::logger::BUILD_ID,CASES.len()))?;
  let(mut finished,mut skipped,mut failed,mut stopped)=(0,0,0,false);
  for (index,c) in CASES.iter().copied().enumerate(){
   if stop_requested(&mut events){stopped=true;break;}
   let outcome=run_case(c,index,&mut surface,&ui,&mut events,&mut report);
   // run_case owns the worker, which is joined before the SDL textures are freed.
   surface.detach_direct_video_output();
   let message=match outcome{
    Ok(Outcome::Complete)=>{finished+=1;continue;}
    Ok(Outcome::Skipped)=>{skipped+=1;"Unsupported decoder/texture format; case skipped".to_owned()}
    Ok(Outcome::Failed)=>{failed+=1;"No usable video frames; inspect report".to_owned()}
    Ok(Outcome::Stopped)=>{stopped=true;break;}
    Err(e)=>{failed+=1;line(&mut report,format!("CASE_ERROR {} {e:#}",c.0))?;format!("Error: {e:#}")}
   };
   surface.offline_status(&ui,&format!("Test {}/{}: {}",index+1,CASES.len(),c.0),&message,(index+1)as f32/CASES.len()as f32)?;
   let until=Instant::now()+Duration::from_secs(2);
   while Instant::now()<until{if stop_requested(&mut events){stopped=true;break;}std::thread::sleep(Duration::from_millis(30));}
   if stopped{break;}
  }
  line(&mut report,format!("LAB_END finished={finished}/{} skipped={skipped} failed={failed} stopped={stopped} complete={} CASE_SKIP_not_eligible=true",CASES.len(),finished==CASES.len()))?;
  Ok(format!("Completed {finished}/{} | skipped {skipped} | failed {failed} | stopped {stopped}",CASES.len()))
 })();
 let (title,message)=match &result{Ok(s)=>("Offline lab finished",s.clone()),Err(e)=>{crate::log_stream!("LAB_FATAL {e:#}");("Offline lab error",format!("{e:#}"))}};
 surface.offline_status(&ui,title,&message,1.0)?;
 // Keep the result visible even when a controller cannot be opened.
 let until=Instant::now()+Duration::from_secs(30);
 while Instant::now()<until{if stop_requested(&mut events){break;}std::thread::sleep(Duration::from_millis(30));}
 result.map(|_|())
}
