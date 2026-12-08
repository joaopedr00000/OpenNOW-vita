//! GV18 bounded audio queue policy, host-testable.
pub const AUDIO_START_MS:u32=75;
pub fn audio_raise(target:u32,dry:bool)->u32{(target+if dry{10}else{5}).min(110)}
pub fn audio_relax(target:u32,low:u32,samples:u32)->u32{
    if samples>=100 && low!=u32::MAX && low>=25{target.saturating_sub(5).max(65)}else{target}
}
pub fn audio_rate(depth:u32,target:u32,playing:bool)->i8{
    if !playing{return 0;}
    if depth>=target+30{-2}else if depth>=target+16{-1}else if depth+35<=target{2}else if depth+25<=target{1}else{0}
}
// Preserve interleaved stereo; no allocation, keep both endpoints.
pub fn stretch_stereo(input:&[i16],out:&mut[i16],pct:usize)->usize{
    let n=input.len()/2;
    let extra=n*pct.min(2)/100;
    let frames=n+extra;
    assert!(out.len()>=frames*2);
    if n<2 || extra==0{out[..n*2].copy_from_slice(&input[..n*2]);return n;}
    let denom=(frames-1)as i32;
    for i in 0..frames{
        let pos=i as i32*(n-1)as i32;let j=(pos/denom)as usize;let f=pos%denom;let k=(j+1).min(n-1);
        for ch in 0..2{out[i*2+ch]=((i32::from(input[j*2+ch])*(denom-f)+i32::from(input[k*2+ch])*f)/denom)as i16;}
    }
    frames
}
#[cfg(test)]mod tests{
 use super::*;
 #[test]fn bounded_target(){assert_eq!(audio_raise(105,true),110);assert_eq!(audio_raise(75,false),80);assert_eq!(audio_relax(65,30,100),65);assert_eq!(audio_relax(90,u32::MAX,100),90);assert_eq!(audio_relax(90,25,99),90);assert_eq!(audio_relax(90,25,100),85);}
 #[test]fn rate_deadband(){assert_eq!(audio_rate(0,75,false),0);assert_eq!(audio_rate(50,75,true),1);assert_eq!(audio_rate(40,75,true),2);assert_eq!(audio_rate(75,75,true),0);assert_eq!(audio_rate(91,75,true),-1);assert_eq!(audio_rate(105,75,true),-2);}
 #[test]fn stereo(){let src:Vec<i16>=(0..480).flat_map(|x|[x,-x]).collect();let mut out=vec![0;1000];let n=stretch_stereo(&src,&mut out,2);assert_eq!(n,489);assert_eq!(&out[..2],&src[..2]);assert_eq!(&out[(n-1)*2..n*2],&src[958..]);assert!(out[..n*2].chunks_exact(2).all(|v|v[0]==-v[1]));}
}

// GV19: one reuse per unstable episode; resets/rebuilds cannot replenish it.
#[derive(Default)]
pub struct RecoveryBudget{active:bool,reused:bool,fresh:u8}
impl RecoveryBudget{
 pub fn begin(&mut self){self.active=true;self.fresh=0;}
 pub fn active(&self)->bool{self.active}
 pub fn allow_reuse(&mut self)->bool{
  if !self.active || self.reused{return false;}
  self.reused=true;true
 }
 pub fn bad_picture(&mut self){self.fresh=0;}
 pub fn fresh_picture(&mut self)->bool{
  if !self.active{return false;}
  self.fresh=self.fresh.saturating_add(1);
  if self.fresh<12{return false;}
  *self=Self::default();true
 }
 pub fn retry_due(&self,elapsed_ms:u64,bad:bool)->bool{
  self.active && (elapsed_ms>=1000 || (elapsed_ms>=350 && bad))
 }
}
pub fn audio_defer(depth:u32,target:u32)->bool{depth>=target+20}
pub fn audio_resume(target:u32,rebuffering:bool)->u32{
 if rebuffering{target.saturating_sub(15).max(60)}else{target}
}
#[cfg(test)]mod gv19_tests{
 use super::*;
 #[test]fn reuse_budget_survives_failures(){
  let mut b=RecoveryBudget::default();b.begin();assert!(b.allow_reuse());
  for _ in 0..11{assert!(!b.fresh_picture());}
  b.bad_picture();assert!(!b.fresh_picture());b.begin();assert!(!b.allow_reuse());
  for _ in 0..11{assert!(!b.fresh_picture());}
  assert!(b.fresh_picture());assert!(!b.active());
  b.begin();assert!(b.allow_reuse());
 }
 #[test]fn bounded_retry_even_without_error(){
  let mut b=RecoveryBudget::default();b.begin();assert!(!b.retry_due(349,true));assert!(b.retry_due(350,true));assert!(!b.retry_due(999,false));assert!(b.retry_due(1000,false));
 }
 #[test]fn audio_backpressure(){
  assert!(!audio_defer(94,75));assert!(audio_defer(95,75));
  assert_eq!(audio_resume(75,true),60);assert_eq!(audio_resume(110,true),95);assert_eq!(audio_resume(75,false),75);
 }
}
