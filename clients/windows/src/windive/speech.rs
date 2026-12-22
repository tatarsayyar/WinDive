//! Offline GigaAM and GigaEdge inference. Only pinned local assets reach native code.
pub mod audio {
    //! Shared-mode WASAPI and bounded RIFF/WAVE I/O for speech.
    use crate::{CANCEL, R};
    use std::{
        fs::File,
        io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
        marker::PhantomData,
        path::Path,
        ptr,
        rc::Rc,
        sync::atomic::Ordering::Relaxed,
        thread,
        time::{Duration, Instant},
    };
    use windows::Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            AUDCLNT_STREAMFLAGS_NOPERSIST, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, EDataFlow,
            IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
            WAVEFORMATEX, eCapture, eConsole, eRender,
        },
        System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
        },
    };

    const MIC_RATE: u32 = 16_000;
    const PLAY_RATE: u32 = 24_000;
    const CHUNK: usize = 320; // 20 ms at MIC_RATE
    const POLL: Duration = Duration::from_millis(4);
    const IDLE: Duration = Duration::from_millis(20);

    fn check_cancel() -> R {
        if CANCEL.load(Relaxed) {
            Err("Stopped".into())
        } else {
            Ok(())
        }
    }

    // COM initialization and all associated interfaces stay on this thread.
    struct Com(bool, PhantomData<Rc<()>>);
    impl Com {
        fn new() -> R<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == RPC_E_CHANGED_MODE {
                return Ok(Self(false, PhantomData)); // borrow the existing apartment
            }
            hr.ok()?; // S_FALSE also needs a matching CoUninitialize
            Ok(Self(true, PhantomData))
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn endpoint(devices: &IMMDeviceEnumerator, flow: EDataFlow, id: &str) -> R<IMMDevice> {
        unsafe {
            if id.is_empty() || id == "default" {
                return Ok(devices.GetDefaultAudioEndpoint(flow, eConsole)?);
            }
            // Match an active endpoint ID from the requested flow, never a render device for capture.
            let list = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            for index in 0..list.GetCount()? {
                let device = list.Item(index)?;
                let name = device.GetId()?;
                let candidate = name.to_string();
                CoTaskMemFree(Some(name.0.cast()));
                if candidate? == id {
                    return Ok(device);
                }
            }
        }
        Err("Audio endpoint not found".into())
    }

    struct Stream {
        client: IAudioClient,
        started: bool,
        _com: Com, // drop after the client (and after its services in callers)
    }
    impl Stream {
        fn new(flow: EDataFlow, id: &str, rate: u32) -> R<Self> {
            check_cancel()?;
            let com = Com::new()?;
            let devices = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
            let device = endpoint(&devices, flow, id)?;
            let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
            let format = WAVEFORMATEX {
                wFormatTag: 1, // PCM
                nChannels: 1,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // The shared-mode engine remixes and resamples between this format and the device mix.
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | AUDCLNT_STREAMFLAGS_NOPERSIST;
            unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 300_000, 0, &format, None)? };
            Ok(Self {
                client,
                started: false,
                _com: com,
            })
        }

        fn start(&mut self) -> R {
            if !self.started {
                check_cancel()?;
                unsafe { self.client.Start()? };
                self.started = true;
            }
            Ok(())
        }

        fn stop(&mut self) -> R {
            if self.started {
                unsafe { self.client.Stop()? };
                self.started = false;
            }
            Ok(())
        }
    }
    impl Drop for Stream {
        fn drop(&mut self) {
            let _ = self.stop();
        }
    }

    /// Capture mono PCM16 at 16 kHz. `mic` is an active endpoint ID, or empty for the default.
    /// Silent packets and idle periods both deliver zero-filled chunks.
    pub fn capture(mic: &str, mut consume: impl FnMut(&[i16]) -> crate::R<bool>) -> crate::R {
        let mut stream = Stream::new(eCapture, mic, MIC_RATE)?;
        let capture: IAudioCaptureClient = unsafe { stream.client.GetService()? };
        let capacity = unsafe { stream.client.GetBufferSize()? };
        let mut packet = Vec::<i16>::new();
        let silence = [0; CHUNK];
        stream.start()?;
        // Allow for device packet jitter before filling a gap with synthetic silence.
        let mut heartbeat = Instant::now() + 2 * IDLE;
        loop {
            check_cancel()?;
            let (mut data, mut frames, mut flags) = (ptr::null_mut(), 0, 0);
            unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
            if frames == 0 {
                // AUDCLNT_S_BUFFER_EMPTY: no buffer was acquired
                let now = Instant::now();
                if now >= heartbeat {
                    heartbeat = now + IDLE;
                    if consume(&silence)? {
                        return Ok(());
                    }
                } else {
                    thread::sleep(POLL.min(heartbeat - now));
                }
                continue;
            }
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if frames > capacity || (!silent && data.is_null()) {
                unsafe { capture.ReleaseBuffer(frames)? };
                return Err("Invalid audio capture packet".into());
            }
            packet.resize(frames as usize, 0);
            if silent {
                packet.fill(0);
            } else {
                // Copy bytes so we don't need to assume alignment of the WASAPI packet.
                unsafe { ptr::copy_nonoverlapping(data, packet.as_mut_ptr().cast(), packet.len() * 2) };
            }
            unsafe { capture.ReleaseBuffer(frames)? };
            for chunk in packet.chunks(CHUNK) {
                check_cancel()?;
                if consume(chunk)? {
                    return Ok(());
                }
            }
            heartbeat = Instant::now() + 2 * IDLE;
        }
    }

    /// Streams mono PCM16 at 24 kHz to the default render endpoint.
    pub struct Player {
        render: IAudioRenderClient,
        stream: Stream,
        capacity: u32,
    }
    impl Player {
        pub fn new() -> R<Self> {
            let stream = Stream::new(eRender, "", PLAY_RATE)?;
            let render = unsafe { stream.client.GetService()? };
            let capacity = unsafe { stream.client.GetBufferSize()? };
            if capacity == 0 {
                return Err("Empty audio render buffer".into());
            }
            Ok(Self {
                render,
                stream,
                capacity,
            })
        }

        fn check_cancel(&mut self) -> R {
            if let Err(error) = check_cancel() {
                let _ = self.stream.stop();
                let _ = unsafe { self.stream.client.Reset() };
                return Err(error);
            }
            Ok(())
        }

        pub fn play(&mut self, mut samples: &[i16]) -> R {
            self.check_cancel()?;
            while !samples.is_empty() {
                self.check_cancel()?;
                let padding = unsafe { self.stream.client.GetCurrentPadding()? };
                let count = samples.len().min(self.capacity.saturating_sub(padding) as usize);
                if count == 0 {
                    thread::sleep(POLL);
                    continue;
                }
                let frames = count as u32;
                unsafe {
                    let dst = self.render.GetBuffer(frames)?;
                    if dst.is_null() {
                        self.render.ReleaseBuffer(0, 0)?;
                        return Err("Null audio render buffer".into());
                    }
                    ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), dst, count * 2);
                    self.render.ReleaseBuffer(frames, 0)?;
                }
                self.stream.start()?; // prime the buffer before starting
                samples = &samples[count..];
            }
            self.check_cancel()
        }

        pub fn drain(&mut self) -> R {
            loop {
                self.check_cancel()?;
                if !self.stream.started || unsafe { self.stream.client.GetCurrentPadding()? } == 0 {
                    return Ok(());
                }
                thread::sleep(POLL);
            }
        }
    }

    const MAX_SECONDS: u32 = 90;
    const MAX_WAV_BYTES: u64 = 128 * 1024 * 1024;
    const MAX_CHANNELS: usize = 8;
    const MAX_FRAME_BYTES: usize = MAX_CHANNELS * 4;

    fn le16(bytes: &[u8]) -> u16 {
        u16::from_le_bytes([bytes[0], bytes[1]])
    }
    fn le32(bytes: &[u8]) -> u32 {
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    struct WavFormat {
        rate: u32,
        stride: usize,
        width: usize,
        float: bool,
    }
    impl WavFormat {
        fn parse(bytes: &[u8]) -> R<Self> {
            if bytes.len() < 16 {
                return Err("Short WAV format".into());
            }
            let mut tag = le16(bytes);
            let channels = le16(&bytes[2..]) as usize;
            let rate = le32(&bytes[4..]);
            let stride = le16(&bytes[12..]) as usize;
            let bits = le16(&bytes[14..]);
            if tag == 0xfffe {
                // Extensible PCM is left-aligned in its container; read using container width.
                if bytes.len() < 40
                    || le16(&bytes[16..]) < 22
                    || !(1..=bits).contains(&le16(&bytes[18..]))
                    || bytes[26..40] != [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]
                {
                    return Err("Invalid extensible WAV format".into());
                }
                tag = le16(&bytes[24..]);
                if tag == 3 && le16(&bytes[18..]) != 32 {
                    return Err("Invalid WAV float width".into());
                }
            }
            let width = usize::from(bits / 8);
            if !matches!((tag, bits), (1, 8 | 16 | 24 | 32) | (3, 32))
                || !(1..=MAX_CHANNELS).contains(&channels)
                || !(8_000..=192_000).contains(&rate)
                || stride != channels * width
                || le32(&bytes[8..]) != rate * stride as u32
            {
                return Err("Unsupported WAV format".into());
            }
            Ok(Self {
                rate,
                stride,
                width,
                float: tag == 3,
            })
        }

        fn mono(&self, frame: &[u8]) -> i64 {
            let mut channels = 0;
            let mut sum = 0;
            for sample in frame.chunks_exact(self.width) {
                let value = match self.width {
                    1 => (i64::from(sample[0]) - 128) << 24,
                    2 => i64::from(le16(sample) as i16) << 16,
                    3 => i64::from(i32::from_le_bytes([0, sample[0], sample[1], sample[2]])),
                    _ if self.float => {
                        let value = f32::from_bits(le32(sample));
                        if value.is_nan() {
                            0
                        } else {
                            (f64::from(value.clamp(-1.0, 1.0)) * 2_147_483_648.0) as i64
                        }
                    }
                    _ => i64::from(le32(sample) as i32),
                };
                sum += value;
                channels += 1;
            }
            sum / channels
        }
    }

    /// Read up to 90 seconds of integer PCM or float32 WAV, downmixed and resampled to 16 kHz.
    pub fn read_wav(path: &Path) -> R<Vec<i16>> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        decode_wav(BufReader::new(file), len)
    }

    fn decode_wav(mut input: impl Read + Seek, len: u64) -> R<Vec<i16>> {
        let mut header = [0; 12];
        input.read_exact(&mut header)?;
        let end = 8 + u64::from(le32(&header[4..]));
        if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || !(12..=len.min(MAX_WAV_BYTES)).contains(&end) {
            return Err("Invalid or oversized WAV container".into());
        }
        let (mut format, mut data) = (None, None);
        let mut pos = 12;
        for _ in 0..4096 {
            if pos == end {
                break;
            }
            let mut chunk = [0; 8];
            if end - pos < 8 {
                return Err("Truncated WAV chunk header".into());
            }
            input.read_exact(&mut chunk)?;
            let size = u64::from(le32(&chunk[4..]));
            let start = pos + 8;
            pos = start + size + (size & 1);
            if pos > end {
                return Err("Truncated WAV chunk".into());
            }
            match &chunk[..4] {
                b"fmt " if format.is_none() => {
                    let mut bytes = [0; 40];
                    let bytes = &mut bytes[..size.min(40) as usize];
                    input.read_exact(bytes)?;
                    format = Some(WavFormat::parse(bytes)?);
                }
                b"data" if data.is_none() => data = Some((start, size)),
                b"fmt " | b"data" => return Err("Duplicate WAV chunk".into()),
                _ => {}
            }
            input.seek(SeekFrom::Start(pos))?;
        }
        if pos != end {
            return Err("Too many WAV chunks".into());
        }
        let format = format.ok_or("Missing WAV format")?;
        let (start, size) = data.ok_or("Missing WAV data")?;
        let stride = format.stride as u64;
        let frames = size / stride;
        if size % stride != 0 || frames > u64::from(format.rate * MAX_SECONDS) {
            return Err("Invalid or oversized WAV data".into());
        }
        input.seek(SeekFrom::Start(start))?;
        let mut result = Vec::with_capacity((frames * u64::from(MIC_RATE)).div_ceil(u64::from(format.rate)) as usize);
        let mut frame = [0; MAX_FRAME_BYTES];
        let frame = &mut frame[..format.stride];
        // Integrate sample intervals with integer weights (a box filter for downsampling).
        // Each input frame spans MIC_RATE ticks; each output sample spans format.rate ticks.
        let (mut filled, mut sum) = (0, 0i64);
        let pcm16 = |sum: i64, ticks| (sum / (i64::from(ticks) * 65536)).clamp(-32768, 32767) as i16;
        for _ in 0..frames {
            input.read_exact(frame)?;
            let sample = format.mono(frame);
            let mut left = MIC_RATE;
            while left != 0 {
                let used = left.min(format.rate - filled);
                sum += sample * i64::from(used);
                left -= used;
                filled += used;
                if filled == format.rate {
                    result.push(pcm16(sum, filled));
                    (filled, sum) = (0, 0);
                }
            }
        }
        if filled != 0 {
            result.push(pcm16(sum, filled));
        }
        Ok(result)
    }

    /// Write mono 24 kHz PCM16 WAV.
    pub fn write_wav(path: &Path, samples: &[i16]) -> R {
        let size = wav_size(samples.len())?;
        let mut output = BufWriter::new(File::create(path)?);
        encode_wav(&mut output, samples, size)?;
        output.flush()?;
        Ok(())
    }

    fn wav_size(samples: usize) -> R<u32> {
        samples
            .checked_mul(2)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n <= u32::MAX - 36)
            .ok_or_else(|| "Too many samples for WAV".into())
    }

    fn encode_wav(mut output: impl Write, samples: &[i16], size: u32) -> R {
        output.write_all(b"RIFF")?;
        output.write_all(&(36 + size).to_le_bytes())?;
        output.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
        output.write_all(&PLAY_RATE.to_le_bytes())?;
        output.write_all(&(PLAY_RATE * 2).to_le_bytes())?;
        output.write_all(b"\x02\0\x10\0data")?;
        output.write_all(&size.to_le_bytes())?;
        for sample in samples {
            output.write_all(&sample.to_le_bytes())?;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Cursor;

        fn decode(bytes: &[u8]) -> R<Vec<i16>> {
            decode_wav(Cursor::new(bytes), bytes.len() as u64)
        }

        #[test]
        fn writes_canonical_wav_and_resamples_24k() -> R {
            let samples = [0, 3000, 6000, -6000, -3000, 0, 42];
            let mut wav = Vec::new();
            encode_wav(&mut wav, &samples, wav_size(samples.len())?)?;
            assert_eq!(
                &wav[..44],
                b"RIFF\x32\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x0e\0\0\0"
            );
            assert_eq!(
                &wav[44..],
                &[0, 0, 0xb8, 0x0b, 0x70, 0x17, 0x90, 0xe8, 0x48, 0xf4, 0, 0, 42, 0]
            );
            assert_eq!(decode(&wav)?, [1000, 5000, -5000, -1000, 42]);
            assert!(decode(&wav[..wav.len() - 1]).is_err());
            assert!(wav_size(usize::MAX).is_err());
            Ok(())
        }

        fn fixture(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
            let align = channels * (bits / 8);
            let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
            for field in [tag, channels] {
                wav.extend(field.to_le_bytes());
            }
            for field in [rate, rate * u32::from(align)] {
                wav.extend(field.to_le_bytes());
            }
            for field in [align, bits] {
                wav.extend(field.to_le_bytes());
            }
            wav.extend(b"JUNK\x01\0\0\0\x77\0data"); // odd ancillary chunk and padding
            wav.extend((data.len() as u32).to_le_bytes());
            wav.extend(data);
            if !data.len().is_multiple_of(2) {
                wav.push(0);
            }
            let size = (wav.len() - 8) as u32;
            wav[4..8].copy_from_slice(&size.to_le_bytes());
            wav
        }

        #[test]
        fn mixes_stereo_and_handles_odd_chunks() -> R {
            let data: Vec<_> = [6000i16, 0, 0, -6000, 6000, 6000]
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect();
            assert_eq!(decode(&fixture(1, 2, 48_000, 16, &data))?, [2000]);
            assert_eq!(
                decode(&fixture(1, 1, 8_000, 8, &[0, 128, 255]))?,
                [-32768, -32768, 0, 0, 32512, 32512]
            );
            Ok(())
        }

        #[test]
        fn handles_float_extensible_and_limits() -> R {
            let floats: Vec<_> = [-1.0f32, 0.5, f32::NAN, 2.0]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect();
            assert_eq!(
                decode(&fixture(3, 1, MIC_RATE, 32, &floats))?,
                [-32768, 16384, 0, 32767]
            );
            let mut extensible = fixture(1, 1, MIC_RATE, 24, &[0, 0, 128]);
            extensible[16..20].copy_from_slice(&40u32.to_le_bytes());
            extensible[20..22].copy_from_slice(&0xfffeu16.to_le_bytes());
            extensible.splice(
                36..36,
                [
                    22, 0, 20, 0, 4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113,
                ],
            );
            let size = (extensible.len() - 8) as u32;
            extensible[4..8].copy_from_slice(&size.to_le_bytes());
            assert_eq!(decode(&extensible)?, [-32768]);
            assert!(decode(&fixture(1, 2, MIC_RATE, 16, &[0; 3])).is_err());
            assert!(decode(&fixture(1, 1, 8_000, 8, &vec![0; (8000 * MAX_SECONDS + 1) as usize])).is_err());
            Ok(())
        }
    }
}
pub mod installer {
    //! Install offline speech assets without executing checkpoint metadata or loading new models.
    use super::{Json, Pins, relative, wide_path};
    use crate::{CANCEL, R, brain, config, root};
    use std::{
        ffi::{OsString, c_void},
        fs::{self, File, OpenOptions},
        io::{self, BufWriter, Read, Write},
        ops::Range,
        os::windows::{
            ffi::OsStringExt,
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::atomic::Ordering::Relaxed,
        time::{SystemTime, UNIX_EPOCH},
    };
    use windows::{
        Win32::{
            Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW},
            System::{SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW},
        },
        core::PCWSTR,
    };

