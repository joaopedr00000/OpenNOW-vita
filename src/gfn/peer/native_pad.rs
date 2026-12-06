//! Independent handheld analog sampling, adapted from the B429 native input architecture.
//! SDL owns buttons, touch, pointer, mappings and external controllers.
use super::{GamepadInput, PeerCommand};
use std::sync::{Arc,Mutex};
use std::sync::atomic::{AtomicBool,AtomicU64,Ordering};
use std::time::{Duration,Instant};
use tokio::sync::mpsc::UnboundedSender;
static POLLS:AtomicU64=AtomicU64::new(0);
static SENT:AtomicU64=AtomicU64::new(0);
static FALLBACK:AtomicU64=AtomicU64::new(0);
pub(super) fn stats()->String {format!("native_polls={} native_changes={} sdl_fallback={}",POLLS.load(Ordering::Relaxed),SENT.load(Ordering::Relaxed),FALLBACK.load(Ordering::Relaxed))}
type Axes=[i16;4];
#[derive(Default)]
struct State {base:Option<(GamepadInput,Instant)>,raw:Option<(Axes,Instant)>}
pub(super) struct Sampler { state:Arc<Mutex<State>>, running:Arc<AtomicBool> }
fn overlay(mut p:GamepadInput,a:Axes)->GamepadInput {p.left_stick_x=a[0];p.left_stick_y=a[1];p.right_stick_x=a[2];p.right_stick_y=a[3];p}
impl Sampler {
    pub(super) fn new(tx:UnboundedSender<PeerCommand>)->Self {
        let state=Arc::new(Mutex::new(State::default()));
        let running=Arc::new(AtomicBool::new(true));
        #[cfg(target_os="vita")]
        if !std::path::Path::new("ux0:/data/opennow/sdl-input").exists() {
            let state=state.clone();let running=running.clone();
            let _=std::thread::Builder::new().name("opennow-native-pad".into()).spawn(move||{
                let mut cache=hardware::Cache::default();
                let mut previous=None;
                while running.load(Ordering::Acquire) && !tx.is_closed() {
                    let reading=hardware::sample(&mut cache);
                    let now=Instant::now();
                    if let Ok(mut s)=state.lock() {
                        s.raw=reading.map(|a|(a,now));
                        if let Some(a)=reading {
                            POLLS.fetch_add(1,Ordering::Relaxed);
                            if previous!=Some(a) {
                                if let Some((base,at))=s.base.filter(|(_,at)|at.elapsed()<Duration::from_millis(50)) {
                                    let _=at;
                                    if running.load(Ordering::Acquire) {
                                        if tx.send(PeerCommand::Gamepad(overlay(base,a),now)).is_ok(){SENT.fetch_add(1,Ordering::Relaxed);}
                                    }
                                }
                            }
                        }
                        previous=reading;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
            });
        }
        #[cfg(not(target_os="vita"))] let _=tx;
        Self{state,running}
    }
    pub(super) fn submit(&self,input:GamepadInput,tx:&UnboundedSender<PeerCommand>){
        let now=Instant::now();
        if let Ok(mut s)=self.state.lock(){
            s.base=Some((input,now));
            let pad=if let Some((a,_))=s.raw.filter(|(_,at)|at.elapsed()<Duration::from_millis(20)){overlay(input,a)}else{FALLBACK.fetch_add(1,Ordering::Relaxed);input};
            let _=tx.send(PeerCommand::Gamepad(pad,now));
        }else{let _=tx.send(PeerCommand::Gamepad(input,now));}
    }
    pub(super) fn stop(&self){self.running.store(false,Ordering::Release);if let Ok(mut s)=self.state.lock(){s.base=None;s.raw=None;}}
}
impl Drop for Sampler{fn drop(&mut self){self.stop();}}
#[cfg(target_os="vita")]
mod hardware {
    use super::*;
    #[repr(C)]
    #[derive(Default)]
    struct Pad {timestamp:u64,buttons:u32,lx:u8,ly:u8,rx:u8,ry:u8,extra:[u8;16]}
    const _:()=assert!(std::mem::size_of::<Pad>()==32);
    #[link(name="SceCtrl_stub",kind="static")]
    unsafe extern "C" {
        fn sceCtrlPeekBufferPositive(port:i32,pad:*mut Pad,count:i32)->i32;
        fn sceCtrlGetControllerPortInfo(info:*mut [u8;16])->i32;
    }
    #[derive(Default)] pub(super) struct Cache {checked:Option<Instant>,handheld:bool}
    fn axis(x:u8)->i16 {if x>=128 {((i32::from(x)-128)*32767/127) as i16} else {((i32::from(x)-128)*256) as i16}}
    pub(super) fn sample(c:&mut Cache)->Option<Axes>{
        if c.checked.is_none_or(|at|at.elapsed()>=Duration::from_millis(100)){
            let mut ports=[0u8;16];
            c.handheld=unsafe{sceCtrlGetControllerPortInfo(&mut ports)}>=0 && ports[0]==1 && ports[1..5].iter().all(|p|*p==0);
            c.checked=Some(Instant::now());
        }
        if !c.handheld{return None;}
        let mut p=Pad::default();
        if unsafe{sceCtrlPeekBufferPositive(0,&mut p,1)}<=0 || p.buttons&0x10000!=0{return None;}
        Some([axis(p.lx),axis(p.ly).saturating_neg(),axis(p.rx),axis(p.ry).saturating_neg()])
    }
}
