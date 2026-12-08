// Ported from GreenVita XConsole B429, MPL-2.0; e4853be6b2e137ce3b09c67d192a84e2895167d1.
//! Bounded PTS mapping; never guesses frame identity.
use std::collections::VecDeque;
const CAP:usize=32;
pub(crate) struct Pending<T>{items:VecDeque<(u64,T)>}
impl<T> Pending<T>{
    pub fn new()->Self{Self{items:VecDeque::with_capacity(CAP)}}
    pub fn push(&mut self,id:u64,t:T){if self.items.len()==CAP{self.items.pop_front();}self.items.push_back((id,t));}
    pub fn take(&mut self,id:u64)->Option<T>{let i=self.items.iter().position(|(key,_)|*key==id)?;self.items.remove(i).map(|(_,v)|v)}
    pub fn len(&self)->usize{self.items.len()}
}
#[cfg(test)] mod tests{use super::*;
#[test]fn reordered(){let mut p=Pending::new();p.push(1500,10);p.push(3000,20);p.push(4500,30);assert_eq!(p.take(1500),Some(10));assert_eq!(p.take(4500),Some(30));assert_eq!(p.take(3000),Some(20));assert_eq!(p.take(1500),None);}
#[test]fn bounded(){let mut p=Pending::new();for i in 0..40{p.push(i,i);}assert_eq!(p.len(),CAP);assert_eq!(p.take(0),None);assert_eq!(p.take(u64::MAX),None);assert_eq!(p.take(39),Some(39));}}

/// Keep decoder input backed by an initialized 64-byte tail, while passing only
/// the original compressed byte count to the API. The owned AU is consumed once.
pub(crate) fn pad_access_unit(data:&mut Vec<u8>)->Result<u32,&'static str>{
    let size=data.len();
    if size==0 || size>u32::MAX as usize-64 {return Err("invalid AVC input size");}
    data.try_reserve(64).map_err(|_|"AVC input padding allocation failed")?;
    data.resize(size+64,0);
    Ok(size as u32)
}
#[cfg(test)]mod padding_tests{
    use super::*;
    #[test]fn length_excludes_initialized_tail(){
        let mut au=vec![0,0,0,1,0x65,0xff];
        let original=au.clone();
        assert_eq!(pad_access_unit(&mut au),Ok(6));
        assert_eq!(&au[..6],&original[..]);
        assert_eq!(au.len(),70);
        assert!(au[6..].iter().all(|&b|b==0));
    }
    #[test]fn empty_is_rejected(){assert!(pad_access_unit(&mut vec![]).is_err());}
}

