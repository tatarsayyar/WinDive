//! Local Media Foundation only. No MF imports in WinDive's PE loader table.
mod native;
mod render;
mod sheet;
use native::Runtime;
pub(super) use render::render;
pub(super) use sheet::contact_sheet;
use std::{
    fs::{File, OpenOptions},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, Prefix},
    sync::atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Foundation::{E_ABORT, E_FAIL},
        Media::MediaFoundation::*,
    },
    core::{Error, GUID, Result as M},
};

const MAX_MS: u64 = 60 * 60 * 1000;
const W: usize = 256;
const H: usize = 144;
const TICKS: u64 = 10_000; // MF ticks in one millisecond
pub(super) struct Frame {
    pub ms: u64,
    pub bgra: Vec<u8>,
}
pub(super) struct Decoded {
    pub pcm: Vec<i16>,
    pub rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub video: bool,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub audio_tracks: u32,
    pub scenes_ms: Vec<u64>,
    pub frames: Vec<Frame>,
}
#[track_caller]
fn bad() -> Error {
    if std::env::var_os("WINDIVE_PROFILE").is_some() {
        println!("mf_reject line={}",std::panic::Location::caller().line());
    }
    Error::from_hresult(E_FAIL)
}
fn check(stop: &AtomicBool) -> M<()> {
    if stop.load(Ordering::Acquire) {
        return Err(Error::from_hresult(E_ABORT));
    }
    Ok(())
}
fn error(e: Error) -> String {
    if e.code() == E_ABORT {
        return "Остановлено".into();
    }
    format!(
        "Media Foundation · {:08X}. Проверьте формат, кодеки и длительность файла.",
        e.code().0
    )
}
fn local(path: &Path) -> bool {
    let mut parts = path.components();
    matches!(parts.next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
        && parts.next() == Some(Component::RootDir)
        && parts.all(|p| matches!(p,Component::Normal(s) if !s.to_string_lossy().contains([':', '\0'])))
        && path.ancestors().skip(1).all(|p| {
            p.symlink_metadata()
                .is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
        })
}
fn pin(path: &Path) -> M<File> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !local(path)
        || !matches!(
            ext.as_str(),
            "mp4" | "m4v" | "mov" | "mkv" | "wmv" | "avi" | "webm" | "mp3" | "m4a" | "aac" | "flac" | "wma" | "wav"
        )
    {
        return Err(bad());
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000)
        .open(path)
        .map_err(|_| bad())?;
    let m = file.metadata().map_err(|_| bad())?;
    if !m.is_file() || m.file_attributes() & 0x400 != 0 || !(1..=16 * 1024 * 1024 * 1024).contains(&m.len()) {
        return Err(bad());
    }
    Ok(file)
}
struct Track {
    index: u32,
    ty: IMFMediaType,
}
struct Source {
    reader: IMFSourceReader,
    video: Option<Track>,
    audio: Option<Track>,
    width: u32,
    height: u32,
    rate: u64,
    stride: usize,
    hz: usize,
    channels: usize,
    audio_tracks: u32,
    duration: u64,
    _pin: File,
}
impl Source {
    fn open(rt: &Runtime, path: &Path) -> M<Self> {
        let file = pin(path)?;
        let reader = rt.reader(path)?;
        // SAFETY: all objects are synchronous, on the same apartment as Runtime.
        unsafe {
            let duration = u64::try_from(
                &reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)?,
            )?;
            if !(1..=MAX_MS * TICKS).contains(&duration) {
                return Err(bad());
            }
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            let (mut video, mut audio) = (None, None);
            let (mut width, mut height, mut rate, mut stride) = (0, 0, 0, 0);
            let (mut hz, mut channels, mut audio_tracks) = (0, 0, 0);
            for index in 0..64 {
                let Ok(native) = reader.GetNativeMediaType(index, 0) else {
                    break;
                };
                let kind = native.GetGUID(&MF_MT_MAJOR_TYPE)?;
                if kind == MFMediaType_Audio {
                    audio_tracks += 1;
                }
                let is_video = kind == MFMediaType_Video;
                let subtype = if is_video && video.is_none() {
                    MFVideoFormat_NV12
                } else if kind == MFMediaType_Audio && audio.is_none() {
                    MFAudioFormat_PCM
                } else {
                    continue;
                };
                let requested = rt.media_type(kind, subtype)?;
                if !is_video {
                    requested.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                }
                reader.SetStreamSelection(index, true)?;
                reader.SetCurrentMediaType(index, None, &requested)?;
                let ty = reader.GetCurrentMediaType(index)?;
                if ty.GetGUID(&MF_MT_SUBTYPE)? != subtype {
                    return Err(bad());
                }
                if is_video {
                    let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
                    width = (size >> 32) as u32;
                    height = size as u32;
                    // The decoder may advertise macroblock storage while the
                    // original media type describes the visible aperture.
                    if let Ok(native_size)=native.GetUINT64(&MF_MT_FRAME_SIZE) {
                        let visible=native_size as u32;
                        if (native_size>>32) as u32==width && (2..=8192).contains(&visible)
                            && visible%2==0 && visible.next_multiple_of(16)==height {
                            height=visible;
                        }
                    }
                    rate = ty
                        .GetUINT64(&MF_MT_FRAME_RATE)
                        .or_else(|_| native.GetUINT64(&MF_MT_FRAME_RATE))?;
                    stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width) as usize;
                    if width < 2
                        || height < 2
                        || width % 2 != 0
                        || height % 2 != 0
                        || width > 8192
                        || height > 8192
                        || stride < width as usize
                        || stride > 16384
                        || rate as u32 == 0
                        || rate >> 32 == 0
                    {
                        return Err(bad());
                    }
                    video = Some(Track { index, ty });
                } else {
                    hz = ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)? as usize;
                    channels = ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize;
                    if !(8000..=192000).contains(&hz)
                        || !(1..=8).contains(&channels)
                        || ty.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? != 16
                    {
                        return Err(bad());
                    }
                    audio = Some(Track { index, ty });
                }
            }
            if video.is_none() && audio.is_none() {
                return Err(bad());
            }
            Ok(Self {
                reader,
                video,
                audio,
                width,
                height,
                rate,
                stride,
                hz,
                channels,
                audio_tracks,
                duration,
                _pin: file,
            })
        }
    }
    fn sync_format(&mut self,index:u32,video:bool,initial:bool)->M<bool> {
        // Decoder discovery may refine pitch or AAC output before the first
        // sample. Once a stream has delivered data, its layout is immutable.
        unsafe {
            let ty=self.reader.GetCurrentMediaType(index)?;
            if video {
                let size=ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
                let (width,height)=((size>>32) as u32,size as u32);
                let pitch=ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width) as usize;
                if ty.GetGUID(&MF_MT_SUBTYPE)?!=MFVideoFormat_NV12 || width!=self.width
                    || !(height==self.height || height==self.height.next_multiple_of(16))
                    || !(width as usize..=16384).contains(&pitch) || pitch%2!=0
                    || !initial && pitch!=self.stride {return Ok(false);}
                self.stride=pitch;
            } else {
                let hz=ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)? as usize;
                let channels=ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize;
                if ty.GetGUID(&MF_MT_SUBTYPE)?!=MFAudioFormat_PCM
                    || ty.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?!=16
                    || !(8000..=192000).contains(&hz) || !(1..=8).contains(&channels)
                    || !initial && (hz!=self.hz || channels!=self.channels) {return Ok(false);}
                self.hz=hz;
                self.channels=channels;
            }
            Ok(true)
        }
    }
    fn samples(&mut self, stop:&AtomicBool, end:u64, negotiate:bool,
        mut apply:impl FnMut(&Self,bool,u64,IMFSample)->M<()>) -> M<()> {
        let mut delivered=[false;2];
        let (mut v_end, mut a_end) = (self.video.is_none(), self.audio.is_none());
        let mut empty = 0;
        for _ in 0..2_000_000 {
            check(stop)?;
            let (mut index, mut flags, mut time, mut sample) = (0, 0, 0, None);
            // Do not deselect a drained stream: some MP4 sources return
            // E_FAIL on the next ANY_STREAM read, losing the final AAC packet.
            let wanted = match (v_end, a_end) {
                (true, true) => return Ok(()),
                (true, false) => self.audio.as_ref().ok_or_else(bad)?.index,
                (false, true) => self.video.as_ref().ok_or_else(bad)?.index,
                (false, false) => MF_SOURCE_READER_ANY_STREAM.0 as u32,
            };
            // SAFETY: synchronous reader, stack output slots live through the call.
            unsafe {
                self.reader.ReadSample(
                    wanted,
                    0,
                    Some(&mut index),
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(bad());
            }
            let is_video = self.video.as_ref().is_some_and(|t| t.index == index);
            if !is_video && self.audio.as_ref().is_none_or(|t| t.index != index) {
                return Err(bad());
            }
            let track=usize::from(is_video);
            let first=!delivered[track];
            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 || first && sample.is_some())
                && !self.sync_format(index,is_video,negotiate && first)? {
                return Err(bad());
            }
            if let Some(sample) = sample {
                empty = 0;
                if time >= 0 && (time as u64) < end {
                    apply(self,is_video,time as u64,sample)?;
                    delivered[track]=true;
                }
            } else {
                empty += 1;
                if empty > 2048 {
                    return Err(bad());
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || time >= end as i64 {
                if is_video {
                    v_end = true;
                } else {
                    a_end = true;
                }
                if v_end && a_end {
                    return Ok(());
                }
            }
        }
        Err(bad())
    }
}
// NV12 stores UV after all *coded* luma rows. The display aperture may end
// earlier; dropping bytes only from the tail corrupts the chroma plane.
struct Nv12<'a> {
    y: &'a [u8],
    uv: &'a [u8],
    pitch: usize,
}
impl<'a> Nv12<'a> {
    fn planes(raw: &'a [u8], width: usize, height: usize, stride: usize) -> M<Self> {
        if !(2..=8192).contains(&width) || !(2..=8192).contains(&height)
            || width%2!=0 || height%2!=0 || !(width..=16384).contains(&stride) {return Err(bad());}
        // ConvertToContiguousBuffer can remove row padding but retain coded
        // luma rows. Accept only exact, bounded NV12 plane layouts.
        let layout=|pitch:usize| {
            let rows=raw.len().checked_mul(2)?/(3*pitch);
            (pitch%2==0 && (height..=height+64).contains(&rows) && rows%2==0
                && rows*pitch*3/2==raw.len()).then_some((pitch,rows))
        };
        let (pitch,rows)=if raw.len()==width*height*3/2 {(width,height)}
            else {layout(stride).or_else(||layout(width).filter(|&(_,rows)|rows==height.next_multiple_of(16)))
                .ok_or_else(bad)?};
        let visible = height * pitch;
        let uv = rows * pitch;
        Ok(Self {
            y: &raw[..visible],
            uv: &raw[uv..uv + visible / 2],
            pitch,
        })
    }
    fn sample(&self, rt: &Runtime, raw: &[u8]) -> M<IMFSample> {
        if self.y.len() + self.uv.len() == raw.len() {
            return rt.sample(raw);
        }
        rt.sample(&[self.y, self.uv].concat())
    }
}
#[test]
fn padded_nv12_keeps_chroma_at_the_actual_plane_boundary() {
    let mut raw = vec![0; 1280 * 544 * 3 / 2];
    raw[1280 * 534 - 1] = 9;
    raw[1280 * 544] = 42;
    let view = Nv12::planes(&raw, 1280, 534, 1280).unwrap();
    assert_eq!(view.y.last(), Some(&9));
    assert_eq!(view.uv[0], 42);
    assert_eq!(view.uv.len(), 1280 * 267);
    assert!(Nv12::planes(&raw[1..], 1280, 534, 1280).is_err());
}
#[test]
fn nv12_accepts_visible_and_coded_rows_without_guessing_chroma() {
    for (pitch,rows) in [(640usize,360usize),(640,368),(768,368)] {
        let mut raw=vec![0;pitch*rows*3/2];
        raw[pitch*rows]=113;
        let p=Nv12::planes(&raw,640,360,768).unwrap();
        assert_eq!((p.pitch,p.y.len(),p.uv[0]),(pitch,pitch*360,113));
        assert!(Nv12::planes(&raw[1..],640,360,768).is_err());
    }
    let mut pcm=Vec::new();
    audio(&[3,0].repeat(2400),24000,1,0,&mut pcm).unwrap();
    assert_eq!(pcm,vec![3;1600]);
}
fn bytes<T>(sample: &IMFSample, f: impl FnOnce(&[u8]) -> M<T>) -> M<T> {
    struct Locked(IMFMediaBuffer);
    impl Drop for Locked {
        fn drop(&mut self) {
            unsafe {
                let _ = self.0.Unlock();
            }
        }
    }
    // SAFETY: length is validated against capacity while locked. The callback
    // cannot retain the borrowed slice, including on early error.
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let (mut ptr, mut cap, mut len) = (std::ptr::null_mut(), 0, 0);
        buf.Lock(&mut ptr, Some(&mut cap), Some(&mut len))?;
        let _lock = Locked(buf);
        if ptr.is_null() || len == 0 || len > cap || len > 128 * 1024 * 1024 {
            return Err(bad());
        }
        f(std::slice::from_raw_parts(ptr, len as usize))
    }
}
pub(super) fn decode(path: &Path, stop: &AtomicBool) -> Result<Decoded, String> {
    let rt = Runtime::new()?;
    let mut src = Source::open(&rt, path).map_err(error)?;
    let mut pcm = vec![];
    let mut frames: Vec<(u64, Frame)> = vec![];
    let mut next = 0;
    let mut scenes_ms = Vec::new();
    let mut prev = Vec::new();
    let mut bin = None;
    let bins = if src.duration <= 60_000 * TICKS { 9 } else { 16 };
    let interval = (src.duration / (2 * bins)).clamp(1, 500 * TICKS);
    src.samples(stop, src.duration, true, |src, video, t, s| {
        if video {
            if t < next {
                return Ok(());
            }
            next = t + interval;
            let frame = bytes(&s, |raw| sheet::thumbnail(src, raw, t / TICKS))?;
            let luma: Vec<_> = frame
                .bgra
                .chunks_exact(4)
                .step_by(7)
                .map(|p| ((29 * u16::from(p[0]) + 150 * u16::from(p[1]) + 77 * u16::from(p[2])) >> 8) as u8)
                .collect();
            let delta = prev
                .iter()
                .zip(&luma)
                .map(|(a, b)| u64::from(u8::abs_diff(*a, *b)))
                .sum::<u64>()
                / luma.len() as u64;
            if delta > 38 && scenes_ms.len() < 1024 {
                scenes_ms.push(t / TICKS);
            }
            prev = luma;
            let current = t * bins / src.duration;
            if bin != Some(current) {
                frames.push((delta, frame));
                bin = Some(current);
            } else if let Some(best) = frames.last_mut()
                && delta > best.0
            {
                *best = (delta, frame);
            }
        } else {
            bytes(&s, |raw| audio(raw, src.hz, src.channels, t, &mut pcm))?;
        }
        Ok(())
    })
    .map_err(error)?;
    if src.video.is_some() && frames.is_empty() || src.audio.is_some() && pcm.is_empty() {
        return Err(error(bad()));
    }
    Ok(Decoded {
        rate: src.hz as u32,
        channels: src.channels as u16,
        pcm,
        duration_ms: src.duration.div_ceil(TICKS),
        video: src.video.is_some(),
        width: src.width,
        height: src.height,
        fps: if src.rate == 0 {
            0.0
        } else {
            (src.rate >> 32) as f64 / (src.rate as u32) as f64
        },
        audio_tracks: src.audio_tracks,
        scenes_ms,
        frames: frames.into_iter().map(|(_, f)| f).collect(),
    })
}
// Area downsample and channel average. Anchor each packet to its PTS so
// rounding a packet never accumulates into transcript drift.
fn audio(raw: &[u8], hz: usize, ch: usize, t: u64, out: &mut Vec<i16>) -> M<()> {
    if raw.len() % (ch * 2) != 0 {
        return Err(bad());
    }
    let start = (t / 625) as usize;
    let count = raw.len() / (ch * 2);
    let n = (count * 16000).div_ceil(hz);
    if start + n > MAX_MS as usize * 16 + 16000 {
        return Err(bad());
    }
    if out.len() < start {
        out.resize(start, 0);
    }
    for i in out.len() - start..n {
        let a = i * hz / 16000;
        let b = (((i + 1) * hz / 16000).max(a + 1)).min(count);
        let samples = &raw[a * ch * 2..b * ch * 2];
        let sum = samples
            .chunks_exact(2)
            .map(|p| i64::from(i16::from_le_bytes([p[0], p[1]])))
            .sum::<i64>();
        out.push((sum / (samples.len() / 2) as i64) as i16);
    }
    Ok(())
}
#[test]
fn packet_clock_preserves_gaps_without_overlap() {
    let mut dst = vec![];
    let raw = [1, 0, 3, 0].repeat(6);
    audio(&raw, 48000, 2, 0, &mut dst).unwrap();
    audio(&raw, 48000, 2, 625, &mut dst).unwrap();
    audio(&raw, 48000, 2, 4 * 625, &mut dst).unwrap();
    assert_eq!(dst, [2, 2, 2, 0, 2, 2]);
    assert!(audio(&raw[..7], 48000, 2, 0, &mut dst).is_err());
}