    const SBER: &str = "https://cdn.chatwm.opensmodel.sberdevices.ru";
    const EDGE: &str = "https://huggingface.co/ai-sage/GigaEdge-Models/resolve";
    const WHEEL: &str = "https://files.pythonhosted.org/packages/4a/93/aba75358133b3a941d736816dd392f687e7eab77215a6e429879080b76b6/onnxruntime-1.23.2-cp313-cp313-win_amd64.whl";
    const WHEEL_SIZE: usize = 13_470_276;
    // PyPI release digest. Each installed entry also has a signed registry pin.
    const WHEEL_SHA: &str = "1f9cc0a55349c584f083c1c076e611a7c35d5b867d5d6e6d6c823bf821978088";
    const TTS: &str = "gigaedge-tts";
    const REPARSE: u32 = 0x400;
    const OPEN_REPARSE: u32 = 0x0020_0000;

    struct Profile {
        dir: &'static str,
        checkpoint: &'static str,
        layout: &'static [u8],
        layout_size: usize,
        layout_sha: &'static str,
        files: &'static [&'static str],
    }
    // Layout order is part of the binary format, not the registry's JSON key order.
    const CTC: Profile = Profile {
        dir: "network",
        checkpoint: "/GigaAM/v4_ctc.ckpt",
        layout: include_bytes!("giga/stream.layout"),
        layout_size: 1_075_552,
        layout_sha: "9e1c676006e77fd26ad0efb55bc69153474016de1c0101e17df56117147b3b50",
        files: &[
            "v4_ctc_160ms_raw_ctc.onnx",
            "v4_ctc_160ms_stream_frontend.onnx",
            "v4_ctc_160ms_stream_step.onnx",
            "window.npy",
            "mel.npy",
            "streaming.json",
            "raw.json",
        ],
    };
    const RNNT: Profile = Profile {
        dir: "dictation",
        checkpoint: "/GigaAM/v4_rnnt.ckpt",
        layout: include_bytes!("giga/rnnt.layout"),
        layout_size: 1_085_805,
        layout_sha: "f90717c65b90aacc7e98d25c57c0cd51e6d4215c01187d57b7da3893930b8c41",
        files: &[
            "v4_rnnt_160ms_e2e_decoder.onnx",
            "v4_rnnt_160ms_e2e_joint.onnx",
            "v4_rnnt_160ms_stream_frontend.onnx",
            "v4_rnnt_160ms_stream_step.onnx",
            "window.npy",
            "mel.npy",
            "streaming.json",
            "raw.json",
        ],
    };

    fn check() -> R {
        if CANCEL.load(Relaxed) {
            Err("Cancelled".into())
        } else {
            Ok(())
        }
    }
    fn number(v: &Json) -> R<usize> {
        Ok(usize::try_from(v.as_u64().ok_or("Missing speech size or offset")?)?)
    }
    fn size(pin: &Json) -> R<usize> {
        number(&pin["size"])
    }
    fn digest(bytes: &[u8], n: usize, sha: &str) -> R {
        if bytes.len() != n || config::sha(bytes)? != sha {
            return Err("Speech asset size or SHA-256 mismatch".into());
        }
        Ok(())
    }
    fn get(url: &str, pin: &Json) -> R<Vec<u8>> {
        check()?;
        let (n, sha) = (size(pin)?, pin["sha256"].as_str().ok_or("Missing asset hash")?);
        let bytes = brain::get(url, n)?;
        digest(&bytes, n, sha)?;
        check()?;
        Ok(bytes)
    }

    // Cabinet's Compression API is not projected by the enabled windows crate features.
    #[link(name = "cabinet")]
    unsafe extern "system" {
        fn CreateDecompressor(algorithm: u32, alloc: *const c_void, handle: *mut *mut c_void) -> i32;
        fn Decompress(
            handle: *mut c_void,
            input: *const u8,
            input_len: usize,
            output: *mut u8,
            capacity: usize,
            written: *mut usize,
        ) -> i32;
        fn CloseDecompressor(handle: *mut c_void) -> i32;
    }
    struct Xpress(*mut c_void);
    impl Drop for Xpress {
        fn drop(&mut self) {
            unsafe { CloseDecompressor(self.0) };
        }
    }
    fn unpack(p: &Profile) -> R<Vec<u8>> {
        digest(p.layout, p.layout.len(), p.layout_sha)?;
        let mut raw = std::ptr::null_mut();
        if unsafe { CreateDecompressor(4, std::ptr::null(), &mut raw) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let handle = Xpress(raw);
        let mut out = vec![0; p.layout_size];
        let mut len = 0;
        if unsafe {
            Decompress(
                handle.0,
                p.layout.as_ptr(),
                p.layout.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut len,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if len != out.len() {
            return Err("Invalid XPRESS_HUFF layout size".into());
        }
        Ok(out)
    }

    struct Table<'a>(&'a [u8]);
    impl<'a> Table<'a> {
        fn take(&mut self, n: usize) -> R<&'a [u8]> {
            let (data, rest) = self.0.split_at_checked(n).ok_or("Truncated speech layout")?;
            self.0 = rest;
            Ok(data)
        }
        fn word(&mut self) -> R<usize> {
            Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
        }
        fn literal(&mut self) -> R<&'a [u8]> {
            let n = self.word()?;
            self.take(n)
        }
    }

    struct Transfer {
        input: Range<usize>,
        bytes: usize,
        width: usize,
        scale: f32,
        op: usize,
    }
    impl Transfer {
        fn read(t: &mut Table<'_>, input_size: usize) -> R<Self> {
            let (op, at, count, width, bits) = (t.word()?, t.word()?, t.word()?, t.word()?, t.word()?);
            let scale = f32::from_bits(bits as u32);
            if count == 0 {
                return Err("Empty tensor transfer".into());
            }
            let half = || count.checked_mul(2);
            let floats = || count.checked_mul(4);
            let source = match op {
                0 if width == 0 && bits == 0 => Some(count),
                1 if width == 0 && scale.is_finite() => half(),
                2 if width > 0 && count % width == 0 && scale.is_finite() => half(),
                3 if (1..=5).contains(&width) && count % width == 0 && bits == 0 => (count / width - 1)
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(width * 2)),
                4 if count == 1 && width == 0 && bits == 0 => Some(2),
                5 if width > 0 && count % width == 0 && scale == 1.0 => floats(),
                _ => return Err("Invalid speech tensor transfer".into()),
            };
            let end = source
                .and_then(|n| at.checked_add(n))
                .filter(|&n| n <= input_size)
                .ok_or("Speech transfer exceeds checkpoint")?;
            let bytes = if op == 0 {
                count
            } else {
                floats().ok_or("Oversized speech tensor")?
            };
            Ok(Self {
                input: at..end,
                bytes,
                width,
                scale,
                op,
            })
        }

        fn write(&self, source: &[u8], scratch: &mut Vec<u8>, out: &mut impl Write) -> R {
            let input = source.get(self.input.clone()).ok_or("Truncated checkpoint")?;
            if self.op == 0 {
                return Ok(out.write_all(input)?);
            }
            scratch.clear();
            match self.op {
                1 => {
                    for x in input.as_chunks::<2>().0 {
                        scratch.extend_from_slice(&(half(x) * self.scale).to_le_bytes());
                    }
                }
                2 | 5 => {
                    let stride = if self.op == 2 { 2 } else { 4 };
                    let rows = self.bytes / 4 / self.width;
                    scratch.resize(self.bytes, 0);
                    // Transpose in column tiles to avoid a full strided read per column.
                    for start in (0..self.width).step_by(16) {
                        for (r, row) in input.chunks_exact(self.width * stride).enumerate() {
                            for col in start..(start + 16).min(self.width) {
                                let x = &row[col * stride..][..stride];
                                let dst = &mut scratch[(col * rows + r) * 4..][..4];
                                if stride == 2 {
                                    dst.copy_from_slice(&(half(x) * self.scale).to_le_bytes());
                                } else {
                                    dst.copy_from_slice(x);
                                }
                            }
                        }
                    }
                }
                3 => {
                    for row in input.chunks(10) {
                        for x in row[..self.width * 2].as_chunks::<2>().0 {
                            scratch.extend_from_slice(&half(x).to_le_bytes());
                        }
                    }
                }
                4 => {
                    let x = half(input);
                    scratch.extend_from_slice(&(x * x).to_le_bytes());
                }
                _ => unreachable!("validated transfer"),
            }
            Ok(out.write_all(scratch)?)
        }
    }

    fn half(bytes: &[u8]) -> f32 {
        let h = u32::from(u16::from_le_bytes(bytes.try_into().unwrap()));
        let sign = (h & 0x8000) << 16;
        let (exp, frac) = ((h >> 10) & 31, h & 1023);
        if exp == 0 {
            let mag = (frac as f32) * (1.0 / 16_777_216.0);
            f32::from_bits(mag.to_bits() | sign)
        } else {
            f32::from_bits(sign | ((if exp == 31 { 255 } else { exp + 112 }) << 23) | (frac << 13))
        }
    }

    type Rows<'a> = (Vec<(&'a [u8], Transfer)>, &'a [u8]);
    fn transfers<'a>(t: &mut Table<'a>, input: usize, output: usize) -> R<Rows<'a>> {
        let count = t.word()?;
        if count > t.0.len() / 24 {
            return Err("Invalid speech transfer count".into());
        }
        let mut left = output;
        let mut rows = Vec::with_capacity(count);
        for _ in 0..count {
            let literal = t.literal()?;
            let transfer = Transfer::read(t, input)?;
            left = left
                .checked_sub(literal.len())
                .and_then(|n| n.checked_sub(transfer.bytes))
                .ok_or("Speech layout exceeds signed output size")?;
            rows.push((literal, transfer));
        }
        let tail = t.literal()?;
        if tail.len() != left {
            return Err("Speech layout differs from signed output size".into());
        }
        Ok((rows, tail))
    }

    fn mkdir(pins: &mut Pins, path: &Path) -> R {
        if !path.try_exists()? {
            mkdir(pins, path.parent().ok_or("Missing speech directory root")?)?;
            match fs::create_dir(path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => (),
            }
        }
        pins.directory(path)
    }
    fn create(pins: &mut Pins, base: &Path, name: &str) -> R<File> {
        if !relative(name) {
            return Err("Invalid installer path".into());
        }
        let path = base.join(name);
        mkdir(pins, path.parent().ok_or("Missing installer directory")?)?;
        Ok(OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(OPEN_REPARSE)
            .open(path)?)
    }
    fn put(pins: &mut Pins, base: &Path, name: &str, bytes: &[u8]) -> R {
        let mut f = create(pins, base, name)?;
        f.write_all(bytes)?;
        Ok(f.sync_all()?)
    }
    fn require_files(base: &Path, pins: &Json, optional: Option<&str>) -> R {
        let mut held = Pins::default();
        for (name, pin) in pins.as_object().ok_or("Missing signed speech files")? {
            check()?;
            if optional == Some(name)
                && fs::symlink_metadata(base.join(name)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                continue;
            }
            held.file(base, name, pin)?;
        }
        Ok(())
    }

    fn materialize(held: &mut Pins, base: &Path, p: &Profile, source: &Json, files: &Json) -> R {
        if source["path"] != p.checkpoint {
            return Err("Unexpected GigaAM checkpoint path".into());
        }
        let layout = unpack(p)?;
        let mut table = Table(&layout);
        let checkpoint = get(&format!("{SBER}{}", p.checkpoint), source)?;
        let mut scratch = Vec::new();
        for file in p.files {
            let name = format!("{}/{file}", p.dir);
            let pin = &files[if p.dir == "network" { &name } else { *file }];
            let (rows, tail) = transfers(&mut table, checkpoint.len(), size(pin)?)?;
            let mut out = BufWriter::with_capacity(64 * 1024, create(held, base, &name)?);
            for (literal, transfer) in rows {
                check()?;
                out.write_all(literal)?;
                transfer.write(&checkpoint, &mut scratch, &mut out)?;
            }
            out.write_all(tail)?;
            out.flush()?;
            out.get_ref().sync_all()?;
            drop(out);
            held.file(base, &name, pin)?;
        }
        if !table.0.is_empty() {
            return Err("Trailing speech layout data".into());
        }
        if p.dir == "network" {
            let mut e2e = Vec::new();
            for pair in source["e2e_ranges"].as_array().ok_or("Missing CTC head ranges")? {
                let at = number(&pair[0])?;
                let n = number(&pair[1])?;
                let end = at.checked_add(n).ok_or("Invalid CTC head range")?;
                e2e.extend_from_slice(checkpoint.get(at..end).ok_or("Invalid CTC head range")?);
            }
            let name = "network/e2e.f32";
            put(held, base, name, &e2e)?;
            held.file(base, name, &files[name])?;
        }
        Ok(())
    }

    fn system_dir() -> R<PathBuf> {
        let mut sys = [0; 32768];
        let n = unsafe { GetSystemDirectoryW(Some(&mut sys)) } as usize;
        if n == 0 || n >= sys.len() {
            return Err("Cannot locate system tar.exe".into());
        }
        Ok(PathBuf::from(OsString::from_wide(&sys[..n])))
    }
    fn wheel_member(system: &Path, wheel: &Path, member: &str, n: usize) -> R<Vec<u8>> {
        if !relative(member) {
            return Err("Invalid runtime member".into());
        }
        // Only the verified wheel reaches system bsdtar. Read named members to
        // stdout, never extract paths, attributes or links from the archive.
        let mut tar = Command::new(system.join("tar.exe"))
            .current_dir(system)
            .env_clear()
            .creation_flags(CREATE_NO_WINDOW.0)
            .arg("-xOf")
            .arg(wheel)
            .arg("--")
            .arg(member)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut bytes = Vec::new();
        let read = tar.stdout.take().unwrap().take(n as u64 + 1).read_to_end(&mut bytes);
        if read.is_err() || bytes.len() > n {
            let _ = tar.kill();
        }
        let status = tar.wait()?;
        read?;
        if !status.success() || bytes.len() != n {
            return Err("Invalid ONNX Runtime wheel member".into());
        }
        Ok(bytes)
    }
    fn runtime(held: &mut Pins, stage: &Path, base: &Path, files: &Json) -> R {
        let archive = "runtime.whl";
        let pin = serde_json::json!({"size": WHEEL_SIZE, "sha256": WHEEL_SHA});
        put(held, stage, archive, &get(WHEEL, &pin)?)?;
        let (wheel, _) = held.file(stage, archive, &pin)?;
        let system = system_dir()?;
        for (name, pin) in files.as_object().ok_or("Missing signed runtime files")? {
            let Some(member) = name.strip_prefix("runtime/") else {
                continue;
            };
            check()?;
            let n = size(pin)?;
            let bytes = wheel_member(&system, &wheel, member, n)?;
            put(held, base, name, &bytes)?;
            held.file(base, name, pin)?;
        }
        Ok(())
    }

    fn asr(stage: &Path, registry: &Json) -> R {
        let base = stage.join("asr");
        let mut held = Pins::default();
        mkdir(&mut held, &base)?;
        let files = &registry["files"];
        let dictation = &registry["profiles"]["dictation"];
        materialize(&mut held, &base, &CTC, &registry["source"], files)?;
        materialize(&mut held, &base, &RNNT, &dictation["source"], &dictation["files"])?;
        runtime(&mut held, stage, &base, files)?;
        put(
            &mut held,
            &base,
            "GigaAM-LICENSE",
            include_bytes!("giga/GigaAM-LICENSE"),
        )?;
        held.file(&base, "GigaAM-LICENSE", &files["GigaAM-LICENSE"])?;
        put(&mut held, &base, "manifest.json", include_bytes!("giga/models.json"))
    }
    fn verify_asr(base: &Path, registry: &Json) -> R {
        require_files(base, &registry["files"], Some("network/e2e.f32"))?;
        require_files(
            &base.join("dictation"),
            &registry["profiles"]["dictation"]["files"],
            None,
        )
    }
    fn edge(stage: &Path, registry: &Json) -> R {
        let rev = registry["checkpoint"]
            .as_str()
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("Missing pinned GigaEdge revision")?;
        let base = stage.join(TTS);
        let mut held = Pins::default();
        for section in ["tts", "eou"] {
            let files = registry[section]["files"]
                .as_object()
                .ok_or("Missing signed GigaEdge files")?;
            for (name, pin) in files {
                if !relative(name) {
                    return Err("Invalid GigaEdge asset path".into());
                }
                let remote = if name == "LICENSE.txt" && section == "tts" {
                    name.clone()
                } else {
                    format!("{section}/{name}")
                };
                let local = if section == "tts" { name } else { &remote };
                put(&mut held, &base, local, &get(&format!("{EDGE}/{rev}/{remote}"), pin)?)?;
            }
        }
        verify_edge(&base, registry)
    }
    fn verify_edge(base: &Path, registry: &Json) -> R {
        require_files(base, &registry["tts"]["files"], None)?;
        require_files(&base.join("eou"), &registry["eou"]["files"], None)
    }

    struct Stage(PathBuf);
    impl Drop for Stage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn move_dir(from: &Path, to: &Path) -> R {
        unsafe {
            MoveFileExW(
                PCWSTR(wide_path(from).as_ptr()),
                PCWSTR(wide_path(to).as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )?
        }
        Ok(())
    }
    fn publish(stage: &Path, models: &Path, asr_name: Option<&str>, install_edge: bool, id: &str) -> R {
        let (staged_edge, edge) = (stage.join(TTS), models.join(TTS));
        let backup = models.join(format!("{TTS}.previous-{id}"));
        // Windows cannot replace a nonempty directory by rename. Keep the old
        // generation as a backup and restore it if publication fails.
        let mut had_edge = false;
        if install_edge {
            match fs::symlink_metadata(&edge) {
                Ok(m) if m.is_dir() && m.file_attributes() & REPARSE == 0 => {
                    move_dir(&edge, &backup)?;
                    had_edge = true;
                }
                Ok(_) => return Err("Unsafe GigaEdge destination".into()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
            if let Err(e) = move_dir(&staged_edge, &edge) {
                if had_edge {
                    move_dir(&backup, &edge)?;
                }
                return Err(e);
            }
        }
        // ASR is made discoverable last. Never overwrite an existing ASR pack.
        if let Some(name) = asr_name
            && let Err(e) = move_dir(&stage.join("asr"), &models.join(name))
        {
            if install_edge {
                move_dir(&edge, &staged_edge)?;
                if had_edge {
                    move_dir(&backup, &edge)?;
                }
            }
            return Err(e);
        }
        Ok(())
    }

    pub fn download() -> R {
        check()?;
        let (registry, _) = config::registries()?;
        let models = std::path::absolute(root().join("Models"))?;
        let mut anchor = Pins::default();
        mkdir(&mut anchor, &models)?;
        // Serialize GUI and CLI installs. Sharing is denied until this handle closes.
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(OPEN_REPARSE)
            .open(models.join(".speech-install.lock"))?;
        let meta = lock.metadata()?;
        if !meta.is_file() || meta.file_attributes() & REPARSE != 0 {
            return Err("Unsafe speech install lock".into());
        }
        let needs_asr = !crate::pack().is_ok_and(|p| verify_asr(&p, &registry).is_ok());
        let needs_edge = verify_edge(&models.join(TTS), &registry["gigaedge"]).is_err();
        check()?;
        if !needs_asr && !needs_edge {
            return Ok(());
        }

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let id = format!("{nanos}-{}", std::process::id());
        let path = models.join(format!(".speech-stage-{id}"));
        fs::create_dir(&path)?;
        let stage = Stage(path);
        let mut held = Pins::default();
        held.directory(&stage.0)?;
        if needs_asr {
            asr(&stage.0, &registry)?;
        }
        if needs_edge {
            edge(&stage.0, &registry["gigaedge"])?;
        }
        check()?;
        let revision = registry["revision"]
            .as_u64()
            .ok_or("Missing speech registry revision")?;
        let name = format!("gigaam-v4-r{revision}-{id}");
        publish(&stage.0, &models, needs_asr.then_some(&name), needs_edge, &id)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn embedded_layouts_match_signed_file_sizes() -> R {
            let (m, _) = config::registries()?;
            let d = &m["profiles"]["dictation"];
            for (p, source, files) in [(&CTC, &m["source"], &m["files"]), (&RNNT, &d["source"], &d["files"])] {
                assert_eq!(source["path"], p.checkpoint);
                let layout = unpack(p)?;
                let mut t = Table(&layout);
                for file in p.files {
                    let key = if p.dir == "network" {
                        format!("network/{file}")
                    } else {
                        file.to_string()
                    };
                    transfers(&mut t, size(source)?, size(&files[key])?)?;
                }
                assert!(t.0.is_empty());
            }
            let mut bad = CTC;
            bad.layout_sha = RNNT.layout_sha;
            assert!(unpack(&bad).is_err());
            Ok(())
        }

        fn run(words: [u32; 5], source: &[u8]) -> R<Vec<u8>> {
            let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            let mut out = Vec::new();
            Transfer::read(&mut Table(&bytes), source.len())?.write(source, &mut Vec::new(), &mut out)?;
            Ok(out)
        }

        #[test]
        fn tensor_ops_and_bounds() -> R {
            let f16s = [0x3c00_u16, 0x4000, 0x4200, 0x4400, 0x4500, 0x4600, 0x4700, 0x4800];
            let src: Vec<_> = f16s.into_iter().flat_map(u16::to_le_bytes).collect();
            let f32s = |s: &[f32]| s.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
            assert_eq!(run([0, 1, 3, 0, 0], &src)?, src[1..4]);
            assert_eq!(run([1, 0, 3, 0, 0.5_f32.to_bits()], &src)?, f32s(&[0.5, 1.0, 1.5]));
            assert_eq!(
                run([2, 0, 6, 3, 1.0_f32.to_bits()], &src)?,
                f32s(&[1., 4., 2., 5., 3., 6.])
            );
            assert_eq!(run([3, 0, 6, 3, 0], &src)?, f32s(&[1., 2., 3., 6., 7., 8.]));
            assert_eq!(run([3, 6, 1, 1, 0], &src)?, f32s(&[4.]));
            assert_eq!(run([4, 0, 1, 0, 0], &[0xf6, 0x01])?, [0x00, 0x19, 0x76, 0x30]);
            assert_eq!(
                run([5, 0, 6, 2, 1.0_f32.to_bits()], &f32s(&[1., 2., 3., 4., 5., 6.]))?,
                f32s(&[1., 3., 5., 2., 4., 6.])
            );
            assert_eq!(half(&1_u16.to_le_bytes()).to_bits(), 0x33800000);
            assert_eq!(half(&0x8000_u16.to_le_bytes()).to_bits(), (-0.0_f32).to_bits());
            assert_eq!(half(&0x7c00_u16.to_le_bytes()), f32::INFINITY);
            for words in [
                [6, 0, 1, 0, 0],
                [2, 0, 3, 2, 0],
                [3, 0, 6, 4, 0],
                [3, 2, 6, 3, 0],
                [0, u32::MAX, 1, 0, 0],
            ] {
                assert!(run(words, &src).is_err());
            }
            assert!(transfers(&mut Table(&[0; 7]), 0, 0).is_err());
            assert!(transfers(&mut Table(&[0; 8]), 0, 1).is_err());
            Ok(())
        }

        fn temp(tag: &str) -> R<Stage> {
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let dir = std::env::temp_dir().join(format!("windive-{tag}-{}-{now}", std::process::id()));
            fs::create_dir(&dir)?;
            Ok(Stage(dir))
        }

        #[test]
        fn wheel_reads_named_deflated_member_only() -> R {
            let stage = temp("wheel test")?;
            let wheel = stage.0.join("test-wheel.whl");
            let bytes = data_encoding::HEXLOWER.decode(
                concat!(
                    "504b030414000000080000002100c24124350500000003000000130000006f6e6e7872756e74696d",
                    "652f4c4943454e53454b4c4a0600504b0102140014000000080000002100c2412435050000000300",
                    "00001300000000000000000000008001000000006f6e6e7872756e74696d652f4c4943454e534550",
                    "4b0506000000000100010041000000360000000000"
                )
                .as_bytes(),
            )?;
            fs::write(&wheel, bytes)?;
            let mut held = Pins::default();
            let fd = fs::read(&wheel)?;
            let pin = serde_json::json!({"size": fd.len(), "sha256": config::sha(&fd)?});
            held.file(&stage.0, "test-wheel.whl", &pin)?;
            let sys = system_dir()?;
            assert_eq!(wheel_member(&sys, &wheel, "onnxruntime/LICENSE", 3)?, b"abc");
            assert!(wheel_member(&sys, &wheel, "onnxruntime/LICENSE", 2).is_err());
            assert!(wheel_member(&sys, &wheel, "onnxruntime/LICENSE", 4).is_err());
            assert!(wheel_member(&sys, &wheel, "../LICENSE", 3).is_err());
            assert!(wheel_member(&sys, &wheel, "onnxruntime/MISSING", 0).is_err());
            Ok(())
        }

        #[test]
        fn signed_file_check_rejects_tampering_but_allows_absent_optional_head() -> R {
            let stage = temp("pins")?;
            let pin = serde_json::json!({"size": 3, "sha256": config::sha(b"abc")?});
            let files = serde_json::json!({"required": pin, "optional": pin});
            fs::write(stage.0.join("required"), b"abc")?;
            require_files(&stage.0, &files, Some("optional"))?;
            assert!(require_files(&stage.0, &files, None).is_err());
            fs::write(stage.0.join("optional"), b"abd")?;
            assert!(require_files(&stage.0, &files, Some("optional")).is_err());
            Ok(())
        }

        #[test]
        fn publish_does_not_clobber_and_restores_old_edge_on_failure() -> R {
            let models = temp("models")?;
            let stage = models.0.join(".speech-stage-test");
            let old_edge = models.0.join(TTS);
            let new_edge = stage.join(TTS);
            let name = "gigaam-v4-test";
            for path in [&old_edge, &new_edge, &stage.join("asr"), &models.0.join(name)] {
                fs::create_dir_all(path)?;
            }
            let mut anchor = Pins::default();
            anchor.directory(&stage)?;
            fs::write(old_edge.join("old"), b"old")?;
            fs::write(new_edge.join("new"), b"new")?;
            assert!(publish(&stage, &models.0, Some(name), true, "test").is_err());
            assert!(old_edge.join("old").is_file());
            assert!(new_edge.join("new").is_file());
            assert!(stage.join("asr").is_dir());
            fs::remove_dir(models.0.join(name))?;
            publish(&stage, &models.0, Some(name), true, "test")?;
            assert!(old_edge.join("new").is_file());
            assert!(models.0.join(name).is_dir());
            assert!(!stage.join("asr").exists());
            Ok(())
        }
    }
}
use crate::{CANCEL, R};
use serde_json::Value as Json;
use std::{
    collections::HashSet,
    ffi::{CStr, CString, c_char, c_void},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    slice,
    sync::atomic::Ordering::Relaxed,
};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        Security::Cryptography::{
            BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
            BCryptHashData,
        },
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    core::PCWSTR,
};

fn manifest() -> R<Json> {
    Ok(crate::config::registries()?.0)
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn relative(name: &str) -> bool {
    name.split('/').all(|s| {
        !s.is_empty() && !s.ends_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    })
}

struct Hash(BCRYPT_HASH_HANDLE);
impl Drop for Hash {
    fn drop(&mut self) {
        let _ = unsafe { BCryptDestroyHash(self.0) };
    }
}

#[derive(Default)]
struct Pins {
    dirs: HashSet<PathBuf>,
    held: Vec<File>,
}
impl Pins {
    fn directory(&mut self, path: &Path) -> R {
        let parents: Vec<_> = path.ancestors().collect();
        for dir in parents.into_iter().rev() {
            if self.dirs.contains(dir) {
                continue;
            }
            let file = OpenOptions::new()
                .access_mode(0)
                .share_mode(3)
                .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                .open(dir)?;
            let meta = file.metadata()?;
            if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
                return Err("Invalid speech directory".into());
            }
            self.held.push(file); // no FILE_SHARE_DELETE: keep the verified path stable
            self.dirs.insert(dir.to_owned());
        }
        Ok(())
    }
    fn file(&mut self, base: &Path, name: &str, pin: &Json) -> R<(PathBuf, &mut File)> {
        if !relative(name) {
            return Err("Invalid speech file name".into());
        }
        let expected = pin["sha256"].as_str().ok_or("Missing speech file hash")?;
        let path = base.join(name);
        self.directory(path.parent().ok_or("Missing speech directory")?)?;
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(0x0820_0000) // SEQUENTIAL_SCAN | OPEN_REPARSE_POINT
            .open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & 0x400 != 0 || Some(meta.len()) != pin["size"].as_u64() {
            return Err(format!("Invalid speech file: {name}").into());
        }
        // Stream the hash: an encoder graph is nearly 1 GB. Keep the same handle
        // open without write/delete sharing throughout inference (SDK reopens by path).
        let mut hash = BCRYPT_HASH_HANDLE::default();
        unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, None, None, 0).ok()? };
        let hash = Hash(hash);
        let mut buf = vec![0; 1024 * 1024];
        loop {
            let count = file.read(&mut buf)?;
            if count == 0 {
                break;
            }
            unsafe { BCryptHashData(hash.0, &buf[..count], 0).ok()? };
        }
        let mut digest = [0u8; 32];
        unsafe { BCryptFinishHash(hash.0, &mut digest, 0).ok()? };
        if data_encoding::HEXLOWER.encode(&digest) != expected {
            return Err(format!("Speech file hash mismatch: {name}").into());
        }
        file.seek(SeekFrom::Start(0))?;
        self.held.push(file);
        Ok((path, self.held.last_mut().unwrap()))
    }
    fn read(&mut self, base: &Path, name: &str, pins: &Json) -> R<Vec<u8>> {
        let (_, file) = self.file(base, name, &pins[name])?;
        let mut bytes = Vec::new();
        file.take(128 * 1024).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != file.metadata()?.len() {
            return Err("Speech metadata exceeds size limit".into());
        }
        Ok(bytes)
    }
}