// RTP video timestamps use a 90 kHz clock. Maintain monotonic decoder IDs,
// including RTP wraparound and discontinuities; never infer returned identity.
#[derive(Default)]
pub(crate) struct PtsClock{last:Option<u32>,pts:u64}
impl PtsClock{
    pub fn next(&mut self,rtp:u32,period_us:Option<u64>)->u64{
        let nominal=period_us.filter(|v|(8_000..=100_000).contains(v)).map(|v|v*90/1000).unwrap_or(1500);
        let step=self.last.replace(rtp).map(|old|u64::from(rtp.wrapping_sub(old))).filter(|d|(720..=9000).contains(d)).unwrap_or(nominal);
        self.pts=self.pts.saturating_add(step.max(1));self.pts
    }
}
/// Switch only after eight consistent RTP frame intervals; isolated gaps don't
/// change cadence. Intermediate rates retain the existing smoothed estimate.
#[derive(Default)]
pub(crate) struct Cadence{active:u8,candidate:u8,run:u8}
impl Cadence{
    pub fn observe(&mut self,us:u64)->Option<(u8,u8)>{
        let rate=match us{13_000..=20_000=>60,27_000..=40_000=>30,_=>0};
        if rate==0 || rate==self.active{self.candidate=0;self.run=0;return None;}
        if self.candidate!=rate{self.candidate=rate;self.run=1;}else{self.run=self.run.saturating_add(1);}
        if self.run<8{return None;}
        let old=self.active;self.active=rate;self.run=0;Some((old,rate))
    }
    pub fn period(&self,fallback:Option<u64>)->Option<u64>{match self.active{30=>Some(33_333),60=>Some(16_667),_=>fallback}}
}
/// Bound the normal queue to 4–6 AUs. A new decoder or recovery
/// keyframe gets all six slots so startup/IDR bursts can make progress.
pub(crate) fn queue_limit(period:Option<u64>,primed:bool,clean_idr:bool)->usize{
    if !primed || clean_idr{return 6;}
    let fps=period.filter(|v|*v>0).map(|v|1_000_000/v).unwrap_or(30);
    // Absorb a short burst at 30 fps without dropping a compressed reference.
    4+((fps.saturating_sub(30).min(25)*2+12)/25) as usize
}
/// Saturation is not a decoder failure. Keep the current generation and
/// drain its already accepted prefix; do not resume dependent pictures until IDR.
#[derive(Default)]
pub(crate) struct QueueRecovery{waiting:bool}
impl QueueRecovery{
    pub fn accepts(&self,idr:bool)->bool{!self.waiting||idr}
    pub fn rejected(&mut self)->bool{let first=!self.waiting;self.waiting=true;first}
    pub fn accepted(&mut self,idr:bool)->bool{if self.waiting&&idr{self.waiting=false;true}else{false}}
    pub fn waiting(&self)->bool{self.waiting}
    pub fn clear(&mut self){self.waiting=false;}
}
pub(crate) fn has_vcl(mask:u32)->bool{mask&((0b11111<<1)|(0b111<<19))!=0}
#[cfg(test)]mod cadence_tests{
    use super::*;
    #[test]fn pts_tracks_rates_wrap_and_discontinuity(){
        let mut c=PtsClock::default();
        let a=c.next(u32::MAX-999,Some(16_667));
        let b=c.next(500,Some(16_667));assert_eq!(b-a,1500);
        let d=c.next(3500,Some(33_333));assert_eq!(d-b,3000);
        let e=c.next(100_000,Some(33_333));assert_eq!(e-d,2999);
        assert!(c.next(100_000,Some(33_333))>e);
    }
    #[test]fn hysteresis_and_queue_budget(){
        let mut c=Cadence::default();
        for _ in 0..7{assert_eq!(c.observe(16_667),None);}
        assert_eq!(c.observe(16_667),Some((0,60)));
        assert_eq!(c.observe(33_333),None);assert_eq!(c.observe(16_667),None);
        for _ in 0..7{assert_eq!(c.observe(33_333),None);}
        assert_eq!(c.observe(33_333),Some((60,30)));
        assert_eq!(c.period(None),Some(33_333));
        for _ in 0..7{assert_eq!(c.observe(16_667),None);}
        assert_eq!(c.observe(16_667),Some((30,60)));
        assert_eq!(queue_limit(Some(33_333),true,false),4);assert_eq!(queue_limit(Some(16_667),true,false),6);
        assert_eq!(queue_limit(None,true,false),4);assert_eq!(queue_limit(Some(0),true,false),4);
        assert_eq!(queue_limit(Some(33_333),false,false),6);assert_eq!(queue_limit(Some(33_333),true,true),6);
    }
    #[test]fn overflow_waits_for_accepted_idr_without_restart(){
        let mut r=QueueRecovery::default();
        assert!(r.accepts(false));assert!(r.rejected());assert!(!r.rejected());
        assert!(!r.accepts(false));assert!(r.accepts(true));
        assert!(!r.accepted(false));assert!(r.waiting());
        assert!(!r.rejected());assert!(r.waiting());
        assert!(r.accepted(true));assert!(!r.waiting());assert!(r.accepts(false));
        assert!(r.rejected());r.clear();assert!(r.accepts(false));
    }
    #[test]fn nal_classification(){assert!(!has_vcl((1<<7)|(1<<8)));assert!(has_vcl(1<<5));assert!(has_vcl(1<<1));}
}

#[derive(Default)]pub(crate) struct CallClass{pub n:u64,pub sum:u64,pub max:u64,pub slow:u64}
impl CallClass{fn record(&mut self,us:u64){self.n+=1;self.sum=self.sum.saturating_add(us);self.max=self.max.max(us);if us>16_000{self.slow+=1;}}pub fn avg(&self)->u64{self.sum/self.n.max(1)}}
#[derive(Default)]pub(crate) struct CallStats{pub picture:CallClass,pub empty:CallClass}
impl CallStats{pub fn record(&mut self,picture:bool,us:u64){if picture{self.picture.record(us)}else{self.empty.record(us)}}}
#[cfg(test)]#[test]fn call_classes_are_independent(){let mut s=CallStats::default();s.record(true,2000);s.record(true,3000);s.record(false,18000);assert_eq!(s.picture.avg(),2500);assert_eq!(s.picture.max,3000);assert_eq!(s.picture.slow,0);assert_eq!(s.empty.avg(),18000);assert_eq!(s.empty.slow,1);}

