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