type P = *mut c_void;
type Str = *const c_char;
#[derive(Clone, Copy)]
struct Api(*const *const c_void);
// OrtApi v20 pointer table, indexed according to the vendored onnxruntime_c_api.h.
macro_rules! ort_slots {
    ($($slot:literal $name:ident ($($arg:ident: $ty:ty),*) ;)*) => { impl Api {
        $(#[allow(clippy::too_many_arguments, reason="OrtApi C ABI")] fn $name(self, $($arg: $ty),*) -> R {
            let call: unsafe extern "system" fn($($ty),*) -> P = unsafe { std::mem::transmute(*self.0.add($slot)) };
            let status = unsafe { call($($arg),*) };
            if status.is_null() { return Ok(()); }
            self.release(93, status);
            Err(concat!("ONNX Runtime: ", stringify!($name)).into())
        })*
    } };
}
ort_slots! {
    3 create_env(level:i32, id:Str, out:&mut P);
    6 disable_telemetry(env:P);
    7 create_session(env:P, path:*const u16, opts:P, out:&mut P);
    9 run(session:P, opts:P, inputs:*const Str, values:*const P, n:usize, outputs:*const Str, m:usize, out:*mut P);
    10 options(out:&mut P);
    23 optimization(opts:P, level:i32);
    24 intra_threads(opts:P, n:i32);
    25 inter_threads(opts:P, n:i32);
    30 input_count(session:P, n:&mut usize);
    31 output_count(session:P, n:&mut usize);
    36 input_name(session:P, n:usize, alloc:P, out:&mut P);
    37 output_name(session:P, n:usize, alloc:P, out:&mut P);
    48 create_tensor(alloc:P, shape:*const i64, rank:usize, element:i32, out:&mut P);
    51 tensor_data(value:P, out:&mut P);
    60 element_type(info:P, out:&mut i32);
    61 rank(info:P, out:&mut usize);
    62 dimensions(info:P, out:*mut i64, n:usize);
    65 tensor_info(tensor:P, out:&mut P);
    76 allocator_free(alloc:P, data:P);
    78 allocator(out:&mut P);
    130 session_config(opts:P, name:Str, value:Str);
}
impl Api {
    fn release(self, slot: usize, p: P) {
        let release: unsafe extern "system" fn(P) = unsafe { std::mem::transmute(*self.0.add(slot)) };
        unsafe { release(p) };
    }
    fn own(self, slot: usize, p: P) -> R<Owned> {
        Ok(Owned {
            api: self,
            slot,
            ptr: NonNull::new(p).ok_or("Null ONNX Runtime handle")?,
        })
    }
}
struct Owned {
    api: Api,
    slot: usize,
    ptr: NonNull<c_void>,
}
impl Owned {
    fn raw(&self) -> P {
        self.ptr.as_ptr()
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        self.api.release(self.slot, self.raw());
    }
}

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}
struct Ort {
    api: Api,
    env: Owned,
    alloc: P,
    _dll: Library,
    _pins: Pins,
}
impl Ort {
    fn new(pack: &Path, pins: &Json) -> R<Self> {
        const DLL: &str = "runtime/onnxruntime/capi/onnxruntime.dll";
        const SHARED: &str = "runtime/onnxruntime/capi/onnxruntime_providers_shared.dll";
        let mut held = Pins::default();
        held.file(pack, SHARED, &pins[SHARED])?;
        let (path, _) = held.file(pack, DLL, &pins[DLL])?;
        let name = wide_path(&path);
        let dll = Library(unsafe { LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32)? });
        #[repr(C)]
        struct Base {
            get_api: unsafe extern "system" fn(u32) -> *const *const c_void,
            _version_string: unsafe extern "system" fn() -> Str,
        }
        let symbol = unsafe { GetProcAddress(dll.0, windows::core::PCSTR(c"OrtGetApiBase".as_ptr().cast())) }
            .ok_or("Missing ONNX Runtime entry point")?;
        let base: unsafe extern "system" fn() -> *const Base = unsafe { std::mem::transmute(symbol) };
        let base = unsafe { base().as_ref() }.ok_or("Missing ONNX Runtime API base")?;
        let api = Api(unsafe { (base.get_api)(20) });
        if api.0.is_null() {
            return Err("Missing ONNX Runtime API v20".into());
        }
        let mut env = ptr::null_mut();
        api.create_env(4, c"WinDive".as_ptr(), &mut env)?;
        let env = api.own(92, env)?;
        api.disable_telemetry(env.raw())?;
        let mut alloc = ptr::null_mut();
        api.allocator(&mut alloc)?;
        if alloc.is_null() {
            return Err("Missing ONNX Runtime allocator".into());
        }
        Ok(Self {
            api,
            env,
            alloc,
            _dll: dll,
            _pins: held,
        })
    }
}