// Cadence follows RTP, not the arrival burst. Faster valid RTP intervals take
// effect immediately so 30->60 does not fill the queue during hysteresis.
// Slow intervals need the stable cadence decision, not a single lost AU.
pub(crate) fn feed_period_us(stable:Option<u64>,raw:Option<u64>)->u64{
    fn nominal(v:u64)->Option<u64>{match v{13_000..=20_000=>Some(16_667),27_000..=40_000=>Some(33_333),_=>None}}
    let base=stable.and_then(nominal).unwrap_or(16_667);
    raw.and_then(nominal).map_or(base,|v|v.min(base))
}
/// A minimum inter-submit spacing, NOT a playout jitter buffer. No fixed
/// startup delay; no catch-up burst after a stall; 10% headroom prevents
/// inevitable scheduler overshoot from accumulating at the nominal FPS.
pub(crate) fn feed_floor_us(period:u64)->u64{period.clamp(16_667,33_333)*9/10}
pub(crate) fn feed_delay_us(period:u64,elapsed:u64)->u64{feed_floor_us(period).saturating_sub(elapsed)}
#[derive(Default)]
pub(crate) struct PaceStats{pub intervals:u64,pub min_gap:u64,pub gap_sum:u64,pub short:u64,pub waited:u64,pub wait_sum:u64,pub wait_max:u64}
impl PaceStats{
    pub fn record(&mut self,gap:u64,period:u64,wait:u64){
        if gap>0{
            self.min_gap=if self.intervals==0{gap}else{self.min_gap.min(gap)};
            self.intervals+=1;self.gap_sum=self.gap_sum.saturating_add(gap);
            if gap+500<feed_floor_us(period){self.short+=1;}
        }
        if wait>0{self.waited+=1;self.wait_sum=self.wait_sum.saturating_add(wait);self.wait_max=self.wait_max.max(wait);}
    }
}
#[cfg(test)]mod pacing_tests{
    use super::*;
    #[test]fn burst_spacing_and_idle(){
        assert_eq!(feed_delay_us(16_667,4_000),11_000);
        assert_eq!(feed_delay_us(16_667,16_667),0);
        assert_eq!(feed_delay_us(33_333,8_000),21_999);
        assert_eq!(feed_delay_us(33_333,50_000),0);
    }
    #[test]fn transitions_and_outliers(){
        assert_eq!(feed_period_us(Some(33_333),Some(16_667)),16_667);
        assert_eq!(feed_period_us(Some(16_667),Some(33_333)),16_667);
        assert_eq!(feed_period_us(Some(33_333),Some(100_000)),33_333);
        assert_eq!(feed_period_us(Some(82_000),None),16_667);
    }
    #[test]fn telemetry(){let mut p=PaceStats::default();p.record(0,16_667,0);p.record(15_000,16_667,9_000);p.record(4_000,16_667,0);assert_eq!(p.intervals,2);assert_eq!(p.short,1);assert_eq!(p.min_gap,4_000);assert_eq!(p.waited,1);}
}

// Keep the proven B4 steady-state floor. During the first 16 submissions
// use nominal spacing. The first IDR may cost ~18 ms; give its successor
// at least 20 ms at 60 fps. Bounded warmup, no permanent extra playout delay.
pub(crate) fn startup_floor_us(period:u64,submitted:u64)->u64{
    let nominal=period.clamp(16_667,33_333);
    match submitted{1=>nominal.max(20_000),2..=15=>nominal,_=>feed_floor_us(period)}
}
/// Distinguish isolated 30-fps-looking RTP gaps from a sustained slowdown.
/// Require three consecutive fast or eight slow intervals to change the
/// pacing floor. The independent 8-interval HUD cadence is unchanged.
#[derive(Default)]
pub(crate) struct FeedCadence{period:u64,slow_run:u8,fast_run:u8}
impl FeedCadence{
    pub fn observe(&mut self,raw:Option<u64>)->(u64,bool){
        let old=self.period;
        match raw{
            Some(13_000..=20_000)=>{self.slow_run=0;self.fast_run=self.fast_run.saturating_add(1);if self.fast_run>=3{self.period=16_667;}}
            Some(27_000..=40_000)=>{self.fast_run=0;self.slow_run=self.slow_run.saturating_add(1);if self.slow_run>=8{self.period=33_333;}}
            _=>{self.slow_run=0;self.fast_run=0;}
        }
        if self.period==0{self.period=16_667;}
        (self.period,old!=self.period)
    }
}
#[cfg(test)]mod b5_tests{
    use super::*;
    #[test]fn startup_only_has_extra_spacing(){
        assert_eq!(startup_floor_us(16_667,1),20_000);
        assert_eq!(startup_floor_us(16_667,2),16_667);
        assert_eq!(startup_floor_us(16_667,15),16_667);
        assert_eq!(startup_floor_us(16_667,16),15_000);
        assert_eq!(startup_floor_us(33_333,1),33_333);
        assert_eq!(startup_floor_us(33_333,16),29_999);
    }
    #[test]fn feed_switch_filters_single_gap(){
        let mut c=FeedCadence::default();
        assert_eq!(c.observe(None),(16_667,true));
        assert_eq!(c.observe(Some(33_333)),(16_667,false));
        assert_eq!(c.observe(Some(16_667)),(16_667,false));
        assert_eq!(c.observe(Some(33_333)),(16_667,false));
        for _ in 0..6{assert_eq!(c.observe(Some(33_333)),(16_667,false));}
        assert_eq!(c.observe(Some(33_333)),(33_333,true));
        assert_eq!(c.observe(Some(16_667)),(33_333,false));
        assert_eq!(c.observe(Some(16_667)),(33_333,false));
        assert_eq!(c.observe(Some(16_667)),(16_667,true));
    }
}


 // B410-derived pull eligibility; do not change normal B375 pacing.
 pub(crate) fn pull_candidate(seq:u64,pending:usize)->bool{seq>=16&&pending>2&&pending<=8}
 pub(crate) const PULL_DELAY_US:u64=2000;
 pub(crate) const PULL_BUDGET_US:u64=8500;
 pub(crate) fn pull_budget(period:u64,age:u64,queued:usize,delay:u64)->bool{
     queued==0&&(period==16667||period==33333)&&period.saturating_sub(age)>=PULL_BUDGET_US+delay
 }
 #[derive(Default)]pub(crate) struct PullStats{pub calls:u64,pub pictures:u64,pub empty:u64,pub errors:u64,pub skipped:u64,pub total_us:u64,pub max_us:u64,pub probes:u64,pub probe_pictures:u64,pub probe_empty:u64,pub probe_skipped:u64,pub arm_calls:[u64;5],pub arm_pictures:[u64;5],pub arm_us:[u64;5],pub arm_wait_us:[u64;5],pub arm_age_us:[u64;5],pub arm_useful:[u64;5],pub probe_output_busy:u64,pub one_pending:u64}
 #[cfg(test)]mod pull_tests{
 use super::*;
 #[test]fn warmup_and_bounds(){assert!(!pull_candidate(15,3));assert!(!pull_candidate(16,2));assert!(pull_candidate(16,3));assert!(!pull_candidate(99,9));}
 #[test]fn deadline_and_real_input_priority(){assert!(pull_budget(16667,4000,0,PULL_DELAY_US));assert!(!pull_budget(16667,7000,0,PULL_DELAY_US));assert!(!pull_budget(33333,0,1,0));assert!(!pull_budget(0,0,0,0));assert!(pull_budget(33333,20000,0,2000));}
 }

