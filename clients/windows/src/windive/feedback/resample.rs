//! Windowed sinc resampling with the filter phase retained between PCM chunks.
const HALF: usize = 12;
const TAPS: usize = 2 * HALF;
const PHASES: usize = 128;

pub(super) struct Sinc {
    input_rate: usize,
    output_rate: usize,
    phase: usize,
    samples: Vec<i16>,
    table: Vec<[f32; TAPS]>,
}

impl Sinc {
    pub fn new(input_rate:u32,output_rate:u32)->Option<Self> {
        if input_rate==output_rate {return None;}
        let cutoff=(output_rate as f64 / input_rate as f64).min(1.0)*0.94;
        let table=(0..PHASES).map(|fraction|{
            let offset=fraction as f64 / PHASES as f64;
            let mut coefficients=std::array::from_fn(|tap|{
                let x=tap as f64 - (HALF as f64 - 1.0) - offset;
                let phase=std::f64::consts::PI*x;
                let sinc=if x.abs()<1e-9 {cutoff} else {(cutoff*phase).sin()/phase};
                let window=0.5+0.5*(phase/HALF as f64).cos();
                (sinc*window) as f32
            });
            let sum: f32=coefficients.iter().sum();
            coefficients.iter_mut().for_each(|sample| *sample/=sum);
            coefficients
        }).collect();
        Some(Self{input_rate:input_rate as usize,output_rate:output_rate as usize,
            phase:(HALF-1)*output_rate as usize,samples:vec![0;HALF-1],table})
    }

    pub fn push(&mut self,data:&[i16])->Vec<i16> {
        self.samples.extend_from_slice(data);
        let mut output=Vec::with_capacity(data.len()*self.output_rate/self.input_rate+1);
        while self.phase/self.output_rate+HALF < self.samples.len() {
            let center=self.phase/self.output_rate;
            let phase=(self.phase%self.output_rate)*PHASES/self.output_rate;
            let start=center-(HALF-1);
            let sample:f32=self.samples[start..start+TAPS].iter().zip(&self.table[phase])
                .map(|(&sample,&coefficient)|f32::from(sample)*coefficient).sum();
            output.push(sample.round().clamp(i16::MIN as f32,i16::MAX as f32) as i16);
            self.phase+=self.input_rate;
        }
        let keep=self.phase/self.output_rate-(HALF-1);
        self.samples.drain(..keep);
        self.phase-=keep*self.output_rate;
        output
    }
}

#[test]
fn splitting_pcm_does_not_change_resampled_audio() {
    let samples:Vec<_>=(0..1200).map(|i|((i as f32 *0.12).sin()*18000.) as i16).collect();
    let mut all=Sinc::new(24_000,48_000).unwrap();
    let expected=all.push(&samples);
    let mut streaming=Sinc::new(24_000,48_000).unwrap();
    let streamed: Vec<_>=samples.chunks(37).flat_map(|chunk|streaming.push(chunk)).collect();
    assert_eq!(streamed,expected);
    assert!(expected.len().abs_diff(2400)<30);
}