struct Session {
    handle: Owned,
    ins: Vec<CString>,
    outs: Vec<CString>,
}
impl Session {
    fn new(rt: &Ort, path: &Path, n: usize, m: usize) -> R<Self> {
        let api = rt.api;
        let mut p = ptr::null_mut();
        api.options(&mut p)?;
        let opts = api.own(100, p)?;
        api.optimization(opts.raw(), 1)?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) as i32;
        api.intra_threads(opts.raw(), threads)?;
        api.inter_threads(opts.raw(), 1)?;
        api.session_config(opts.raw(), c"session.intra_op.allow_spinning".as_ptr(), c"0".as_ptr())?;
        let path = wide_path(path);
        p = ptr::null_mut();
        api.create_session(rt.env.raw(), path.as_ptr(), opts.raw(), &mut p)?;
        let handle = api.own(95, p)?;
        let names = |input, expected| -> R<Vec<CString>> {
            let mut count = 0;
            if input {
                api.input_count(p, &mut count)?
            } else {
                api.output_count(p, &mut count)?
            }
            if count != expected {
                return Err("Unexpected speech graph signature".into());
            }
            (0..count)
                .map(|i| {
                    let mut name = ptr::null_mut();
                    if input {
                        api.input_name(p, i, rt.alloc, &mut name)?
                    } else {
                        api.output_name(p, i, rt.alloc, &mut name)?
                    }
                    if name.is_null() {
                        return Err("Unnamed speech graph tensor".into());
                    }
                    let value = unsafe { CStr::from_ptr(name.cast()) }.to_owned();
                    api.allocator_free(rt.alloc, name)?;
                    Ok(value)
                })
                .collect()
        };
        Ok(Self {
            handle,
            ins: names(true, n)?,
            outs: names(false, m)?,
        })
    }
    fn run<'a>(&self, inputs: impl IntoIterator<Item = &'a Owned>) -> R<Vec<Owned>> {
        let api = self.handle.api;
        let inputs: Vec<_> = inputs.into_iter().map(Owned::raw).collect();
        if inputs.len() != self.ins.len() {
            return Err("Incorrect speech graph input count".into());
        }
        let ins: Vec<_> = self.ins.iter().map(|s| s.as_ptr()).collect();
        let outs: Vec<_> = self.outs.iter().map(|s| s.as_ptr()).collect();
        let mut raw = vec![ptr::null_mut(); outs.len()];
        let status = api.run(
            self.handle.raw(),
            ptr::null_mut(),
            ins.as_ptr(),
            inputs.as_ptr(),
            inputs.len(),
            outs.as_ptr(),
            outs.len(),
            raw.as_mut_ptr(),
        );
        let owned: Vec<_> = raw.into_iter().map(|p| api.own(96, p)).collect();
        status?; // release any partially produced values if Run failed
        owned.into_iter().collect()
    }
}