// B385: restrict confirmed slow-stream probes to the successful B384 range.
// Start with the two proven arms; sample the others at a bounded cadence.
// All scores are local proxies, never estimates of button-to-photon latency.
pub(crate) const PROBE_DELAYS:[u64;5]=[13_000,15_000,12_000,14_000,16_000];
const EXPLORE_EVERY:u32=16;
#[derive(Default,Clone,Copy)]struct ProbeArm{n:u32,good:u32,reward:i64}
impl ProbeArm{
 fn score(&self)->i64{self.reward/(i64::from(self.n)+2)}
}
#[derive(Default)]pub(crate) struct PullProbe{next:u64,misses:u8,attempts:u32,arms:[ProbeArm;5]}
impl PullProbe{
 pub fn delay(&self,seq:u64,pending:usize,period:u64,raw:Option<u64>,age:u64)->Option<(u64,bool)>{
  if pull_candidate(seq,pending){return Some((PULL_DELAY_US,false));}
  if seq<32||pending!=2||period!=33_333||!raw.is_some_and(|p|(27_000..=40_000).contains(&p))||seq<self.next{return None;}
  let budget=period.saturating_sub(age).saturating_sub(PULL_BUDGET_US);
  let feasible=|i:usize|PROBE_DELAYS[i]<=budget;
  // Establish 13/15ms primary and 12ms low-latency reference samples first, if feasible.
  for i in 0..3{if feasible(i)&&self.arms[i].n<3{return Some((PROBE_DELAYS[i],true));}}
  if self.attempts>0&&self.attempts%EXPLORE_EVERY==0{
   if let Some(i)=(0..PROBE_DELAYS.len()).filter(|&i|feasible(i)).min_by_key(|&i|self.arms[i].n){return Some((PROBE_DELAYS[i],true));}
  }
  // Don't turn an untested arm into the default under a tight deadline.
  // Use the best measured feasible arm or skip this AU.
  (0..PROBE_DELAYS.len()).filter(|&i|feasible(i)&&self.arms[i].n>=3)
   .max_by_key(|&i|(self.arms[i].score(),std::cmp::Reverse(PROBE_DELAYS[i])))
   .filter(|&i|self.arms[i].score()>0)
   .map(|i|(PROBE_DELAYS[i],true))
   .or_else(||{
    // If all measured candidates are poor, probe a feasible arm
    // rather than permanently disabling learning. Backoff still applies.
    (0..PROBE_DELAYS.len()).filter(|&i|feasible(i)).min_by_key(|&i|self.arms[i].n).map(|i|(PROBE_DELAYS[i],true))
   })
 }
 pub fn observe(&mut self,seq:u64,delay:u64,output_age:Option<u64>,call_us:u64,wait_us:u64){
  let useful=output_age.is_some_and(|age|age<66_666)&&call_us<=PULL_BUDGET_US;
  if let Some(i)=PROBE_DELAYS.iter().position(|&x|x==delay){
   let a=&mut self.arms[i];if a.n>=64{a.n/=2;a.good/=2;a.reward/=2;}a.n+=1;
   // Age includes the original AU's queue + decoder residence. Compare
   // against two nominal 30fps periods; penalize expensive empty/late calls.
   let reward=if useful{a.good+=1;66_666i64-output_age.unwrap() as i64}
      else{-(wait_us.saturating_add(call_us).min(40_000) as i64)/2};
   a.reward+=reward;
  }
  self.attempts=self.attempts.saturating_add(1);
  if call_us>PULL_BUDGET_US{self.misses=5;self.next=seq.saturating_add(64);}
  else if useful{self.misses=0;self.next=seq.saturating_add(1);}
  else{self.misses=self.misses.saturating_add(1);self.next=seq.saturating_add(2u64<<self.misses.saturating_sub(1).min(4));}
 }
}
pub(crate) fn recovery_floor_us(period:u64,seq:u64,queued:usize,age:u64)->u64{
 if period==33_333&&seq>=16&&queued>=2&&age>=66_666{period*85/100}else{startup_floor_us(period,seq)}
}
#[cfg(test)]mod b385_tests{
 use super::*;
 #[test]fn unchanged_fast_and_warmup(){
 let p=PullProbe::default();assert_eq!(p.delay(32,3,16667,Some(16667),0),Some((2000,false)));
 assert_eq!(p.delay(32,2,16667,Some(16667),0),None);assert_eq!(p.delay(32,2,33333,Some(16667),0),None);
 assert_eq!(p.delay(32,1,33333,Some(33333),0),None);assert_eq!(p.delay(31,2,33333,Some(33333),0),None);
 assert_eq!(p.delay(32,2,33333,Some(33333),0),Some((13000,true)));
 assert_eq!(p.delay(32,2,33333,Some(33333),12_000),Some((12000,true)));
 assert_eq!(p.delay(32,2,33333,Some(33333),13_000),None);
 assert!(PROBE_DELAYS.iter().all(|v|(12_000..=16_000).contains(v)));
 }
 #[test]fn priority_and_latency_learning(){
 let mut p=PullProbe::default();let mut seq=32;
 for (delay,age) in [(13000,49000),(15000,56000),(12000,51000)]{
  for _ in 0..3{assert_eq!(p.delay(seq,2,33333,Some(33333),0),Some((delay,true)));p.observe(seq,delay,Some(age),2000,delay);seq+=1;}
 }
 assert_eq!(p.delay(seq,2,33333,Some(33333),0),Some((13000,true)));
 for _ in 0..7{p.observe(seq,13000,Some(49000),2000,13000);seq+=1;}
 assert_eq!(p.delay(seq,2,33333,Some(33333),0),Some((14000,true)));
 p.observe(seq,14000,None,3000,14000);assert_eq!(p.delay(seq+1,2,33333,Some(33333),0),None);
 assert_eq!(p.delay(seq+2,2,33333,Some(33333),0),Some((13000,true)));
 p.observe(seq+2,13000,Some(49000),9000,13000);assert_eq!(p.delay(seq+65,2,33333,Some(33333),0),None);
 }
 #[test]fn catchup(){assert_eq!(recovery_floor_us(33333,100,2,66666),28333);assert_eq!(recovery_floor_us(33333,100,1,100000),29999);assert_eq!(recovery_floor_us(16667,100,5,100000),15000);assert_eq!(recovery_floor_us(33333,1,5,100000),33333);}
}

