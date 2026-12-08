//! Independent session profiles; immutable for the lifetime of the app.
use std::sync::OnceLock;
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Profile{Baseline,Network,Network6,Texture,Audio,Integrity,Nv12,Partial,Combined}
impl Profile{
    pub fn parse(s:&str)->Option<Self>{Some(match s.trim(){
        "baseline"=>Self::Baseline,"network"=>Self::Network,"network6"=>Self::Network6,
        "texture"=>Self::Texture,"audio"=>Self::Audio,"integrity"=>Self::Integrity,
        "nv12"=>Self::Nv12,"partial"=>Self::Partial,"combined"=>Self::Combined,_=>return None})}
    pub fn network(self)->bool{matches!(self,Self::Network|Self::Network6|Self::Combined)}
    pub fn ceiling(self)->Option<u32>{if self==Self::Network6{Some(6)}else if self.network(){Some(8)}else{None}}
    pub fn texture(self)->bool{matches!(self,Self::Texture|Self::Combined|Self::Nv12)}
    pub fn audio(self)->bool{matches!(self,Self::Audio|Self::Combined)}
}
static OFFLINE:std::sync::atomic::AtomicU8=std::sync::atomic::AtomicU8::new(0);
pub fn set_offline_profile(p:Profile){OFFLINE.store(match p{Profile::Baseline=>1,Profile::Texture=>2,Profile::Nv12=>3,_=>1},std::sync::atomic::Ordering::Release);}
pub fn profile()->Profile{
    match OFFLINE.load(std::sync::atomic::Ordering::Acquire){1=>return Profile::Baseline,2=>return Profile::Texture,3=>return Profile::Nv12,_=>{}}
    static PROFILE:OnceLock<Profile>=OnceLock::new();
    *PROFILE.get_or_init(||std::fs::read_to_string("ux0:/data/opennow/gv15-profile.txt").ok().and_then(|s|Profile::parse(&s)).unwrap_or(Profile::Combined))
}
// Passive congestion evidence, not an estimate of propagation delay or link capacity.
pub struct Congestion{pub requested:u32,ceiling:u32,base:Option<u32>,bad:u8,good:u8,cooldown:u8}
impl Congestion{
    pub fn new(ceiling:u32)->Self{Self{requested:ceiling,ceiling,base:None,bad:0,good:0,cooldown:0}}
    pub fn observe(&mut self,rtt:Option<u32>,jitter:f32,drop_rate:f32,loss:f32)->Option<u32>{
        self.cooldown=self.cooldown.saturating_sub(1);
        if let Some(r)=rtt.filter(|r|*r>0){self.base=Some(self.base.map_or(r,|b|b.min(r)));}
        let inflated=rtt.zip(self.base).is_some_and(|(r,b)|r>b.saturating_add(45));
        let stressed=(inflated && (jitter>=8.0 || drop_rate>=1.0)) || drop_rate>=5.0 || loss>=2.0;
        let clean=rtt.is_some()&&!inflated&&jitter<6.0&&drop_rate==0.0&&loss<0.5;
        self.bad=if stressed{self.bad.saturating_add(1)}else{0};
        self.good=if clean{self.good.saturating_add(1)}else{0};
        if self.cooldown>0{return None;}
        let next=if self.bad>=3{self.requested.saturating_sub(1).max(5).min(self.ceiling)}
            else if self.good>=30{self.requested.saturating_add(1).min(self.ceiling)}else{return None;};
        if next==self.requested{return None;}
        self.requested=next;self.bad=0;self.good=0;self.cooldown=12;Some(next)
    }
}
pub fn median_probe(samples:&mut [u32])->Option<u32>{
    if samples.len()<2{return None;}
    samples.sort_unstable();
    let n=samples.len();Some(if n%2==1{samples[n/2]}else{((u64::from(samples[n/2-1])+u64::from(samples[n/2]))/2)as u32})
}
#[cfg(test)]mod tests{
    use super::*;
    #[test]fn profile_isolation(){assert_eq!(Profile::parse("baseline\n"),Some(Profile::Baseline));assert!(!Profile::Baseline.texture());assert!(!Profile::Network.audio());assert_eq!(Profile::Network6.ceiling(),Some(6));assert!(Profile::Combined.texture()&&Profile::Combined.audio()&&Profile::Combined.network());}
    #[test]fn distance_alone_is_not_congestion(){let mut c=Congestion::new(8);for _ in 0..60{assert_eq!(c.observe(Some(145),3.0,0.0,0.0),None);}assert_eq!(c.requested,8);}
    #[test]fn stress_and_cooldown(){let mut c=Congestion::new(8);c.observe(Some(130),3.0,0.0,0.0);for _ in 0..2{assert_eq!(c.observe(Some(230),20.0,5.0,0.0),None);}assert_eq!(c.observe(Some(230),20.0,5.0,0.0),Some(7));for _ in 0..11{assert_eq!(c.observe(Some(230),20.0,5.0,0.0),None);}assert_eq!(c.observe(Some(230),20.0,5.0,0.0),Some(6));}
    #[test]fn median_rejects_single_success(){assert_eq!(median_probe(&mut [20]),None);assert_eq!(median_probe(&mut [132,500,130]),Some(132));assert_eq!(median_probe(&mut [20,24]),Some(22));}
}

 // GV16 offline-only policy. Set only between cases, after joining previous worker.
 static LAB_TEXTURES:std::sync::atomic::AtomicU8=std::sync::atomic::AtomicU8::new(0);
 static LAB_PROBE_US:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
 static LAB_REUSE:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
 pub fn set_gv16(textures:u8,probe_us:u64,reuse:bool){
     use std::sync::atomic::Ordering::Release;
     LAB_TEXTURES.store(textures,Release);LAB_PROBE_US.store(probe_us,Release);LAB_REUSE.store(reuse,Release);
 }
 pub fn texture_count(default:usize)->usize{let n=LAB_TEXTURES.load(std::sync::atomic::Ordering::Acquire);if (2..=4).contains(&n){n as usize}else{default}}
 pub fn texture_guard()->bool{texture_count(if profile().texture(){4}else{3})>=4}
 pub fn probe_us()->u64{LAB_PROBE_US.load(std::sync::atomic::Ordering::Acquire)}
 pub fn reuse_decoder()->bool{LAB_REUSE.load(std::sync::atomic::Ordering::Acquire)}

 // GV17: these options are set before creating the worker and decoder.
 static GV17_FIXTURE:std::sync::atomic::AtomicU8=std::sync::atomic::AtomicU8::new(0);
 static GV17_REFS:std::sync::atomic::AtomicU8=std::sync::atomic::AtomicU8::new(1);
 static GV17_PUBLIC:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
 static GV17_RAW:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
 pub fn set_gv17(fixture:u8,refs:u8,public:bool,raw:bool){
     use std::sync::atomic::Ordering::Release;
     GV17_FIXTURE.store(fixture,Release);GV17_REFS.store(refs,Release);GV17_PUBLIC.store(public,Release);GV17_RAW.store(raw,Release);
 }
 pub fn gv17_fixture()->u8{GV17_FIXTURE.load(std::sync::atomic::Ordering::Acquire)}
 pub fn gv17_refs()->u32{u32::from(GV17_REFS.load(std::sync::atomic::Ordering::Acquire).clamp(1,4))}
 pub fn gv17_public()->bool{GV17_PUBLIC.load(std::sync::atomic::Ordering::Acquire)}
 pub fn gv17_raw()->bool{GV17_RAW.load(std::sync::atomic::Ordering::Acquire)}
