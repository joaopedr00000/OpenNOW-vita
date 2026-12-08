//! B429 public decode scheduler adapted to GFN RTP and OpenNOW telemetry.
//! MPL-2.0, GreenVita XConsole e4853be6b2e137ce3b09c67d192a84e2895167d1.
use super::*;
#[derive(Default)]
pub(super) struct Scheduler {
    clock:timing::PtsClock,
    cadence:timing::FeedCadence,
    pending:VecDeque<(u64,Instant,Instant,u64,u32)>,
    seq:u64,last_pts:u64,last_output:u64,last_submit:Option<Instant>,
    generation:Option<u64>,ever_output:bool,pull_disabled:bool,probe:timing::PullProbe,
    fast_pull:timing::FastPull,
    internal_drain:timing::InternalDrain,
    last_output_seq:u64,
    bad_output_run:u8,
    blocked_generation:Option<u64>,
    last_probe_seq:u64,
    old_pts_floor:u64,
}
impl Scheduler {
    pub(super) fn reset(&mut self) {let disabled=self.pull_disabled;*self=Self::default();self.pull_disabled=disabled;}
    // Old output can still arrive after an IDR: discard it, never relabel it.
    fn reset_reused(&mut self){
        let clock=std::mem::take(&mut self.clock);
        let floor=self.last_pts.max(self.old_pts_floor);
        self.reset();self.clock=clock;self.old_pts_floor=floor;self.last_pts=floor;
    }
    pub(super) fn idle_delay(&self,decoder:&Option<HwVideoDecoder>)->Option<Duration>{
        let age=self.last_submit?.elapsed().as_micros()as u64;
        if self.blocked_generation.is_some(){return None;}
        timing::gv16_probe_delay_us(crate::gv15_lab::probe_us(),age,self.seq,self.last_probe_seq,!self.pending.is_empty(),decoder.as_ref().is_some_and(|d|d.backend_id()==2)).map(Duration::from_micros)
    }
    pub(super) fn idle_probe(&mut self,decoder:&mut Option<HwVideoDecoder>,generation:&AtomicU64,latest:&Mutex<Option<(u64,DecodedFrame)>>,frame_id:&mut u64,output:&DirectVideoOutput,queue:&Receiver<QueuedAccessUnit>,m:&VideoMetrics){
        let Some(current)=self.generation else{return;};
        if self.last_probe_seq==self.seq{return;}
        self.last_probe_seq=self.seq;
        if generation.load(Ordering::Acquire)!=current || !queue.is_empty() || self.last_submit.is_none_or(|t|t.elapsed().as_micros()>=10_000) || self.pending.is_empty(){return;}
        let Some(target)=output.try_lock_decode_target()else{return;};
        if !queue.is_empty()||generation.load(Ordering::Acquire)!=current{return;}
        let Some(d)=decoder.as_mut()else{return;};
        if d.backend_id()!=2{return;}
        m.gv16_probe_calls.fetch_add(1,Ordering::Relaxed);
        let at=Instant::now();
        let result=catch_unwind(AssertUnwindSafe(||d.get_picture(target.target(),target.format())));
        m.lab_picture.record(at.elapsed());
        if generation.load(Ordering::Acquire)!=current{return;}
        match result{
            Ok(Ok(Some(id)))=>{
                if id>self.old_pts_floor && id>self.last_output && self.pending.iter().any(|x|x.0==id){
                    m.gv16_probe_hits.fetch_add(1,Ordering::Relaxed);
                    self.publish(id,target,latest,frame_id,m,generation,current);
                }else if id>self.old_pts_floor{
                    m.gv16_probe_unmatched.fetch_add(1,Ordering::Relaxed);
                }
            }
            Ok(Ok(None))=>{},
            Ok(Err(e))=>{drop(target);self.fault(decoder,m,&format!("GV16 idle get: {e:#}"));}
            Err(_)=>{drop(target);self.fault(decoder,m,"GV16 idle get panic");}
        }
    }
    fn fault(&mut self,decoder:&mut Option<HwVideoDecoder>,m:&VideoMetrics,reason:&str) {
        crate::log_stream!("GV09 decoder recovery: {reason}");
        m.decode_errors.fetch_add(1,Ordering::Relaxed);
        m.decoder_backend.store(0,Ordering::Release);
        *decoder=None;self.reset();
    }
    fn request_resync(&mut self,decoder:&mut Option<HwVideoDecoder>,output:&DirectVideoOutput,m:&VideoMetrics,generation:&AtomicU64,current:u64,reason:&str){
        if generation.load(Ordering::Acquire)!=current{return;}
        output.discard_pending();
        if crate::gv15_lab::reuse_decoder() && decoder.as_ref().is_some_and(|d|d.backend_id()==2){
            self.reset_reused();
        }else{
            m.decoder_backend.store(0,Ordering::Release);
            *decoder=None;
            self.reset();
        }
        self.blocked_generation=Some(current);
        m.gv13_recovery_requests.fetch_add(1,Ordering::Release);
        crate::log_stream!("GV13 freshness recovery generation={current} reason={reason}");
    }
    fn needs_resync(&self)->bool{
        let oldest=self.pending.front().map_or(0,|x|x.1.elapsed().as_micros() as u64);
        timing::gv13_recovery_needed(self.bad_output_run,self.seq.saturating_sub(self.last_output_seq),oldest)
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn process(&mut self,decoder:&mut Option<HwVideoDecoder>,config:DecoderConfig,generation:&AtomicU64,latest:&Mutex<Option<(u64,DecodedFrame)>>,frame_id:&mut u64,mut au:QueuedAccessUnit,output:&DirectVideoOutput,queue:&Receiver<QueuedAccessUnit>,m:&VideoMetrics) {
        let current=au.generation;
        if generation.load(Ordering::Acquire)!=current{return;}
        if self.blocked_generation==Some(current){m.gv13_blocked_aus.fetch_add(1,Ordering::Relaxed);return;}
        let changed=self.blocked_generation.is_some() || self.generation.is_some_and(|g|g!=current);
        if changed{
            if !au.clean_idr{return;}
            if crate::gv15_lab::reuse_decoder() && decoder.as_ref().is_some_and(|d|d.backend_id()==2){
                self.reset_reused();m.gv16_reused.fetch_add(1,Ordering::Relaxed);
                crate::log_stream!("GV16 reuse decoder generation={current} old_pts_floor={}",self.old_pts_floor);
            }else{
                *decoder=None;m.decoder_backend.store(0,Ordering::Release);self.reset();
            }
            output.discard_pending();
        }
        if au.enqueued_at.elapsed().as_micros() as u64>timing::GV13_MAX_QUEUE_AGE_US{
            m.gv13_stale_queue.fetch_add(1,Ordering::Relaxed);
            self.request_resync(decoder,output,m,generation,current,"old compressed queue");return;
        }
        if decoder.is_none(){
            if !au.clean_idr{return;}
            match HwVideoDecoder::new(config){Ok(d)=>{m.decoder_backend.store(d.backend_id(),Ordering::Release);m.decoder_rebuilds.fetch_add(1,Ordering::Relaxed);*decoder=Some(d);},Err(e)=>{self.fault(decoder,m,&format!("{e:#}"));return;}}
        }
        self.generation=Some(current);
        let internal=decoder.as_ref().is_some_and(|d|d.backend_id()==2);
        let (period,_)=self.cadence.observe(au.source_period);
        let age=au.enqueued_at.elapsed().as_micros() as u64;
        let base=timing::recovery_floor_us(period,self.seq,queue.len(),age);
        let floor30=timing::b426_recovery_30_floor(base,period,self.seq,queue.len(),age,au.clean_idr);
        let old_floor=timing::b429_recovery_60_floor(floor30,period,self.seq,queue.len(),age,au.clean_idr);
        let floor=timing::gv08_floor(old_floor,period,self.seq,queue.len(),age,au.clean_idr);
        if !internal && floor<base{m.public_recovery.fetch_add(1,Ordering::Relaxed);}
        let wait=if internal {0}else{self.last_submit.map_or(0,|t|{
            let elapsed=t.elapsed().as_micros() as u64;
            let previous=old_floor.saturating_sub(elapsed);
            let wait=timing::gv08_feed_wait(floor,period,self.seq,elapsed,age,au.clean_idr);
            if wait<previous {m.gv08_feed_saved_us.fetch_add(previous-wait,Ordering::Relaxed);m.gv08_feed_accelerated.fetch_add(1,Ordering::Relaxed);}
            wait
        })};
        if wait>0 {std::thread::sleep(Duration::from_micros(wait));m.public_paced_us.fetch_add(wait,Ordering::Relaxed);}
        if generation.load(Ordering::Acquire)!=current{return;}
        let t0=Instant::now();
        // Reserve before handing over compressed data. No staging overwrite.
        let target=loop {
            if generation.load(Ordering::Acquire)!=current{return;}
            if let Some(t)=output.try_lock_decode_target(){break t;}
            if t0.elapsed()>=Duration::from_millis(12){m.public_target_misses.fetch_add(1,Ordering::Relaxed);self.fault(decoder,m,"no free output target; wait for IDR");return;}
            std::thread::sleep(Duration::from_micros(500));
        };
        m.lab_target.record(t0.elapsed());m.lab_queue.record(au.enqueued_at.elapsed());
        if !crate::gv15_lab::gv17_raw() && !m.au_normalization_disabled.load(Ordering::Relaxed){
            match super::super::au_normalize::normalize(&mut au.data){
                super::super::au_normalize::Normalized::Applied=>{m.au_normalized.fetch_add(1,Ordering::Relaxed);},
                super::super::au_normalize::Normalized::Bypassed=>{m.au_bypassed.fetch_add(1,Ordering::Relaxed);},
            }
        }
        let pts=self.clock.next(au.rtp_timestamp,Some(period));self.last_pts=pts;
        self.seq=self.seq.saturating_add(1);
        let started=Instant::now();self.last_submit=Some(started);
        if self.pending.len()==32{self.pending.pop_front();}
        self.pending.push_back((pts,au.enqueued_at,started,self.seq,au.rtp_timestamp));
        let mut picture_elapsed=Duration::ZERO;
        let result=catch_unwind(AssertUnwindSafe(||{
            let d=decoder.as_mut().unwrap();
            if internal {
                let at=Instant::now();
                let submitted=d.internal_submit_timed(&mut au.data,pts);
                let submit_elapsed=at.elapsed();
                m.lab_submit.record(submit_elapsed);
                m.gv09_internal_submit_n.fetch_add(1,Ordering::Relaxed);
                m.gv09_internal_submit_us.fetch_add(submit_elapsed.as_micros()as u64,Ordering::Relaxed);
                submitted?;
                if generation.load(Ordering::Acquire)!=current{return Ok(None);}
                let at=Instant::now();
                let picture=d.get_picture(target.target(),target.format());
                picture_elapsed=at.elapsed();
                m.gv09_internal_get_n.fetch_add(1,Ordering::Relaxed);
                m.gv09_internal_get_us.fetch_add(picture_elapsed.as_micros()as u64,Ordering::Relaxed);
                picture
            }else{
                let picture=d.public_picture(Some(&mut au.data),target.target(),target.format(),pts);
                picture_elapsed=started.elapsed();
                m.lab_submit.record(picture_elapsed);
                picture
            }
        }));
        let elapsed=started.elapsed();m.lab_picture.record(picture_elapsed);m.decode_us.fetch_add(elapsed.as_micros() as u64,Ordering::Relaxed);m.decode_calls.fetch_add(1,Ordering::Relaxed);
        if generation.load(Ordering::Acquire)!=current{return;}
        match result {
            Ok(Ok(Some(id)))=>{m.lab_picture_ready.record(picture_elapsed);self.publish(id,target,latest,frame_id,m,generation,current);}
            Ok(Ok(None))=>{m.no_frame.fetch_add(1,Ordering::Relaxed);drop(target);}
            _=>{drop(target);if !m.au_normalization_disabled.swap(true,Ordering::Relaxed){crate::log_stream!("GV07 normalization disabled after real decode fault");}self.fault(decoder,m,&match result{Ok(Err(e))=>format!("{e:#}"),_=>"decoder panic".into()});return;}
        }
        if self.needs_resync(){self.request_resync(decoder,output,m,generation,current,"sustained stale or unmatched output");return;}
        // B437 no-pull is a clean-stream baseline, not a live recovery policy.
        // When actual matched PTS lag exceeds one AU, retrieve additional
        // ready pictures using the internal GET API (no dummy input).
        if internal {
            if !self.ever_output{return;}
            let lag=self.seq.saturating_sub(self.last_output_seq);
            let limit=self.internal_drain.limit(self.seq,lag,period,au.enqueued_at.elapsed().as_micros() as u64,queue.len());
            for _ in 0..limit {
                if generation.load(Ordering::Acquire)!=current || !queue.is_empty() || self.seq.saturating_sub(self.last_output_seq)<2 || period.saturating_sub(au.enqueued_at.elapsed().as_micros() as u64)<6_000 {break;}
                let Some(target)=output.try_lock_decode_target()else{m.gv10_drain_target_busy.fetch_add(1,Ordering::Relaxed);break;};
                if generation.load(Ordering::Acquire)!=current || !queue.is_empty(){break;}
                m.gv10_drain_calls.fetch_add(1,Ordering::Relaxed);
                let at=Instant::now();
                let result=catch_unwind(AssertUnwindSafe(||decoder.as_mut().unwrap().get_picture(target.target(),target.format())));
                let elapsed=at.elapsed();
                let us=elapsed.as_micros()as u64;
                m.lab_picture.record(elapsed);
                m.gv09_internal_get_n.fetch_add(1,Ordering::Relaxed);
                m.gv09_internal_get_us.fetch_add(us,Ordering::Relaxed);
                if generation.load(Ordering::Acquire)!=current{return;}
                match result {
                    Ok(Ok(Some(id))) if id>self.last_output && self.pending.iter().any(|x|x.0==id)=>{
                        m.gv10_drain_hits.fetch_add(1,Ordering::Relaxed);
                        m.lab_picture_ready.record(elapsed);
                        self.internal_drain.observe(self.seq,true,us);
                        self.publish(id,target,latest,frame_id,m,generation,current);
                        if self.needs_resync(){self.request_resync(decoder,output,m,generation,current,"stale internal drain");return;}
                        if us>5_000{break;}
                    },
                    Ok(Ok(_))=>{
                        m.gv10_drain_empty.fetch_add(1,Ordering::Relaxed);
                        self.internal_drain.observe(self.seq,false,us);
                        break;
                    },
                    Ok(Err(e))=>{
                        drop(target);m.gv10_drain_faults.fetch_add(1,Ordering::Relaxed);
                        self.fault(decoder,m,&format!("internal extra get: {e:#}"));return;
                    },
                    Err(_)=>{
                        drop(target);m.gv10_drain_faults.fetch_add(1,Ordering::Relaxed);
                        self.fault(decoder,m,"internal extra get panic");return;
                    }
                }
            }
            return;
        }
        if self.pull_disabled || !self.ever_output || m.au_normalization_disabled.load(Ordering::Relaxed) {return;}
        let age=||au.enqueued_at.elapsed().as_micros() as u64;
        let fast=self.fast_pull.candidate(self.seq,self.pending.len(),period,au.source_period);
        let (delay,probe)=if fast{(1000,false)}else if let Some(plan)=self.probe.delay(self.seq,self.pending.len(),period,au.source_period,age()){plan}else{return;};
        let budget=|age,queued,delay|if fast{timing::gv08_fast_budget(period,age,queued,delay)}else{timing::pull_budget(period,age,queued,delay)};
        if !budget(age(),queue.len(),delay){m.public_pull_skipped.fetch_add(1,Ordering::Relaxed);return;}
        let wait_start=Instant::now();
        loop{
            let left=delay.saturating_sub(wait_start.elapsed().as_micros() as u64);if left==0{break;}
            if generation.load(Ordering::Acquire)!=current || !budget(age(),queue.len(),left){m.public_pull_skipped.fetch_add(1,Ordering::Relaxed);return;}
            std::thread::sleep(Duration::from_micros(left.min(2000)));
        }
        if generation.load(Ordering::Acquire)!=current || !budget(age(),queue.len(),0) || ((probe||fast) && output.has_pending()){m.public_pull_skipped.fetch_add(1,Ordering::Relaxed);return;}
        let Some(target)=output.try_lock_decode_target()else{m.public_pull_skipped.fetch_add(1,Ordering::Relaxed);return;};
        if !queue.is_empty()||generation.load(Ordering::Acquire)!=current{return;}
        m.public_pulls.fetch_add(1,Ordering::Relaxed);
        if fast{m.gv08_fast_pulls.fetch_add(1,Ordering::Relaxed);}
        let start=Instant::now();
        let result=catch_unwind(AssertUnwindSafe(||decoder.as_mut().unwrap().public_picture(None,target.target(),target.format(),self.last_pts)));
        let elapsed=start.elapsed();m.lab_picture.record(elapsed);
        if generation.load(Ordering::Acquire)!=current{return;}
        match result {
            Ok(Ok(Some(id)))=>{
                let matched=self.pending.iter().find(|x|x.0==id).map(|x|x.1.elapsed().as_micros() as u64);
                if id<=self.last_output || matched.is_none(){m.public_pull_faults.fetch_add(1,Ordering::Relaxed);self.pull_disabled=true;return;}
                if probe{self.probe.observe(self.seq,delay,matched,elapsed.as_micros() as u64,wait_start.elapsed().as_micros() as u64);}
                if fast{self.fast_pull.observe(self.seq,true,elapsed.as_micros() as u64);m.gv08_fast_hits.fetch_add(1,Ordering::Relaxed);}
                m.public_pull_hits.fetch_add(1,Ordering::Relaxed);m.lab_picture_ready.record(elapsed);
                self.publish(id,target,latest,frame_id,m,generation,current);
            },
            Ok(Ok(None))=>{if fast{self.fast_pull.observe(self.seq,false,elapsed.as_micros() as u64);}if probe{self.probe.observe(self.seq,delay,None,elapsed.as_micros() as u64,wait_start.elapsed().as_micros() as u64);}},
            Ok(Err(e))=>{self.pull_disabled=true;m.public_pull_faults.fetch_add(1,Ordering::Relaxed);crate::log_stream!("GV07 pulls disabled: {e:#}");},
            Err(_)=>{drop(target);self.pull_disabled=true;m.public_pull_faults.fetch_add(1,Ordering::Relaxed);self.fault(decoder,m,"pull panic");}
        }
    }
    fn publish(&mut self,id:u64,target:super::super::DirectVideoTargetGuard<'_>,latest:&Mutex<Option<(u64,DecodedFrame)>>,frame_id:&mut u64,m:&VideoMetrics,generation:&AtomicU64,current:u64){
        if id<=self.old_pts_floor && self.old_pts_floor!=0{return;}
        let Some(i)=self.pending.iter().position(|x|x.0==id)else{m.public_unknown_pts.fetch_add(1,Ordering::Relaxed);m.lab_unmatched.fetch_add(1,Ordering::Relaxed);self.bad_output_run=self.bad_output_run.saturating_add(1);return;};
        let (_,enqueued,submitted,ordinal,rtp_timestamp)=self.pending.remove(i).unwrap();
        if id<=self.last_output || generation.load(Ordering::Acquire)!=current{return;}
        self.last_output=id;self.last_output_seq=ordinal;self.ever_output=true;
        // Outputs older than the newest published PTS can never be shown.
        // Keep their compressed references untouched; retire telemetry only.
        self.pending.retain(|x|x.0>id);
        if enqueued.elapsed().as_micros() as u64>timing::GV13_MAX_PICTURE_AGE_US{
            m.gv13_stale_pictures.fetch_add(1,Ordering::Relaxed);
            self.bad_output_run=self.bad_output_run.saturating_add(1);
            return;
        }
        self.bad_output_run=0;
        m.lab_decoder_age.record(submitted.elapsed());m.lab_pts_distance.record(Duration::from_millis(self.seq.saturating_sub(ordinal)));
        // Check the output while its slot remains exclusively owned by the worker.
        if target.format()==VideoPixelFormat::Nv12 {
            if let Some(reference)=crate::offline_lab::expected_luma(rtp_timestamp){
                let t=target.target();
                if t.ptr!=0 && t.pitch>=960 && t.capacity>=t.pitch.saturating_mul(540){
                    let mut samples=[0u8;64];
                    for y in 0..8usize {for x in 0..8usize {
                        let row=(2*y+1)*540/16;let col=(2*x+1)*960/16;
                        samples[y*8+x]=unsafe{std::ptr::read_volatile((t.ptr as *const u8).add(row*t.pitch as usize+col))};
                    }}
                    let error:u64=samples.iter().zip(reference).map(|(a,b)|u64::from(a.abs_diff(*b))).sum();
                    let span=samples.iter().max().unwrap()-samples.iter().min().unwrap();
                    m.gv17_checked.fetch_add(1,Ordering::Relaxed);
                    m.gv17_abs_error.fetch_add(error,Ordering::Relaxed);
                    if span<8{m.gv17_flat.fetch_add(1,Ordering::Relaxed);}
                    if error>64*12{m.gv17_mismatch.fetch_add(1,Ordering::Relaxed);}
                    if ordinal==self.seq{m.gv17_same_au.fetch_add(1,Ordering::Relaxed);}
                }
            }
        }
        let (texture_index,generation)=target.publish(Some(enqueued));*frame_id+=1;
        if let Ok(mut s)=latest.lock(){*s=Some((*frame_id,DecodedFrame{texture_index,generation}));}
    }
}