// Remote Play only: never change B386's cloud floor, warmup, IDR or pull policy.
pub(crate) fn home_b393_floor_us(period:u64,seq:u64,queued:usize,age:u64,raw:Option<u64>,idr:bool)->u64{
 let base=recovery_floor_us(period,seq,queued,age);
 if idr||seq<16{return base;}
 if period==16_667&&queued>=3&&age>=50_000&&raw.is_some_and(|v|(13_000..=20_000).contains(&v)){base.min(12_000)}
 else if period==33_333&&queued>=2&&age>=66_666&&raw.is_some_and(|v|(27_000..=40_000).contains(&v)){base.min(19_999)}
 else{base}
}
#[cfg(test)]mod b393_home_tests{
 use super::*;
 #[test]fn conditional_burst_catchup(){
  assert_eq!(home_b393_floor_us(16667,100,3,50000,Some(16667),false),12000);
  assert_eq!(home_b393_floor_us(33333,100,2,66666,Some(33333),false),19999);
  for p in [16667,33333]{for q in 0..7{for a in [0,49_999,50_000,66_666,200_000]{
   for raw in [None,Some(16667),Some(33333)]{
    assert_eq!(home_b393_floor_us(p,100,q,a,raw,true),recovery_floor_us(p,100,q,a));
    assert_eq!(home_b393_floor_us(p,15,q,a,raw,false),recovery_floor_us(p,15,q,a));
   }
   assert_eq!(home_b393_floor_us(p,100,q,a,None,false),recovery_floor_us(p,100,q,a));
  }}}
  assert_eq!(home_b393_floor_us(16667,100,2,50000,Some(16667),false),15000);
  assert_eq!(home_b393_floor_us(16667,100,3,49999,Some(16667),false),15000);
  assert_eq!(home_b393_floor_us(33333,100,1,100000,Some(33333),false),29999);
 }
}

 // B422 xHome only: recover BEFORE the six-AU queue fills. Keep startup,
 // keyframes and idle cadence unchanged. Never skip compressed references.
 pub(crate) fn home_b422_floor_us(period:u64,seq:u64,queued:usize,age:u64,raw:Option<u64>,idr:bool)->u64{
     let base=home_b393_floor_us(period,seq,queued,age,raw,idr);
     if idr||seq<16{return base;}
     match period{
         16_667 if queued>=3&&age>=30_000=>base.min(8_000),
         16_667 if queued>=2&&age>=16_000=>base.min(10_000),
         16_667 if queued>=1&&age>=33_000=>base.min(12_000),
         33_333 if queued>=3&&age>=66_000=>base.min(15_000),
         33_333 if queued>=2&&age>=33_000=>base.min(20_000),
         _=>base
     }
 }
 #[cfg(test)]mod b422_home_pacing_tests{
     use super::*;
     #[test]fn early_bounded_recovery(){
         assert_eq!(home_b422_floor_us(16667,100,2,16000,Some(16667),false),10000);
         assert_eq!(home_b422_floor_us(16667,100,3,30000,None,false),8000);
         assert_eq!(home_b422_floor_us(33333,100,2,33000,Some(33333),false),20000);
         for p in [16667,33333]{for q in 0..6{for a in [0,16000,33000,100000]{
             assert_eq!(home_b422_floor_us(p,15,q,a,None,false),home_b393_floor_us(p,15,q,a,None,false));
             assert_eq!(home_b422_floor_us(p,100,q,a,None,true),home_b393_floor_us(p,100,q,a,None,true));
         }}}
         assert_eq!(home_b422_floor_us(16667,100,0,100000,None,false),15000);
     }
 }