#[test]
fn reject_remote_media_and_alternate_streams_before_opening() {
    for path in [
        r"\\server\videos\movie.mp4",
        r"\\?\C:\movie.mp4",
        r"C:\movie.mp4:stream.mp4",
        r"C:\video\..\movie.mp4",
        "https://example.invalid/movie.mp4",
        "movie.mp4",
    ] {
        assert!(!local(Path::new(path)));
    }
}

#[test]
fn mono_rate_conversion_preserves_constant_level() {
    let mut out = vec![];
    let raw = (-500i16).to_le_bytes().repeat(4410);
    audio(&raw, 44100, 1, 0, &mut out).unwrap();
    assert_eq!(out.len(), 1600);
    assert!(out.iter().all(|v| *v == -500));
}

// Stream a second decode in the source format. Never re-export the ASR proxy.
// All offsets are source sample frames (not individual channels).
pub(super) fn export_wave(
    path: &Path,
    dst: &Path,
    mix: &super::Mix,
    keep: &[(u64, u64)],
    format: (u32,u16),
    stop: &AtomicBool,
) -> Result<(), String> {
    use std::io::{BufWriter, Seek, SeekFrom, Write};
    let rt = Runtime::new()?;
    let mut src = Source::open(&rt, path).map_err(error)?;
    // The first complete decode established the actual PCM layout. The
    // independent export decode must agree before writing any sample data.
    let hz = u64::from(format.0);
    let frame = usize::from(format.1) * 2;
    if src.audio.is_none() || !(8000..=192000).contains(&hz) || !(1..=8).contains(&format.1) {
        return Err(super::BAD.into());
    }
    let segments: Vec<_> = keep.iter().map(|&(a, b)| (a * hz / 1000, b * hz / 1000)).collect();
    let size = segments.iter().map(|&(a, b)| b - a).sum::<u64>() * frame as u64;
    let header = wave_header(format.0,format.1,size).ok_or(super::BAD)?;
    let mut out = BufWriter::new(File::create_new(dst).map_err(|_| super::IO)?);
    out.write_all(&header).map_err(|_| super::IO)?;
    let mut cursor = 0;
    let mut written = 0u64;
    let mut block = Vec::new();
    src.samples(stop, src.duration, true, |src,video,t,sample| {
        if video {return Ok(());}
        if src.hz as u64!=hz || src.channels*2!=frame {return Err(bad());}
        bytes(&sample, |raw| {
            if raw.len() % frame != 0 {
                return Err(bad());
            }
            let pts = (t * hz + 5_000_000) / 10_000_000;
            let first = if pts.abs_diff(cursor) <= 1 { cursor } else { pts };
            let last = first + (raw.len() / frame) as u64;
            for &(a, b) in &segments {
                if a >= last {
                    break;
                }
                if b <= cursor {
                    continue;
                }
                let start = a.max(cursor);
                let end = b.min(last);
                if end <= start {
                    continue;
                }
                let gap = first.min(end).saturating_sub(start);
                if gap > 0 {
                    out.seek(SeekFrom::Current((gap * frame as u64) as i64))
                        .map_err(|_| bad())?;
                    written += gap * frame as u64;
                }
                let from = start.max(first);
                if from >= end {
                    continue;
                }
                let chunk = &raw[(from - first) as usize * frame..(end - first) as usize * frame];
                if mix.envelopes.is_empty() {
                    out.write_all(chunk).map_err(|_| bad())?
                } else {
                    block.clear();
                    for (i, row) in chunk.chunks_exact(frame).enumerate() {
                        let ms = (from + i as u64) * 1000 / hz;
                        for v in row.chunks_exact(2) {
                            block.extend_from_slice(&mix.apply(ms, i16::from_le_bytes([v[0], v[1]])).to_le_bytes());
                        }
                    }
                    out.write_all(&block).map_err(|_| bad())?;
                }
                written += chunk.len() as u64;
            }
            cursor = cursor.max(last);
            Ok(())
        })
    })
    .map_err(error)?;
    if written == 0 || written > size || size - written > hz * frame as u64 / 4 {
        return Err(super::BAD.into());
    }
    out.flush().map_err(|_| super::IO)?;
    out.get_ref()
        .set_len(size + 44)
        .and_then(|_| out.get_ref().sync_all())
        .map_err(|_| super::IO.to_owned())
}
fn wave_header(rate: u32, channels: u16, bytes: u64) -> Option<[u8; 44]> {
    let data = u32::try_from(bytes).ok()?;
    let mut h = *b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\x10\0data\0\0\0\0";
    h[4..8].copy_from_slice(&data.checked_add(36)?.to_le_bytes());
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    h[32..34].copy_from_slice(&(channels * 2).to_le_bytes());
    h[40..44].copy_from_slice(&data.to_le_bytes());
    Some(h)
}
#[test]
fn wave_export_matches_native_sample_frame() {
    let h = wave_header(44100, 2, 176400).unwrap();
    assert_eq!(&h[22..24], &2u16.to_le_bytes());
    assert_eq!(&h[28..32], &176400u32.to_le_bytes());
    assert!(wave_header(48000, 2, u32::MAX as u64).is_none());
}
