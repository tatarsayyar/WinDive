//! GigaEdge EOU uses 10 log-magnitude mel frames per recurrent step.
use super::*;
use std::{fs::File,path::PathBuf};

const FFT: usize=512;
const BINS: usize=FFT/2+1;
const HOP: usize=160;
const WINDOW: usize=320;
const MELS: usize=64;
// Match the active voice VAD's minimum RMS, on PCM before resampling.
const ACTIVE_RMS_FLOOR: f32=75.0;

// A recurrent result spans 10 mel hops, not just the latest PCM block.
// A block of silence in a syllable must not re-arm an old endpoint.
#[derive(Default)]
struct QuietWindow(usize);

impl QuietWindow {
    fn observe(&mut self, status: &mut Option<bool>, pcm: &[i16]) {
        let active = pcm.iter().map(|&x| f32::from(x).powi(2)).sum::<f32>()
            > pcm.len() as f32 * ACTIVE_RMS_FLOOR.powi(2);
        // Each resampled block contributes 320 samples (two 10 ms hops).
        self.0 = if active { 0 } else { (self.0 + 2).min(10) };
        if self.0 < 10 && *status == Some(true) {
            *status = Some(false);
        }
    }
}

pub(super) struct Detector {
    model: Session,
    hidden: Option<(Obj,Obj)>,
    audio: Vec<f32>,
    frames: Vec<f32>,
    status: Option<bool>,
    quiet: QuietWindow,
    twiddle: Vec<(f32,f32)>,
    window: Vec<f32>,
    mel: Vec<Vec<(usize,f32)>>,
    noise: u32,
    _pin: File,
    _dirs: Vec<File>,
}

impl Detector {
    pub(super) fn load(env:&Obj)->R<Self> {
        let root=std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
            .ok_or(INVALID)?.join("WinDive/Models/gigaedge-tts/eou/model");
        let path=root.join("eou.onnx");
        if !path.is_file() {return Err(INVALID.into());}
        let manifest=Registry::bundled()?;
        let desc=&manifest.data["gigaedge"]["eou"]["files"]["model/eou.onnx"];
        let size=desc["size"].as_u64().filter(|x|(1..=4_000_000).contains(x)).ok_or(INVALID)?;
        let hash=desc["sha256"].as_str().ok_or(INVALID)?;
        let pin=verified_file(&path,hash,size)?;
        let dirs=stamp::pin_parents(&path,&pin).ok_or(INVALID)?;
        let options=session_options(&env.1,1,2)?;
        let model=Session::from_path(env,&options,&path)?;
        let names=|actual:&[CString],expected:&[&str]|actual.len()==expected.len() &&
            actual.iter().zip(expected).all(|(a,b)|a.to_bytes()==b.as_bytes());
        if !names(&model.inputs,&["input","h0","c0"]) || !names(&model.outputs,&["eou","vad","hn","cn"]) {
            return Err(INVALID.into());
        }
        let tau=std::f32::consts::TAU;
        let twiddle=(0..FFT/2).map(|i|{
            let (sin,cos)=(-tau*i as f32/FFT as f32).sin_cos();
            (cos,sin)
        }).collect();
        let window=(0..WINDOW).map(|i|0.5-0.5*(tau*i as f32/(WINDOW-1) as f32).cos()).collect();
        // HTK frequency warp and triangular weights in hertz, as in the SDK.
        let edge:Vec<_>=(0..MELS+2).map(|m|700.0*((1.0_f32+8000.0/700.0)
            .powf(m as f32/(MELS+1) as f32)-1.0)).collect();
        let mel=(0..MELS).map(|m|(0..BINS).filter_map(|i|{
            let hz=16000.0*i as f32/FFT as f32;
            let weight=((hz-edge[m])/(edge[m+1]-edge[m]))
                .min((edge[m+2]-hz)/(edge[m+2]-edge[m+1]));
            (weight>0.0).then_some((i,weight))
        }).collect()).collect();
        Ok(Self{model,hidden:None,audio:Vec::with_capacity(640),
            frames:Vec::with_capacity(640),status:None,quiet:QuietWindow::default(),twiddle,window,mel,noise:12345,
            _pin:pin,_dirs:dirs})
    }

