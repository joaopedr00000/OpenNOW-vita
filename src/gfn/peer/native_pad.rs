//! B429 native sampling adapted to GFN's existing XInput mappings.
//! Front gestures, Back, and external controllers remain SDL-owned.
use super::{GamepadInput,PeerCommand};
use std::sync::{Arc,Mutex};
use std::sync::atomic::{AtomicBool,AtomicU64,Ordering};
use std::time::{Duration,Instant};
use tokio::sync::mpsc::UnboundedSender;
static POLLS:AtomicU64=AtomicU64::new(0);
static SENT:AtomicU64=AtomicU64::new(0);
static FALLBACK:AtomicU64=AtomicU64::new(0);
static RAW_CHANGES:AtomicU64=AtomicU64::new(0);
static REPEATS:AtomicU64=AtomicU64::new(0);
pub(super) fn stats()->String {format!("native_polls={} native_changes={} sdl_fallback={} raw_changes={} repeated_hw={}",POLLS.load(Ordering::Relaxed),SENT.load(Ordering::Relaxed),FALLBACK.load(Ordering::Relaxed),RAW_CHANGES.load(Ordering::Relaxed),REPEATS.load(Ordering::Relaxed))}
#[derive(Clone,Copy,PartialEq,Eq)]
struct Raw {axes:[i16;4],buttons:u16,shoulders:u16,rear:Option<[bool;4]>}
#[derive(Clone,Copy)]
struct Config {swap:bool,quadrant:bool,pressure:u8}
impl Config {fn read()->Self{Self{swap:crate::gfn::stream_prefs::trigger_swap_enabled(),quadrant:crate::gfn::stream_prefs::rear_touch_mode()==crate::gfn::stream_prefs::RearTouchMode::Quadrant,pressure:crate::gfn::stream_prefs::trigger_intensity().value()}}}
#[derive(Default)]
struct State {base:Option<(GamepadInput,Instant)>,raw:Option<(Raw,Instant)>,config:Option<Config>}
pub(super) struct Sampler {state:Arc<Mutex<State>>,running:Arc<AtomicBool>}
fn overlay(mut p:GamepadInput,a:Raw,c:Config)->GamepadInput {
    p.left_stick_x=a.axes[0];p.left_stick_y=a.axes[1];p.right_stick_x=a.axes[2];p.right_stick_y=a.axes[3];
    // Native face/dpad/start, no Back (UI owns it).
    p.buttons=(p.buttons&!0xf01f)|a.buttons;
    if let Some([l,r,ls,rs])=a.rear {
        p.buttons&=!0x0300;
        if c.swap {
            p.left_trigger=if a.shoulders&0x100!=0{255}else{0};
            p.right_trigger=if a.shoulders&0x200!=0{255}else{0};
            if l{p.buttons|=0x100;}if r{p.buttons|=0x200;}
        }else{
            p.buttons|=a.shoulders;
            p.left_trigger=if l{c.pressure}else{0};p.right_trigger=if r{c.pressure}else{0};
        }
        // Front click state is already included in SDL snapshot; OR in rear native clicks.
        if ls{p.buttons|=0x40;}if rs{p.buttons|=0x80;}
    }
    p
}
impl Sampler {
    pub(super) fn new(tx:UnboundedSender<PeerCommand>)->Self{
        let state=Arc::new(Mutex::new(State::default()));let running=Arc::new(AtomicBool::new(true));
        #[cfg(target_os="vita")]
        if !std::path::Path::new("ux0:/data/opennow-vita-test/sdl-input").exists(){
            let state=state.clone();let running=running.clone();
            let _=std::thread::Builder::new().name("opennow-native-pad".into()).spawn(move||{
                let mut cache=hardware::Cache::default();let mut prev=None;let mut last_stamp=None;let mut fresh_at=Instant::now();
                let mut config=Config::read();let mut checked=Instant::now();
                while running.load(Ordering::Acquire)&&!tx.is_closed(){
                    if checked.elapsed()>=Duration::from_millis(250){config=Config::read();checked=Instant::now();}
                    let now=Instant::now();let sample=hardware::sample(&mut cache,config);
                    let mut raw=None;
                    if let Some((reading,stamp))=sample{
                        POLLS.fetch_add(1,Ordering::Relaxed);
                        if last_stamp!=Some(stamp){last_stamp=Some(stamp);fresh_at=now;}else{REPEATS.fetch_add(1,Ordering::Relaxed);}
                        if fresh_at.elapsed()<Duration::from_millis(30){raw=Some(reading);}
                    }
                    if let Ok(mut s)=state.lock(){
                        s.config=Some(config);s.raw=raw.map(|a|(a,now));
                        if raw!=prev{
                            RAW_CHANGES.fetch_add(1,Ordering::Relaxed);
                            if let Some((base,_))=s.base.filter(|(_,at)|at.elapsed()<Duration::from_millis(50)){
                                let pad=raw.map_or(base,|a|overlay(base,a,config));
                                if running.load(Ordering::Acquire)&&tx.send(PeerCommand::Gamepad(pad,now)).is_ok(){SENT.fetch_add(1,Ordering::Relaxed);}
                            }
                        }
                        prev=raw;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
            });
        }
        #[cfg(not(target_os="vita"))]let _=tx;
        Self{state,running}
    }
    pub(super) fn submit(&self,input:GamepadInput,tx:&UnboundedSender<PeerCommand>){
        let now=Instant::now();if let Ok(mut s)=self.state.lock(){
            s.base=Some((input,now));
            let pad=if let (Some((a,_)),Some(c))=(s.raw.filter(|(_,at)|at.elapsed()<Duration::from_millis(20)),s.config){overlay(input,a,c)}else{FALLBACK.fetch_add(1,Ordering::Relaxed);input};
            let _=tx.send(PeerCommand::Gamepad(pad,now));
        }else{let _=tx.send(PeerCommand::Gamepad(input,now));}
    }
    pub(super) fn stop(&self){self.running.store(false,Ordering::Release);if let Ok(mut s)=self.state.lock(){s.base=None;s.raw=None;}}
}
impl Drop for Sampler{fn drop(&mut self){self.stop();}}
#[cfg(target_os="vita")]
mod hardware{
    use super::*;
    #[repr(C)]#[derive(Default)]
    struct Pad{timestamp:u64,buttons:u32,lx:u8,ly:u8,rx:u8,ry:u8,extra:[u8;16]}
    #[repr(C)]#[derive(Default,Clone,Copy)]struct Touch{id:u8,force:u8,x:i16,y:i16,reserved:[u8;8],info:u16}
    #[repr(C)]#[derive(Default)]struct TouchData{timestamp:u64,status:u32,count:u32,reports:[Touch;8]}
    #[repr(C)]struct Panel{min_x:i16,min_y:i16,max_x:i16,max_y:i16,rest:[u8;40]}
    const _:()=assert!(std::mem::size_of::<Pad>()==32);
    const _:()=assert!(std::mem::size_of::<TouchData>()==144);
    const _:()=assert!(std::mem::size_of::<Panel>()==48);
    #[link(name="SceCtrl_stub",kind="static")]unsafe extern "C"{fn sceCtrlPeekBufferPositive(port:i32,pad:*mut Pad,count:i32)->i32;fn sceCtrlGetControllerPortInfo(info:*mut [u8;16])->i32;}
    #[link(name="SceTouch_stub",kind="static")]unsafe extern "C"{fn sceTouchPeek(port:u32,data:*mut TouchData,count:i32)->i32;fn sceTouchGetPanelInfo(port:u32,info:*mut Panel)->i32;}
    #[derive(Default)]pub(super) struct Cache{checked:Option<Instant>,handheld:bool,panel:Option<(i32,i32)>}
    fn axis(x:u8)->i16{if x>=128{((i32::from(x)-128)*32767/127) as i16}else{((i32::from(x)-128)*256) as i16}}
    pub(super) fn sample(c:&mut Cache,config:Config)->Option<(Raw,u64)>{
        if c.checked.is_none_or(|at|at.elapsed()>=Duration::from_millis(100)){let mut ports=[0u8;16];c.handheld=unsafe{sceCtrlGetControllerPortInfo(&mut ports)}>=0&&ports[0]==1&&ports[1..5].iter().all(|p|*p==0);c.checked=Some(Instant::now());}
        if !c.handheld{return None;}
        let mut p=Pad::default();if unsafe{sceCtrlPeekBufferPositive(0,&mut p,1)}<=0||p.buttons&0x10000!=0{return None;}
        let mut buttons=0u16;for (src,dst) in [(0x10,1),(0x40,2),(0x80,4),(0x20,8),(8,0x10),(0x4000,0x1000),(0x2000,0x2000),(0x8000,0x4000),(0x1000,0x8000)]{if p.buttons&src!=0{buttons|=dst;}}
        if c.panel.is_none(){let mut panel=Panel{min_x:0,min_y:0,max_x:0,max_y:0,rest:[0;40]};if unsafe{sceTouchGetPanelInfo(1,&mut panel)}>=0{c.panel=Some(((i32::from(panel.min_x)+i32::from(panel.max_x))/2,(i32::from(panel.min_y)+i32::from(panel.max_y))/2));}}
        let rear=c.panel.and_then(|(mx,my)|{let mut t=TouchData::default();if unsafe{sceTouchPeek(1,&mut t,1)}<=0{return None;}let mut r=[false;4];for x in t.reports.iter().take((t.count as usize).min(8)){let side=usize::from(i32::from(x.x)>=mx);let lower=config.quadrant&&i32::from(x.y)>=my;r[side+if lower{2}else{0}]=true;}Some(r)});
        Some((Raw{axes:[axis(p.lx),axis(p.ly).saturating_neg(),axis(p.rx),axis(p.ry).saturating_neg()],buttons,shoulders:(p.buttons&0x300) as u16,rear},p.timestamp))
    }
}