// B426: B424/B425 replicated burst-recovery candidate, 30 fps only.
// Preserve the B422 floor if it is already lower. No compressed-AU drops,
// startup/IDR changes, queue resizing, pull changes, or 60 fps acceleration.
pub(crate) fn b426_recovery_30_floor(base:u64,period:u64,seq:u64,queued:usize,age:u64,idr:bool)->u64{
 if !idr&&period==33_333&&seq>=16&&queued>=1&&age>=period{
  base.min(period*60/100)
 }else{base}
}
#[cfg(test)]mod b426_tests{
 use super::*;
 #[test]fn bounded_30fps_candidate(){
  assert_eq!(b426_recovery_30_floor(29_999,33_333,16,1,33_333,false),19_999);
  assert_eq!(b426_recovery_30_floor(15_000,33_333,40,4,100_000,false),15_000);
  assert_eq!(b426_recovery_30_floor(29_999,33_333,16,0,100_000,false),29_999);
  assert_eq!(b426_recovery_30_floor(29_999,33_333,16,1,33_332,false),29_999);
  assert_eq!(b426_recovery_30_floor(29_999,33_333,15,4,100_000,false),29_999);
  assert_eq!(b426_recovery_30_floor(29_999,33_333,40,4,100_000,true),29_999);
 }
 #[test]fn all_other_cadences_unchanged(){
  for p in [0,8_333,16_667,20_000,33_332,33_334,66_667]{for q in 0..7{for age in [0,16_667,33_333,100_000]{
   for seq in [1,15,16,100]{for idr in [false,true]{
    let b=recovery_floor_us(p,seq,q,age);
    assert_eq!(b426_recovery_30_floor(b,p,seq,q,age,idr),b);
    let h=home_b422_floor_us(p,seq,q,age,Some(p),idr);
    assert_eq!(b426_recovery_30_floor(h,p,seq,q,age,idr),h);
   }}
  }}}
 }
}