    pub(super) fn reset(&mut self) {
        self.hidden=None;
        self.status=None;
        self.quiet=QuietWindow::default();
        self.audio.clear();
        self.frames.clear();
    }

    pub(super) fn feed(&mut self,pcm:&[i16])->R<Option<bool>> {
        self.audio.extend(crate::voice::resample(pcm).iter().map(|&x|{
            // The SDK dithers by around 1e-8 before pre-emphasis.
            self.noise=self.noise.wrapping_mul(1664525).wrapping_add(1013904223);
            f32::from(x)/32768.0 + 1e-8*(self.noise as f32/(u32::MAX as f32)-0.5)
        }));
        while self.audio.len()>=WINDOW {
            let mut spectrum=[(0.0_f32,0.0_f32);FFT];
            for i in 0_usize..WINDOW {
                let previous=if i==0 {self.audio[0]} else {self.audio[i-1]};
                let sample=(self.audio[i]-0.97*previous)*self.window[i];
                spectrum[i.reverse_bits()>>(usize::BITS-9)]=(sample,0.0);
            }
            let mut width=2;
            while width<=FFT {
                let half=width/2;
                for group in spectrum.chunks_exact_mut(width) {
                    for j in 0..half {
                        let (re,im)=group[j+half];
                        let (cos,sin)=self.twiddle[j*FFT/width];
                        let (u,v)=(re*cos-im*sin,re*sin+im*cos);
                        let (a,b)=group[j];
                        group[j]=(a+u,b+v);
                        group[j+half]=(a-u,b-v);
                    }
                }
                width*=2;
            }
            let magnitude:Vec<_>=spectrum[..BINS].iter().map(|(r,i)|(r*r+i*i).sqrt()).collect();
            self.frames.extend(self.mel.iter().map(|band|band.iter()
                .map(|&(i,w)|magnitude[i]*w).sum::<f32>().max(1e-25).ln()));
            self.audio.drain(..HOP);
            if self.frames.len()==10*MELS {
                let api=&self.model.session.1;
                let (h,c)=match self.hidden.take(){
                    Some(state)=>state,
                    None=>(Obj::tensor(api,&[2,1,128],&[0.0_f32;256])?,
                           Obj::tensor(api,&[2,1,128],&[0.0_f32;256])?),
                };
                let features=Obj::tensor(api,&[1,1,640],&self.frames)?;
                let mut score=self.model.run_refs(&[&features,&h,&c])?;
                self.frames.clear();
                let c=score.pop().ok_or(INVALID)?;
                let h=score.pop().ok_or(INVALID)?;
                let vad=*score.get(1).ok_or(INVALID)?.read::<f32>()?.first().ok_or(INVALID)?;
                let eou=*score.first().ok_or(INVALID)?.read::<f32>()?.first().ok_or(INVALID)?;
                if !eou.is_finite() || !vad.is_finite() {return Err(INVALID.into());}
                self.status=Some(eou>=0.65 && vad<=0.25);
                self.hidden=Some((h,c));
            }
        }
        // A positive applies only to the quiet interval that produced it.
        // Clear the cache itself so it cannot reappear on the next quiet block.
        self.quiet.observe(&mut self.status,pcm);
        Ok(self.status)
    }
}

#[test]
fn resumed_speech_invalidates_eou_until_a_fresh_decision() {
    let quiet=[0;480];
    let speech=std::array::from_fn::<_,480,_>(|i|if i%2==0 {200} else {-200});
    let mut window = QuietWindow::default();
    let mut status=None;
    window.observe(&mut status,&speech);
    assert_eq!(status,None);

    for _ in 0..4 { window.observe(&mut status, &quiet); }
    status=Some(true);
    window.observe(&mut status,&quiet);
    assert_eq!(status,Some(true));
    window.observe(&mut status,&speech);
    assert_eq!(status,Some(false));
    window.observe(&mut status,&quiet);
    assert_eq!(status,Some(false));

    // A delayed recurrent score during the short gap must not re-arm it.
    for _ in 0..3 {
        status = Some(true);
        window.observe(&mut status, &quiet);
        assert_eq!(status, Some(false));
    }
    status=Some(true); // The next positive model decision can end the new phrase.
    window.observe(&mut status,&quiet);
    assert_eq!(status,Some(true));
}