trait Elem: Copy + Default {
    const TYPE: i32;
}
impl Elem for f32 {
    const TYPE: i32 = 1;
}
impl Elem for i64 {
    const TYPE: i32 = 7;
}
fn elements(shape: &[i64]) -> R<usize> {
    shape.iter().try_fold(1_usize, |n, &d| {
        if !(0..=20_000_000).contains(&d) {
            return Err("Invalid speech tensor dimension".into());
        }
        n.checked_mul(d as usize)
            .filter(|&n| n <= 20_000_000)
            .ok_or_else(|| "Speech tensor exceeds size limit".into())
    })
}
fn tensor<T: Elem>(rt: &Ort, shape: &[i64], data: &[T]) -> R<Owned> {
    if elements(shape)? != data.len() {
        return Err("Incorrect speech tensor shape".into());
    }
    let mut p = ptr::null_mut();
    rt.api
        .create_tensor(rt.alloc, shape.as_ptr(), shape.len(), T::TYPE, &mut p)?;
    let value = rt.api.own(96, p)?;
    if !data.is_empty() {
        let mut dst = ptr::null_mut();
        rt.api.tensor_data(value.raw(), &mut dst)?;
        if dst.is_null() {
            return Err("Missing speech tensor data".into());
        }
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), dst.cast(), data.len()) };
    }
    Ok(value)
}
impl Owned {
    fn read<T: Elem>(&self) -> R<(Vec<i64>, &[T])> {
        let mut p = ptr::null_mut();
        self.api.tensor_info(self.raw(), &mut p)?;
        let info = self.api.own(99, p)?;
        let (mut rank, mut ty) = (0, 0);
        self.api.rank(info.raw(), &mut rank)?;
        self.api.element_type(info.raw(), &mut ty)?;
        if rank > 8 || ty != T::TYPE {
            return Err("Unexpected speech tensor format".into());
        }
        let mut shape = vec![0; rank];
        self.api.dimensions(info.raw(), shape.as_mut_ptr(), rank)?;
        let n = elements(&shape)?;
        if n == 0 {
            return Ok((shape, &[]));
        }
        self.api.tensor_data(self.raw(), &mut p)?;
        if p.is_null() {
            return Err("Missing speech tensor output".into());
        }
        Ok((shape, unsafe { slice::from_raw_parts(p.cast(), n) }))
    }
    fn scalar<T: Elem>(&self) -> R<T> {
        let (_, data) = self.read::<T>()?;
        match data {
            [v] => Ok(*v),
            _ => Err("Expected scalar speech output".into()),
        }
    }
}