// B429: B428's queue8 + 60% floor candidate at nominal 60 FPS.
// Keep all existing 30fps admission and B426 timing, IDR and startup gates.
// Eight is capacity, not a target fill or a fixed jitter buffer.
pub(crate) fn b429_queue_limit(base:usize,period:u64)->usize{
 if period==16_667{base.max(8)}else{base}
}
pub(crate) fn b429_recovery_60_floor(base:u64,period:u64,seq:u64,queued:usize,age:u64,idr:bool)->u64{
 if !idr&&period==16_667&&seq>=16&&queued>=1&&age>=period{
  base.min(period*60/100)
 }else{base}
}
#[cfg(test)]mod b429_tests{
 use super::*;
 #[test]fn queue_capacity_only_60(){assert_eq!(b429_queue_limit(6,16667),8);assert_eq!(b429_queue_limit(4,33333),4);assert_eq!(b429_queue_limit(6,0),6);assert_eq!(b429_queue_limit(6,20000),6);}
 #[test]fn only_backlog_after_warmup_non_idr(){
  assert_eq!(b429_recovery_60_floor(15000,16667,16,1,16667,false),10000);
  assert_eq!(b429_recovery_60_floor(8000,16667,100,3,30000,false),8000);
  assert_eq!(b429_recovery_60_floor(15000,16667,15,4,100000,false),15000);
  assert_eq!(b429_recovery_60_floor(15000,16667,16,0,100000,false),15000);
  assert_eq!(b429_recovery_60_floor(15000,16667,16,1,16666,false),15000);
  assert_eq!(b429_recovery_60_floor(15000,16667,16,4,100000,true),15000);
  for p in [0,8333,16666,16668,20000,33333,66667]{assert_eq!(b429_recovery_60_floor(29999,p,100,4,100000,false),29999);}
 }
}

// GV08: public 60fps tuning on top of B429. Keep its warmup, IDR and 30fps
// rules. Never discard compressed AUs to reduce latency.
pub(crate) fn gv08_floor(base:u64,period:u64,seq:u64,queued:usize,age:u64,idr:bool)->u64 {
    if period!=16_667 || seq<16 || idr {return base;}
    if queued>=1 || age>=8_000 {base.min(10_000)}
    else if age>=3_000 {base.min(12_000)}
    else {base}
}
pub(crate) fn gv08_feed_wait(floor:u64,period:u64,seq:u64,elapsed:u64,age:u64,idr:bool)->u64 {
    let wait=floor.saturating_sub(elapsed);
    if period!=16_667 || seq<16 || idr {return wait;}
    // Cap extra dwell while retaining the B429 10ms recovery minimum.
    wait.min(4_000u64.saturating_sub(age).max(10_000u64.saturating_sub(elapsed)))
}
#[derive(Default)]
pub(crate) struct FastPull {next:u64,misses:u8}
impl FastPull {
    pub fn candidate(&self,seq:u64,pending:usize,period:u64,raw:Option<u64>)->bool {
        period==16_667 && raw.is_some_and(|p|(13_000..=20_000).contains(&p))
            && seq>=32 && pending==2 && seq>=self.next
    }
    pub fn observe(&mut self,seq:u64,hit:bool,call_us:u64) {
        if call_us>5_000 {self.misses=5;self.next=seq.saturating_add(64);}
        else if hit {self.misses=0;self.next=seq.saturating_add(1);}
        else {self.misses=self.misses.saturating_add(1);self.next=seq.saturating_add(2u64<<self.misses.saturating_sub(1).min(4));}
    }
}
pub(crate) fn gv08_fast_budget(period:u64,age:u64,queued:usize,delay:u64)->bool {
    period==16_667 && queued==0 && period.saturating_sub(age)>=5_000u64.saturating_add(delay)
}
#[cfg(test)] mod gv08_tests {
    use super::*;
    #[test] fn pacing_only_warm_fast_non_idr() {
        assert_eq!(gv08_floor(15000,16667,16,0,3000,false),12000);
        assert_eq!(gv08_floor(15000,16667,16,1,0,false),10000);
        assert_eq!(gv08_floor(15000,16667,15,8,40000,false),15000);
        assert_eq!(gv08_floor(15000,16667,100,8,40000,true),15000);
        assert_eq!(gv08_floor(29999,33333,100,8,40000,false),29999);
        assert_eq!(gv08_feed_wait(15000,16667,32,11000,3500,false),500);
        assert_eq!(gv08_feed_wait(15000,16667,32,5000,3500,false),5000);
        assert_eq!(gv08_feed_wait(15000,16667,15,11000,3500,false),4000);
    }
    #[test] fn fast_pull_bounds_and_backoff() {
        let mut p=FastPull::default();
        assert!(!p.candidate(31,2,16667,Some(16667)));
        assert!(p.candidate(32,2,16667,Some(16667)));
        assert!(!p.candidate(32,1,16667,Some(16667)));
        assert!(!p.candidate(32,2,16667,Some(33333)));
        assert!(!p.candidate(32,2,33333,Some(33333)));
        assert!(gv08_fast_budget(16667,10000,0,1000));
        assert!(!gv08_fast_budget(16667,11000,0,1000));
        assert!(!gv08_fast_budget(16667,0,1,0));
        p.observe(32,false,1500);assert!(!p.candidate(33,2,16667,Some(16667)));
        assert!(p.candidate(34,2,16667,Some(16667)));
        p.observe(34,true,1500);assert!(p.candidate(35,2,16667,Some(16667)));
        p.observe(35,true,5001);assert!(!p.candidate(98,2,16667,Some(16667)));assert!(p.candidate(99,2,16667,Some(16667)));
    }
}

