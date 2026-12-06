// Adapted from GreenVita XConsole B429 (MPL-2.0), commit e4853be6b2e137ce3b09c67d192a84e2895167d1
//! B406 lab's AUD + minimum 2048-byte filler, bounded for live use.
//! Preserve all coded picture bytes. Only compatible Annex-B AUs are changed.
pub(crate) const MIN_AU:usize=2048;
const MAX_AU:usize=2*1024*1024;
const AUD:[u8;6]=[0,0,0,1,9,0xf0];
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum Normalized{Applied,Bypassed}
fn start(d:&[u8],from:usize)->Option<(usize,usize)>{
    for i in from..d.len(){
        if d[i..].starts_with(&[0,0,0,1]){return Some((i,i+4));}
        if d[i..].starts_with(&[0,0,1]){return Some((i,i+3));}
    }None
}
pub(crate) fn normalize(au:&mut Vec<u8>)->Normalized{
    if au.is_empty()||au.len()>MAX_AU{return Normalized::Bypassed;}
    let Some((0,mut n))=start(au,0)else{return Normalized::Bypassed;};
    let mut begin=0;let mut vcl=false;let mut nals=0usize;
    let mut out=Vec::new();
    // Enough room for source, AUD, minimum filler and the existing API guard tail.
    if out.try_reserve(au.len().max(MIN_AU)+AUD.len()+64+6).is_err(){return Normalized::Bypassed;}
    out.extend_from_slice(&AUD);
    loop{
        let next=start(au,n);let end=next.map_or(au.len(),|v|v.0);
        if n>=end||au[n]&0x80!=0{return Normalized::Bypassed;}
        let kind=au[n]&31;nals+=1;
        if nals>512{return Normalized::Bypassed;}
        // Typical Xbox Main/Baseline AVC, including multiple slices. Leave
        // partitioned, extension, end-of-stream and unknown NALs untouched.
        match kind{1|5=>vcl=true,6|7|8|9|12=>{},_=>return Normalized::Bypassed}
        if kind!=9{out.extend_from_slice(&au[begin..end]);}
        match next{Some((b,p))=>{begin=b;n=p;},None=>break}
    }
    if !vcl{return Normalized::Bypassed;}
    if out.len()<MIN_AU{
        let n=(MIN_AU-out.len()).max(6);
        out.extend_from_slice(&[0,0,0,1,12]);
        out.resize(out.len()+n-6,0xff);out.push(0x80);
    }
    *au=out;Normalized::Applied
}
#[cfg(test)]mod tests{
    use super::*;
    #[test]fn exact_lab_bytes(){
        let original=vec![0,0,0,1,0x67,0x42,0,0,1,0x68,0x80,0,0,0,1,0x65,0x88];
        let mut a=original.clone();assert_eq!(normalize(&mut a),Normalized::Applied);
        assert_eq!(a.len(),MIN_AU);assert_eq!(&a[..6],&AUD);
        assert_eq!(&a[6..6+original.len()],&original);
        let p=6+original.len();assert_eq!(&a[p..p+5],&[0,0,0,1,12]);
        assert!(a[p+5..MIN_AU-1].iter().all(|&b|b==0xff));assert_eq!(a[MIN_AU-1],0x80);
        let once=a.clone();assert_eq!(normalize(&mut a),Normalized::Applied);assert_eq!(a,once);
    }
    #[test]fn large_and_existing_aud(){
        let mut a=vec![0,0,1,9,0x30,0,0,1,0x61];a.resize(3000,0xff);
        let original=a.clone();assert_eq!(normalize(&mut a),Normalized::Applied);
        assert_eq!(&a[..6],&AUD);assert_eq!(&a[6..],&original[5..]);
    }
    #[test]fn bypass_preserves_bytes(){
        for mut a in [vec![],vec![1,2,3],vec![0,0,1,0x67,0x80],vec![0,0,1,0x61,0x80,0,0,1,0x0a,0x80],vec![0,0,1,0x81,0x80],vec![0,0,1]]{
            let old=a.clone();assert_eq!(normalize(&mut a),Normalized::Bypassed);assert_eq!(a,old);
        }
    }
    #[test]fn min_edge_and_multiple_slices(){
        let mut a=vec![0,0,1,0x61,0x80,0,0,1,0x61];a.resize(MIN_AU-7,0xff);
        assert_eq!(normalize(&mut a),Normalized::Applied);assert_eq!(a.len(),MIN_AU+5);
    }
}