const HOP: usize = 160;
const FRAME: usize = 2 * HOP;
const MELS: usize = 64;
const ENCODER: usize = 768;
const PREDICTOR: usize = 320;

fn npy(bytes: &[u8], shape: &str, n: usize) -> R<Vec<f32>> {
    if !bytes.starts_with(b"\x93NUMPY\x01\x00") || bytes.len() < 10 {
        return Err("Invalid NumPy feature table".into());
    }
    let start = 10 + u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    let header = std::str::from_utf8(bytes.get(10..start).ok_or("Truncated NumPy header")?)?;
    if !header.contains("'descr': '<f4'")
        || !header.contains("'fortran_order': False")
        || !header.contains(shape)
        || bytes.len() - start != n * 4
    {
        return Err("Unexpected NumPy feature table format".into());
    }
    let values: Vec<_> = bytes[start..]
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect();
    if !values.iter().all(|v| v.is_finite()) {
        return Err("Non-finite feature table".into());
    }
    Ok(values)
}

type Complex = (f32, f32);
fn mul((a, b): Complex, (c, d): Complex) -> Complex {
    (a * c - b * d, a * d + b * c)
}
struct Mel {
    roots: Vec<Complex>,
    window: Vec<f32>,
    weights: Vec<f32>,
    power: bool,
}
impl Mel {
    fn new(n: usize, window: Vec<f32>, weights: Vec<f32>, power: bool) -> Self {
        let roots = (0..n)
            .map(|j| {
                let angle = -std::f64::consts::TAU * j as f64 / n as f64;
                (angle.cos() as f32, angle.sin() as f32)
            })
            .collect();
        Self {
            roots,
            window,
            weights,
            power,
        }
    }
    fn eou() -> Self {
        let window = (0..FRAME)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (FRAME - 1) as f32).cos())
            .collect();
        let mel = |hz: f32| 2595.0 * (1.0 + hz / 700.0).log10();
        let spacing = mel(8000.0) / (MELS + 1) as f32;
        let weights = (0..=256)
            .flat_map(|k| {
                let x = mel(k as f32 * 16000.0 / 512.0) / spacing;
                (1..=MELS).map(move |i| (1.0 - (x - i as f32).abs()).max(0.0))
            })
            .collect();
        Self::new(512, window, weights, false)
    }
    fn frame(&self, pcm: &[f32]) -> [f32; MELS] {
        let n = self.roots.len();
        // 320 = 5 * 64 for GigaAM; EOU uses a zero-padded radix-2 transform.
        let size = 1_usize << n.trailing_zeros();
        let lanes = n / size;
        let mut buf = [(0.0, 0.0); 512];
        for lane in 0..lanes {
            let part = &mut buf[lane * size..(lane + 1) * size];
            for (i, zi) in (0..size).zip((0..size).map(|i| i.reverse_bits() >> (usize::BITS - size.ilog2()))) {
                let j = lane + i * lanes;
                if j < FRAME {
                    part[zi].0 = pcm[j] * self.window[j];
                }
            }
            let mut width = 2;
            while width <= size {
                for chunk in part.chunks_exact_mut(width) {
                    let (left, right) = chunk.split_at_mut(width / 2);
                    for (j, (a, b)) in left.iter_mut().zip(right).enumerate() {
                        let (x, y) = mul(*b, self.roots[j * (n / width)]);
                        *b = (a.0 - x, a.1 - y);
                        *a = (a.0 + x, a.1 + y);
                    }
                }
                width *= 2;
            }
        }
        let mut out = [0.0; MELS];
        for (k, w) in self.weights.as_chunks::<MELS>().0.iter().enumerate() {
            let (mut re, mut im) = buf[k % size];
            for lane in 1..lanes {
                let (r, i) = mul(buf[lane * size + k % size], self.roots[k * lane % n]);
                re += r;
                im += i;
            }
            let p = re * re + im * im;
            let v = if self.power { p } else { p.sqrt() };
            for (sum, w) in out.iter_mut().zip(w) {
                *sum += v * w;
            }
        }
        out.map(|v| v.clamp(if self.power { 1e-9 } else { f32::EPSILON }, 1e9).ln())
    }
}

fn shapes(spec: &Json) -> R<Vec<Vec<i64>>> {
    spec.as_array()
        .ok_or("Missing speech graph state shapes")?
        .iter()
        .map(|s| {
            if s["dtype"] != "float32" {
                return Err("Unexpected speech state type".into());
            }
            Ok(serde_json::from_value(s["shape"].clone())?)
        })
        .collect()
}
fn zeros(rt: &Ort, shapes: &[Vec<i64>]) -> R<Vec<Owned>> {
    shapes
        .iter()
        .map(|shape| tensor(rt, shape, &vec![0.0_f32; elements(shape)?]))
        .collect()
}
fn best(scores: &[f32]) -> R<usize> {
    scores
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, s)| s.is_finite())
        .reduce(|a, b| if b.1 > a.1 { b } else { a })
        .map(|(i, _)| i)
        .ok_or_else(|| "Invalid speech decoder scores".into())
}
fn ctc_token(previous: &mut usize, token: usize, blank: usize) -> Option<usize> {
    let last = std::mem::replace(previous, token);
    (token != last && token != blank).then_some(token)
}

struct Transducer {
    decoder: Session,
    joint: Session,
    pred: Vec<Owned>,
}
impl Transducer {
    fn predict(&mut self, rt: &Ort, token: usize) -> R {
        let x = tensor(rt, &[1, 1], &[token as i64])?;
        let shape = [1, 1, PREDICTOR as i64];
        let initial;
        let state = if self.pred.is_empty() {
            initial = [
                tensor(rt, &shape, &[0.0_f32; PREDICTOR])?,
                tensor(rt, &shape, &[0.0_f32; PREDICTOR])?,
            ];
            &initial[..]
        } else {
            &self.pred[1..]
        };
        let mut prediction = self.decoder.run([&x].into_iter().chain(state))?;
        let (_, dec) = prediction[0].read::<f32>()?;
        prediction[0] = tensor(rt, &[1, PREDICTOR as i64, 1], dec)?;
        self.pred = prediction;
        Ok(())
    }
    fn decode(&mut self, rt: &Ort, encoded: &Owned, rows: usize, vocab: &[String], text: &mut String) -> R {
        let (shape, data) = encoded.read::<f32>()?;
        let &[1, channels, stride] = shape.as_slice() else {
            return Err("Unexpected encoder output layout".into());
        };
        let stride = usize::try_from(stride)?;
        if channels != ENCODER as i64 || rows > stride {
            return Err("Unexpected encoder output dimensions".into());
        }
        let blank = vocab.len();
        if self.pred.is_empty() {
            self.predict(rt, blank)?;
        }
        let mut frame = [0.0_f32; ENCODER];
        for t in 0..rows {
            for (c, x) in frame.iter_mut().enumerate() {
                *x = data[c * stride + t];
            }
            let enc = tensor(rt, &[1, ENCODER as i64, 1], &frame)?;
            for _ in 0..10 {
                let out = self.joint.run([&enc, &self.pred[0]])?;
                let (_, scores) = out[0].read::<f32>()?;
                if scores.len() != blank + 1 {
                    return Err("Unexpected RNN-T vocabulary size".into());
                }
                let i = best(scores)?;
                if i == blank {
                    break;
                }
                if vocab[i] != "<unk>" {
                    text.push_str(&vocab[i]);
                }
                self.predict(rt, i)?;
            }
        }
        Ok(())
    }
}