// GV10: live GFN may accumulate ready pictures after a burst even though
// the offline B437 no-pull profile is stable. Drain only already submitted
// pictures. Keep at least one nominal frame of headroom for the next AU.
#[derive(Default)]
pub(crate) struct InternalDrain {next:u64,misses:u8}
impl InternalDrain {
    pub fn limit(&self,seq:u64,lag:u64,period:u64,elapsed:u64,queued:usize)->usize {
        if seq<4 || seq<self.next || lag<2 || queued>0 || !(13_000..=40_000).contains(&period) {return 0;}
        let remaining=period.saturating_sub(elapsed);
        if remaining<6_000{return 0;}
        if lag>=5 && remaining>=11_000 {2}else{1}
    }
    pub fn observe(&mut self,seq:u64,hit:bool,us:u64){
        if us>5_000 {self.next=seq.saturating_add(8);self.misses=0;}
        else if hit {self.next=seq;self.misses=0;}
        else {self.misses=self.misses.saturating_add(1);self.next=seq.saturating_add(1u64<<self.misses.min(3));}
    }
}
#[cfg(test)]mod gv10_tests {
    use super::*;
    #[test]fn drain_bounds(){
        let mut d=InternalDrain::default();
        assert_eq!(d.limit(3,11,16667,0,0),0);
        assert_eq!(d.limit(4,1,16667,0,0),0);
        assert_eq!(d.limit(4,3,16667,3000,0),1);
        assert_eq!(d.limit(4,11,16667,3000,0),2);
        assert_eq!(d.limit(4,11,16667,11000,0),0);
        assert_eq!(d.limit(4,11,16667,0,1),0);
        d.observe(4,false,1000);assert_eq!(d.limit(5,11,16667,0,0),0);
        assert_eq!(d.limit(6,11,16667,0,0),2);
        d.observe(6,true,6000);assert_eq!(d.limit(13,11,16667,0,0),0);
        assert_eq!(d.limit(14,11,16667,0,0),2);
    }
}


// Local freshness guard. AU age starts at the client decode queue, not capture
// on the server. Never drop an individual compressed reference and continue.
pub(crate) const GV13_MAX_PICTURE_AGE_US:u64=100_000;
pub(crate) const GV13_MAX_QUEUE_AGE_US:u64=120_000;
pub(crate) fn gv13_recovery_needed(bad_run:u8,lag:u64,oldest_age_us:u64)->bool{
    bad_run>=6 || (lag>=12 && oldest_age_us>=150_000)
}
#[cfg(test)]
mod gv13_tests {
    use super::*;
    #[test]fn recovery_requires_sustained_bad_output_or_deep_backlog(){
        assert!(!gv13_recovery_needed(1,1,150_000));
        assert!(!gv13_recovery_needed(5,11,150_000));
        assert!(!gv13_recovery_needed(0,12,149_999));
        assert!(gv13_recovery_needed(0,12,150_000));
        assert!(gv13_recovery_needed(6,1,0));
        assert!(GV13_MAX_PICTURE_AGE_US<GV13_MAX_QUEUE_AGE_US);
    }
}

 // One bounded idle GET per submitted AU, never delay a queued AU to probe.
 pub(crate) fn gv16_probe_delay_us(delay:u64,age:u64,seq:u64,probed:u64,pending:bool,internal:bool)->Option<u64>{
     if delay==0 || seq==0 || seq==probed || !pending || !internal || age>=10_000{return None;}
     Some(delay.saturating_sub(age))
 }
 #[cfg(test)]mod gv16_tests{
     use super::*;
     #[test]fn probe_once_inside_budget(){
         assert_eq!(gv16_probe_delay_us(5_000,3_000,1,0,true,true),Some(2_000));
         assert_eq!(gv16_probe_delay_us(2_000,3_000,1,0,true,true),Some(0));
         assert_eq!(gv16_probe_delay_us(2_000,3_000,1,1,true,true),None);
         assert_eq!(gv16_probe_delay_us(2_000,10_000,1,0,true,true),None);
         assert_eq!(gv16_probe_delay_us(2_000,1_000,1,0,false,true),None);
         assert_eq!(gv16_probe_delay_us(2_000,1_000,1,0,true,false),None);
     }
 }
