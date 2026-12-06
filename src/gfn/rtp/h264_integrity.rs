//! Validate the RTP payload structure before reassembling an H.264 access unit.
//! The caller checks sequence continuity and orders packets first.
pub(super) fn valid_au<'a>(packets: impl IntoIterator<Item=&'a [u8]>) -> bool {
    let mut fragment: Option<u8> = None;
    let mut seen = false;
    for p in packets {
        let Some(&head)=p.first() else {return false;};
        if head&0x80!=0{return false;}
        match head&31 {
            1..=23 => {if fragment.is_some() || p.len()<2{return false;} seen=true;}
            24 => {
                if fragment.is_some(){return false;}
                let mut pos=1;
                let mut count=0;
                while pos<p.len(){
                    if p.len()-pos<2{return false;}
                    let size=u16::from_be_bytes([p[pos],p[pos+1]]) as usize;
                    pos+=2;
                    if size<2 || size>p.len()-pos{return false;}
                    let n=p[pos];
                    if n&0x80!=0 || !(1..=23).contains(&(n&31)){return false;}
                    pos+=size;count+=1;
                }
                if count==0{return false;} seen=true;
            }
            28 => {
                if p.len()<3{return false;}
                let h=p[1];let start=h&0x80!=0;let end=h&0x40!=0;
                if h&0x20!=0 || !(1..=23).contains(&(h&31)) || (start&&end){return false;}
                let nal=(head&0x60)|(h&31);
                if start{
                    if fragment.is_some(){return false;}
                    fragment=Some(nal);
                }else if fragment!=Some(nal){return false;}
                if end{fragment=None;seen=true;}
            }
            _=>return false,
        }
    }
    seen && fragment.is_none()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]fn complete_fu(){assert!(valid_au([&[0x7c,0x85,1][..],&[0x7c,0x05,2][..],&[0x7c,0x45,3][..]]));}
    #[test]fn missing_end(){assert!(!valid_au([&[0x7c,0x85,1][..],&[0x7c,0x05,2][..]]));}
    #[test]fn orphan_end(){assert!(!valid_au([&[0x7c,0x45,1][..]]));}
    #[test]fn interrupted_fu(){assert!(!valid_au([&[0x7c,0x85,1][..],&[0x61,1][..]]));}
    #[test]fn malformed_stap(){assert!(!valid_au([&[0x78,0,4,0x67,1][..]]));}
    #[test]fn valid_stap(){assert!(valid_au([&[0x78,0,2,0x67,1,0,2,0x68,2][..],&[0x65,3][..]]));}
    #[test]fn forbidden_bit(){assert!(!valid_au([&[0xe1,1][..]]));}
    #[test]fn inconsistent_nal(){assert!(!valid_au([&[0x7c,0x85,1][..],&[0x5c,0x45,2][..]]));}
}