enum Decoder {
    Ctc(Session, usize),
    Rnnt(Box<Transducer>),
}
struct Asr {
    front: Session,
    encoder: Session,
    decoder: Decoder,
    front_shapes: Vec<Vec<i64>>,
    cache_shapes: Vec<Vec<i64>>,
    front_state: Vec<Owned>,
    step_state: Vec<Owned>,
    vocab: Vec<String>,
    mel: Mel,
    chunk: usize,
    pcm: Vec<f32>,
    text: String,
}
impl Asr {
    fn new(rt: &Ort, held: &mut Pins, pack: &Path, dictation: bool, manifest: &Json) -> R<Self> {
        let directory = if dictation { "dictation" } else { "network" };
        let dir = pack.join(directory);
        let pins = if dictation {
            &manifest["profiles"]["dictation"]["files"]
        } else {
            &manifest["files"]
        };
        let read = |held: &mut Pins, name: &str| {
            if dictation {
                held.read(&dir, name, pins)
            } else {
                held.read(pack, &format!("{directory}/{name}"), pins)
            }
        };
        let graph = |held: &mut Pins, name: &str, n, m| -> R<Session> {
            let (path, _) = if dictation {
                held.file(&dir, name, &pins[name])?
            } else {
                let name = format!("{directory}/{name}");
                held.file(pack, &name, &pins[&name])?
            };
            Session::new(rt, &path, n, m)
        };
        let meta: Json = serde_json::from_slice(&read(held, "streaming.json")?)?;
        let vocab: Vec<String> = serde_json::from_slice(&read(held, "raw.json")?)?;
        let model = if dictation { "v4_rnnt_160ms" } else { "v4_ctc_160ms" };
        if meta["model_name"] != model
            || meta["batched"] != false
            || meta["encoder_dim"] != ENCODER
            || vocab.len() != if dictation { 1024 } else { 60 }
        {
            return Err("Unexpected GigaAM model profile".into());
        }
        let context = meta["future_context_ms"]
            .as_u64()
            .filter(|&x| x == 160)
            .ok_or("Invalid GigaAM context")?;
        let chunk = context as usize / 10;
        let window = npy(&read(held, "window.npy")?, "'shape': (320,)", FRAME)?;
        let weights = npy(&read(held, "mel.npy")?, "'shape': (161, 64)", (FRAME / 2 + 1) * MELS)?;
        let front_shapes = shapes(&meta["frontend"]["states"])?;
        let cache_shapes = shapes(&meta["states"])?;
        let front = graph(
            held,
            meta["frontend"]["file"].as_str().ok_or("Missing frontend graph")?,
            front_shapes.len() + 2,
            front_shapes.len() + 2,
        )?;
        let decoder = if dictation {
            Decoder::Rnnt(Box::new(Transducer {
                decoder: graph(held, &format!("{model}_e2e_decoder.onnx"), 3, 3)?,
                joint: graph(held, &format!("{model}_e2e_joint.onnx"), 2, 1)?,
                pred: Vec::new(),
            }))
        } else {
            Decoder::Ctc(graph(held, &format!("{model}_raw_ctc.onnx"), 1, 1)?, vocab.len())
        };
        let encoder = graph(
            held,
            meta["step"]["file"].as_str().ok_or("Missing encoder graph")?,
            cache_shapes.len() + 4,
            cache_shapes.len() + 4,
        )?;
        Ok(Self {
            front,
            encoder,
            decoder,
            front_shapes,
            cache_shapes,
            front_state: Vec::new(),
            step_state: Vec::new(),
            vocab,
            mel: Mel::new(FRAME, window, weights, true),
            chunk,
            pcm: Vec::with_capacity((chunk + 1) * HOP),
            text: String::new(),
        })
    }
    fn step(&mut self, rt: &Ort, valid: usize) -> R {
        let mut log_mel = vec![0.0; MELS * self.chunk];
        for t in 0..self.chunk {
            let frame = self.mel.frame(&self.pcm[t * HOP..t * HOP + FRAME]);
            for (bin, v) in frame.into_iter().enumerate() {
                log_mel[bin * self.chunk + t] = v;
            }
        }
        if self.front_state.is_empty() {
            self.front_state = zeros(rt, &self.front_shapes)?;
            self.step_state = vec![tensor(rt, &[1], &[0_i64])?, tensor(rt, &[1], &[0_i64])?];
            self.step_state.extend(zeros(rt, &self.cache_shapes)?);
        }
        let x = tensor(rt, &[1, MELS as i64, self.chunk as i64], &log_mel)?;
        let n = tensor(rt, &[1], &[valid as i64])?;
        let mut front = self.front.run([&x, &n].into_iter().chain(&self.front_state))?;
        self.front_state = front.split_off(2);
        // The export returns next_position and next_cache_valid before the float caches.
        let mut enc = self.encoder.run(front.iter().chain(&self.step_state))?;
        self.step_state = enc.split_off(2);
        let rows = usize::try_from(enc[1].scalar::<i64>()?)?;
        if rows == 0 {
            return Ok(());
        }
        match &mut self.decoder {
            Decoder::Ctc(head, previous) => {
                let out = head.run([&enc[0]])?;
                let (shape, logits) = out[0].read::<f32>()?;
                let blank = self.vocab.len();
                let classes = blank + 1;
                if !matches!(shape.as_slice(), [1, stride, c] if *stride >= rows as i64 && *c == classes as i64) {
                    return Err("Unexpected CTC output dimensions".into());
                }
                for frame in logits.chunks_exact(classes).take(rows) {
                    if let Some(i) = ctc_token(previous, best(frame)?, blank) {
                        self.text.push_str(&self.vocab[i]);
                    }
                }
                Ok(())
            }
            Decoder::Rnnt(rnnt) => rnnt.decode(rt, &enc[0], rows, &self.vocab, &mut self.text),
        }
    }
    fn feed(&mut self, rt: &Ort, mut pcm: &[i16]) -> R {
        let block = (self.chunk + 1) * HOP;
        while !pcm.is_empty() {
            let n = pcm.len().min(block - self.pcm.len());
            self.pcm.extend(pcm[..n].iter().map(|&x| f32::from(x) / 32768.0));
            pcm = &pcm[n..];
            if self.pcm.len() == block {
                self.step(rt, self.chunk)?;
                self.pcm.drain(..self.chunk * HOP);
            }
        }
        Ok(())
    }
    fn finish(&mut self, rt: &Ort) -> R<String> {
        let result = if self.pcm.is_empty() {
            Ok(())
        } else {
            let valid = self.pcm.len().div_ceil(HOP).min(self.chunk);
            self.pcm.resize((self.chunk + 1) * HOP, 0.0);
            self.step(rt, valid)
        };
        self.pcm.clear();
        self.front_state.clear();
        self.step_state.clear();
        match &mut self.decoder {
            Decoder::Ctc(_, token) => *token = self.vocab.len(),
            Decoder::Rnnt(rnnt) => rnnt.pred.clear(),
        }
        let text = std::mem::take(&mut self.text);
        result?;
        Ok(text.trim().to_owned())
    }
}

#[derive(Default)]
struct End {
    armed: bool,
}
impl End {
    fn tick(&mut self, active: bool, scores: Option<(f32, f32)>, fresh: &mut bool) {
        if active || scores.is_some_and(|(_, vad)| vad >= 0.5) {
            self.armed = true;
            *fresh = false; // cancel even an EOU from earlier in this same feed
        } else if self.armed && scores.is_some_and(|(end, vad)| end >= 0.65 && vad <= 0.25) {
            self.armed = false;
            *fresh = true;
        }
    }
}

struct Eou {
    graph: Session,
    mel: Mel,
    pcm: Vec<f32>,
    frames: Vec<f32>,
    state: Vec<Owned>,
    end: End,
    rng: u32,
    active: bool,
}
impl Eou {
    fn new(rt: &Ort, held: &mut Pins, dir: &Path, pins: &Json) -> R<Option<Self>> {
        if !dir.try_exists()? {
            return Ok(None);
        } // ASR-only packs still support manual finish
        let name = "model/eou.onnx";
        let (path, _) = held.file(dir, name, &pins["files"][name])?;
        Ok(Some(Self {
            graph: Session::new(rt, &path, 3, 4)?,
            mel: Mel::eou(),
            pcm: Vec::with_capacity(FRAME),
            frames: Vec::with_capacity(10 * MELS),
            state: Vec::new(),
            end: End::default(),
            rng: 1,
            active: false,
        }))
    }
    fn reset(&mut self) {
        self.pcm.clear();
        self.frames.clear();
        self.state.clear();
        self.end = End::default();
        self.rng = 1;
        self.active = false;
    }
    fn feed(&mut self, rt: &Ort, mut pcm: &[i16]) -> R<bool> {
        const QUIET_RMS: f32 = 0.006;
        fn active(samples: &[f32]) -> bool {
            samples.iter().map(|x| x * x).sum::<f32>() > samples.len() as f32 * QUIET_RMS * QUIET_RMS
        }
        let mut fresh = false;
        while !pcm.is_empty() {
            let n = pcm.len().min(FRAME - self.pcm.len());
            self.pcm.extend(pcm[..n].iter().map(|&x| f32::from(x) / 32768.0));
            pcm = &pcm[n..];
            if self.pcm.len() < FRAME {
                break;
            }
            let speech = active(&self.pcm[HOP..]);
            self.active |= speech;
            self.end.tick(speech, None, &mut fresh);
            let mut emphasized = [0.0; FRAME];
            let mut prev = 0.0;
            for (i, (&sample, x)) in self.pcm.iter().zip(&mut emphasized).enumerate() {
                self.rng ^= self.rng << 13;
                self.rng ^= self.rng >> 17;
                self.rng ^= self.rng << 5;
                let dithered = sample + (self.rng as i32 as f32 / i32::MAX as f32) * 1e-8;
                if i == 0 {
                    prev = dithered;
                }
                *x = dithered - 0.97 * prev;
                prev = dithered;
            }
            self.frames.extend(self.mel.frame(&emphasized));
            self.pcm.drain(..HOP);
            if self.frames.len() != 10 * MELS {
                continue;
            }
            let features = tensor(rt, &[1, 1, (10 * MELS) as i64], &self.frames)?;
            if self.state.is_empty() {
                self.state = zeros(rt, &[vec![2, 1, 128], vec![2, 1, 128]])?;
            }
            let mut out = self.graph.run([&features].into_iter().chain(&self.state))?;
            self.state = out.split_off(2);
            let scores = Some((out[0].scalar()?, out[1].scalar()?));
            self.end.tick(self.active, scores, &mut fresh);
            self.frames.clear();
            self.active = false;
        }
        // A partial hop can already contain resumed speech; never surface a
        // positive status across that boundary or on a later call with no tick.
        if fresh && self.pcm.get(HOP..).is_some_and(active) {
            self.end.tick(true, None, &mut fresh);
        }
        Ok(fresh)
    }
}

