//! Re-encode decoded frames, without seeking past cuts or overwriting files.
use super::*;
use std::{fs, path::PathBuf, time::SystemTime};

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("clip.mp4"));
        let _ = fs::remove_dir(&self.0);
    }
}

struct Cut {
    start: u64,
    end: u64,
    offset: u64,
}
fn timeline(keep: &[(u64, u64)], duration: u64) -> M<(Vec<Cut>, u64)> {
    if keep.is_empty() || keep.len() > 2048 {
        return Err(bad());
    }
    let mut cuts = vec![];
    let (mut prev, mut offset) = (0, 0);
    for &(a, b) in keep {
        if a >= b || b > duration.div_ceil(TICKS) || a * TICKS < prev {
            return Err(bad());
        }
        let (start, end) = (a * TICKS, (b * TICKS).min(duration));
        cuts.push(Cut { start, end, offset });
        offset += end - start;
        prev = end;
    }
    Ok((cuts, offset))
}
fn encode(rt: &Runtime, src: &Source, path: &Path, cuts: &[Cut], mix: &super::super::Mix, stop: &AtomicBool) -> M<()> {
    let video = src.video.as_ref().ok_or_else(bad)?;
    if src.audio_tracks > 1 || src.channels > 2 || src.audio.is_some() && !matches!(src.hz, 44100 | 48000) {
        return Err(bad());
    }
    let writer = rt.writer(path)?;
    let out = rt.media_type(MFMediaType_Video, MFVideoFormat_H264)?;
    // SAFETY: all media types and samples live at least through the call.
    unsafe {
        out.SetUINT64(&MF_MT_FRAME_SIZE, ((src.width as u64) << 32) | src.height as u64)?;
        out.SetUINT64(&MF_MT_FRAME_RATE, src.rate)?;
        out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out.SetUINT32(
            &MF_MT_AVG_BITRATE,
            (src.width * src.height * 4).clamp(500000, 15_000_000),
        )?;
        let v = writer.AddStream(&out)?;
        let a = if src.audio.is_some() {
            let ty = rt.media_type(MFMediaType_Audio, MFAudioFormat_AAC)?;
            ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, src.channels as u32)?;
            ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, src.hz as u32)?;
            ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            ty.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16000)?;
            ty.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            Some(writer.AddStream(&ty)?)
        } else {
            None
        };
        writer.SetInputMediaType(v, &video.ty, None)?;
        if let (Some(id), Some(track)) = (a, src.audio.as_ref()) {
            writer.SetInputMediaType(id, &track.ty, None)?;
        }
        writer.BeginWriting()?;
        let period = 10_000_000 * (src.rate as u32) as u64 / (src.rate >> 32);
        src.samples(stop, cuts.last().ok_or_else(bad)?.end, |is_video, t, s| {
            bytes(&s, |raw| {
                let len = if is_video {
                    s.GetSampleDuration()
                        .ok()
                        .filter(|d| *d > 0)
                        .map(|d| d as u64)
                        .unwrap_or(period)
                } else {
                    let align = 2 * src.channels;
                    if raw.len() % align != 0 {
                        return Err(bad());
                    }
                    ((raw.len() / align) as u64 * 10_000_000).div_ceil(src.hz as u64)
                };
                let until = t.saturating_add(len).min(src.duration);
                let i = cuts.partition_point(|c| c.end <= t);
                for cut in cuts[i..].iter().take_while(|c| c.start < until) {
                    let (lo, hi) = (t.max(cut.start), until.min(cut.end));
                    if hi <= lo {
                        continue;
                    }
                    let (id, data) = if is_video {
                        (v, raw)
                    } else {
                        let align = 2 * src.channels;
                        let byte = |time: u64| {
                            (((time - t) * src.hz as u64).div_ceil(10_000_000) as usize * align).min(raw.len())
                        };
                        (a.ok_or_else(bad)?, &raw[byte(lo)..byte(hi)])
                    };
                    if data.is_empty() {
                        continue;
                    }
                    let sample = if is_video {
                        Nv12::planes(data, src.width as usize, src.height as usize, src.stride)?.sample(rt, data)?
                    } else if !mix.envelopes.is_empty() {
                        let mut pcm = data.to_vec();
                        for (n, d) in pcm.chunks_exact_mut(2).enumerate() {
                            let ms = (lo + (n / src.channels) as u64 * 10_000_000 / src.hz as u64) / TICKS;
                            let x = i16::from_le_bytes([d[0], d[1]]);
                            d.copy_from_slice(&mix.apply(ms, x).to_le_bytes());
                        }
                        rt.sample(&pcm)?
                    } else {
                        rt.sample(data)?
                    };
                    sample.SetSampleTime((cut.offset + lo - cut.start) as i64)?;
                    sample.SetSampleDuration((hi - lo) as i64)?;
                    writer.WriteSample(id, &sample)?;
                }
                Ok(())
            })
        })?;
        check(stop)?;
        writer.Finalize()
    }
}
fn verify(rt: &Runtime, path: &Path, src: &Source, duration: u64, stop: &AtomicBool) -> M<()> {
    let check_src = Source::open(rt, path)?;
    if check_src.duration.abs_diff(duration) > 250 * TICKS
        || check_src.width != src.width
        || check_src.height != src.height
        || check_src.audio_tracks != src.audio_tracks
    {
        return Err(bad());
    }
    for track in check_src.video.iter().chain(check_src.audio.iter()) {
        let mut ok = false;
        for _ in 0..64 {
            check(stop)?;
            let (mut s, mut flags, mut index, mut time) = (None, 0, 0, 0);
            // SAFETY: synchronous reader, initialized sample slot.
            unsafe {
                check_src.reader.ReadSample(
                    track.index,
                    0,
                    Some(&mut index),
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut s),
                )?;
                if index != track.index || flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    return Err(bad());
                }
                if let Some(sample) = s
                    && sample.GetTotalLength()? > 0
                {
                    ok = true;
                    break;
                }
            }
        }
        if !ok {
            return Err(bad());
        }
    }
    Ok(())
}
pub(in crate::media) fn render(
    src: &Path,
    dest: &Path,
    keep: &[(u64, u64)],
    mix: &super::super::Mix,
    stop: &AtomicBool,
) -> Result<(), String> {
    if !local(dest)
        || dest.extension().is_none_or(|x| !x.eq_ignore_ascii_case("mp4"))
        || dest.try_exists().unwrap_or(true)
    {
        return Err("Нужен новый локальный файл MP4".into());
    }
    check(stop).map_err(error)?;
    let rt = Runtime::new()?;
    let source = Source::open(&rt, src).map_err(error)?;
    let (cuts, duration) = timeline(keep, source.duration).map_err(error)?;
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = dest.with_file_name(format!(".windive-{}-{stamp}", std::process::id()));
    fs::create_dir(&dir).map_err(|_| "Не удалось создать временную папку")?;
    let stage = Stage(dir);
    let path = stage.0.join("clip.mp4");
    encode(&rt, &source, &path, &cuts, mix, stop).map_err(error)?;
    verify(&rt, &path, &source, duration, stop).map_err(error)?;
    check(stop).map_err(error)?;
    // Atomic create, including if another process has created dest meanwhile.
    fs::hard_link(&path, dest).map_err(|_| "Не удалось сохранить новый MP4 без перезаписи".into())
}
#[test]
fn timeline_checks_overlaps_and_removes_gaps() {
    let (cuts, total) = timeline(&[(10, 20), (30, 41)], 40 * TICKS + 10).unwrap();
    assert_eq!(cuts[1].offset, 10 * TICKS);
    assert_eq!(total, 20 * TICKS + 10);
    for cuts in [&[][..], &[(20, 10)], &[(0, 20), (19, 22)], &[(0, u64::MAX)]] {
        assert!(timeline(cuts, 100 * TICKS).is_err());
    }
}