pub struct Engine {
    asr: Asr,
    eou: Option<Eou>,
    // All sessions and OrtValues must drop before their environment and DLL.
    rt: Ort,
    _pins: Pins,
}
impl Engine {
    pub fn new(pack: &Path, dictation: bool) -> R<Self> {
        let pack = std::path::absolute(pack)?;
        let m = manifest()?;
        let rt = Ort::new(&pack, &m["files"])?;
        let mut pins = Pins::default();
        let edge = pack.with_file_name("gigaedge-tts");
        let eou = Eou::new(&rt, &mut pins, &edge.join("eou"), &m["gigaedge"]["eou"])?;
        let asr = Asr::new(&rt, &mut pins, &pack, dictation, &m)?;
        Ok(Self {
            asr,
            eou,
            rt,
            _pins: pins,
        })
    }
    pub fn feed(&mut self, pcm: &[i16]) -> R<bool> {
        self.asr.feed(&self.rt, pcm)?;
        self.eou.as_mut().map_or(Ok(false), |eou| eou.feed(&self.rt, pcm))
    }
    pub fn finish(&mut self) -> R<String> {
        if let Some(eou) = &mut self.eou {
            eou.reset();
        }
        self.asr.finish(&self.rt)
    }
}

unsafe extern "C" {
    fn wd_edge_voice_new(root: *const u16, files: *const u8, files_size: usize, api: *const c_void, env: P) -> P;
    fn wd_edge_voice_free(engine: P);
    fn wd_edge_voice_speak(
        engine: P,
        text: *const u8,
        size: usize,
        speaker: i32,
        emit: extern "C" fn(P, *const i16, usize) -> i32,
        context: P,
    ) -> i32;
}
struct Emission<'a> {
    emit: &'a mut dyn FnMut(&[i16]) -> bool,
    failed: bool,
}
extern "C" fn emit_pcm(context: P, pcm: *const i16, samples: usize) -> i32 {
    let ctx = unsafe { &mut *context.cast::<Emission<'_>>() };
    if CANCEL.load(Relaxed) || ctx.failed {
        return 1;
    }
    if samples == 0 {
        return 0;
    }
    if pcm.is_null() || !pcm.is_aligned() || samples > isize::MAX as usize / 2 {
        ctx.failed = true;
        return 1;
    }
    let pcm = unsafe { slice::from_raw_parts(pcm, samples) };
    // Never let consumer unwinding cross the native callback boundary.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (ctx.emit)(pcm))) {
        Ok(proceed) => i32::from(!proceed),
        Err(_) => {
            ctx.failed = true;
            1
        }
    }
}

pub struct Voice {
    sdk: NonNull<c_void>,
    _rt: Ort,
    _pins: Pins,
}
impl Voice {
    pub fn new(pack: &Path) -> R<Self> {
        let pack = std::path::absolute(pack)?;
        let m = manifest()?;
        let mut held = Pins::default();
        let edge = pack.with_file_name("gigaedge-tts");
        let tts = &m["gigaedge"]["tts"];
        if tts["abi"] != "tts.oss.1.0.0" {
            return Err("Unexpected GigaEdge voice ABI".into());
        }
        let mut allow = Vec::new();
        for (name, pin) in tts["files"].as_object().ok_or("Missing GigaEdge voice pins")? {
            held.file(&edge, name, pin)?;
            if let Some(name) = name.strip_prefix("model/") {
                allow.push(name);
            }
        }
        let allow = allow.join("\n");
        let root = wide_path(&edge.join("model"));
        let rt = Ort::new(&pack, &m["files"])?;
        let sdk = unsafe {
            wd_edge_voice_new(
                root.as_ptr(),
                allow.as_ptr(),
                allow.len(),
                rt.api.0.cast(),
                rt.env.raw(),
            )
        };
        Ok(Self {
            sdk: NonNull::new(sdk).ok_or("GigaEdge voice initialization failed")?,
            _rt: rt,
            _pins: held,
        })
    }
    pub fn speak(&mut self, mut text: &str, speaker: i32, emit: &mut dyn FnMut(&[i16]) -> bool) -> R {
        if !(0..=1).contains(&speaker) || text.contains('\0') {
            return Err("Invalid GigaEdge voice input".into());
        }
        let mut context = Emission { emit, failed: false };
        while !text.trim().is_empty() && !CANCEL.load(Relaxed) {
            let mut end = text.len().min(3800);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if end < text.len()
                && let Some(at) = text[..end].rfind(char::is_whitespace).filter(|&i| i > 0)
            {
                end = at;
            }
            let part = text[..end].trim();
            text = text[end..].trim_start();
            if part.is_empty() {
                continue;
            }
            let code = unsafe {
                wd_edge_voice_speak(
                    self.sdk.as_ptr(),
                    part.as_ptr(),
                    part.len(),
                    speaker,
                    emit_pcm,
                    (&mut context as *mut Emission<'_>).cast(),
                )
            };
            if context.failed {
                return Err("GigaEdge PCM callback failed".into());
            }
            match code {
                0 => (),
                2 => break,
                _ => return Err("GigaEdge voice synthesis failed".into()),
            }
        }
        Ok(())
    }
}
impl Drop for Voice {
    fn drop(&mut self) {
        unsafe { wd_edge_voice_free(self.sdk.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_end_never_survives_resumed_speech() {
        let mut gate = End::default();
        let mut fresh = false;
        let end = Some((0.8, 0.15));
        gate.tick(false, end, &mut fresh);
        assert!(!fresh, "silence alone cannot end an utterance");
        gate.tick(true, None, &mut fresh);
        gate.tick(false, end, &mut fresh);
        assert!(fresh);
        gate.tick(true, end, &mut fresh); // even within the same oversized input chunk
        assert!(!fresh);
        for _ in 0..27 {
            gate.tick(false, None, &mut fresh);
            assert!(!fresh);
        }
        gate.tick(false, Some((0.8, 0.26)), &mut fresh);
        assert!(!fresh);
        gate.tick(false, Some((0.65, 0.25)), &mut fresh);
        assert!(fresh);
        fresh = false; // next feed
        gate.tick(false, end, &mut fresh);
        assert!(!fresh);
    }

    #[test]
    fn ctc_collapses_across_chunks_and_blank_separates_repeats() {
        let mut prev = 2;
        let head = [0, 0];
        let tail = [0, 2, 0, 1, 1];
        let text: Vec<_> = head
            .into_iter()
            .chain(tail)
            .filter_map(|x| ctc_token(&mut prev, x, 2))
            .collect();
        assert_eq!(text, [0, 0, 1]);
        assert_eq!(best(&[0.2, 0.2, f32::NAN]).unwrap(), 0);
    }

    #[test]
    fn log_mel_matches_direct_dft() {
        let input: Vec<_> = (0..FRAME).map(|i| (0.332 * i as f32).sin()).collect();
        for (n, power) in [(320, true), (512, false)] {
            let k = 19;
            let mut weights = vec![0.0; (n / 2 + 1) * MELS];
            weights[k * MELS] = 1.0;
            let mel = Mel::new(n, vec![1.0; FRAME], weights, power);
            let frame = mel.frame(&input);
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (j, &sample) in input.iter().enumerate() {
                let phase = -std::f64::consts::TAU * (k * j) as f64 / n as f64;
                re += f64::from(sample) * phase.cos();
                im += f64::from(sample) * phase.sin();
            }
            let expected = re.hypot(im).ln() * if power { 2.0 } else { 1.0 };
            assert!((f64::from(frame[0]) - expected).abs() < 1e-4);
            let silence = mel.frame(&[0.0; FRAME]);
            assert!(silence.iter().all(|&v| v == silence[0] && v.is_finite()));
            assert!(silence[0] < -15.0);
        }
    }

    #[test]
    fn pins_reject_tampering_and_hold_open_verified_files() -> R {
        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = Temp(std::env::temp_dir().join(format!("windive-speech-{}", std::process::id())));
        std::fs::create_dir(&dir.0)?;
        let file = dir.0.join("fixture");
        std::fs::write(&file, b"abc")?;
        let mut pins = Pins::default();
        let pin = serde_json::json!({"size": 3, "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"});
        let mut bad = pin.clone();
        bad["sha256"] = Json::from("0".repeat(64));
        assert!(pins.file(&dir.0, "fixture", &bad).is_err());
        for name in ["../fixture", "a\\fixture", "C:/fixture", "a//fixture", "a/./fixture"] {
            assert!(!relative(name));
        }
        pins.file(&dir.0, "fixture", &pin)?;
        assert!(OpenOptions::new().write(true).open(&file).is_err());
        assert!(std::fs::rename(&file, dir.0.join("replacement")).is_err());
        drop(pins);
        std::fs::write(file, b"xyz")?;
        Ok(())
    }

    #[test]
    #[ignore = "requires WINDIVE_SPEECH_PACK pointing to an installed GigaAM pack and sibling GigaEdge"]
    fn installed_pack_roundtrip() -> R {
        let pack = PathBuf::from(std::env::var_os("WINDIVE_SPEECH_PACK").ok_or("Set WINDIVE_SPEECH_PACK")?);
        let mut voice = Voice::new(&pack)?;
        let mut chunks = 0;
        voice.speak("Проверка голоса.", 1, &mut |_| {
            chunks += 1;
            false
        })?;
        assert_eq!(chunks, 1);
        let mut samples = Vec::new();
        voice.speak("Привет. Как дела?", 0, &mut |pcm| {
            samples.extend_from_slice(pcm);
            true
        })?;
        assert!(samples.len() >= 12_000 && samples.iter().any(|&v| v.unsigned_abs() > 200));
        drop(voice);
        let mut pcm = Vec::new();
        for x in samples.as_chunks::<3>().0 {
            pcm.extend([x[0], ((i32::from(x[1]) + i32::from(x[2])) / 2) as i16]);
        }
        for dictation in [false, true] {
            let mut engine = Engine::new(&pack, dictation)?;
            assert!(engine.eou.is_some());
            for samples in pcm.chunks(331) {
                engine.feed(samples)?;
            }
            let mut ends = 0;
            for _ in 0..20 {
                ends += usize::from(engine.feed(&[0; 1600])?);
            }
            assert!(ends <= 1);
            assert!(!engine.feed(&[])?);
            let text = engine.finish()?.to_lowercase();
            assert!(
                text.contains("привет") || text.contains("дела"),
                "Synthetic phrase not recognized: {text:?}"
            );
            assert!(engine.finish()?.is_empty());
            engine.feed(&pcm)?;
            let reset = engine.finish()?.to_lowercase();
            assert!(
                reset.contains("привет") || reset.contains("дела"),
                "Reset did not preserve recognition: {reset:?}"
            );
        }
        Ok(())
    }
}
