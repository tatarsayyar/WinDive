//! Opt-in PCM-only lab. `tools/Invoke-WinDiveSpeechStress.ps1` runs this test
//! alone against read-only model copies under a disposable LOCALAPPDATA.
use super::{FRAME, Gate, Giga, prepared, rms};
use crate::{giga::edge::Edge, settings::TtsVoice};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

// Empty rhs: natural TTS clip. Otherwise splice at the frame-energy edges.
// A 240 ms gap should bridge; 700 ms should produce two separate segments.
const CASES: [(&str, &str, usize); 18] = [
    ("Открой новое окно.", "", 0),
    ("Покажи второй экран.", "", 0),
    ("Подсказки скрыты.", "", 0),
    ("Стоп.", "", 0),
    ("Включи женский голос.", "", 0),
    ("Включи мужской голос.", "", 0),
    ("Как найти нужную страницу?", "", 0),
    ("Пожалуйста, запиши результат в документ.", "", 0),
    ("Сегодня вечером встретимся у станции метро.", "", 0),
    ("На улице всё ещё тепло.", "", 0),
    ("Прочитай первый абзац медленно и отчётливо.", "", 0),
    ("Закрой окно, но оставь открытым блокнот.", "", 0),
    ("Положи ключ возле двери.", "", 0),
    ("Мы обработали четыреста восемь заявок.", "", 0),
    ("Сохрани документ", "под новым именем.", 12),
    ("Сегодня вечером", "начнётся сильный дождь.", 12),
    ("Открой календарь.", "Закрой блокнот.", 35),
    ("Покажи подсказки.", "Теперь убери подсказки.", 35),
];
type Block = [i16; FRAME];
const LEAD: usize = 20;
const TAIL: usize = 60;
const ANCHOR_RMS: f32 = 75.0;

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
fn block_ms(n: usize) -> i64 {
    n as i64 * 20
}

fn render(edge: &Edge, voice: TtsVoice, text: &str) -> (Vec<Block>, f64, f64) {
    let start = Instant::now();
    let mut first = None;
    let mut pcm = Vec::new();
    edge.stream_with_speaker(text, voice.speaker(), |chunk| {
        if !chunk.is_empty() {
            first.get_or_insert_with(|| ms(start.elapsed()));
        }
        pcm.extend_from_slice(chunk);
        Ok(())
    })
    .unwrap();
    let complete = ms(start.elapsed());
    let blocks = pcm
        .chunks(FRAME)
        .map(|part| {
            let mut frame = [0; FRAME];
            frame[..part.len()].copy_from_slice(part);
            frame
        })
        .collect();
    (blocks, first.expect("nonempty PCM callback"), complete)
}

fn active(blocks: &[Block]) -> std::ops::RangeInclusive<usize> {
    let above = |b: &Block| rms(b) >= ANCHOR_RMS;
    blocks.iter().position(above).unwrap()..=blocks.iter().rposition(above).unwrap()
}

// Coarse median pitch, not a speaker classifier. Match periodic windows
// rather than expecting randomized neural waveforms to be byte-identical.
fn pitch(blocks: &[Block]) -> f64 {
    let mut peaks = Vec::new();
    for pair in blocks.as_chunks::<2>().0.iter().filter(|p| rms(&p[0]) > 300.) {
        let mut x: Vec<_> = pair.iter().flatten().step_by(4).map(|&s| f64::from(s)).collect();
        let mean = x.iter().sum::<f64>() / x.len() as f64;
        x.iter_mut().for_each(|v| *v -= mean);
        let ac: Vec<_> = (14..=86)
            .map(|lag| {
                let (ab, aa, bb) = x.iter().zip(&x[lag..]).fold((0., 0., 0.), |(ab, aa, bb), (&a, &b)| {
                    (ab + a * b, aa + a * a, bb + b * b)
                });
                ab / (aa * bb).sqrt()
            })
            .collect();
        if let Some(i) = ac.windows(3).position(|p| p[1] > 0.8 && p[1] > p[0] && p[1] >= p[2]) {
            peaks.push(6000. / (i + 15) as f64);
        }
    }
    peaks.sort_unstable_by(f64::total_cmp);
    peaks.get(peaks.len() / 2).copied().expect("voiced pitch windows")
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('ё', "е")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn distance(expected: &[String], got: &[String]) -> usize {
    let mut row: Vec<_> = (0..=got.len()).collect();
    for (i, a) in expected.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, b) in got.iter().enumerate() {
            let old = row[j + 1];
            row[j + 1] = (diag + usize::from(a != b)).min(1 + old.min(row[j]));
            diag = old;
        }
    }
    row[got.len()]
}

struct Segment {
    text: String,
    onset: usize,
    end: usize,
}

struct Clip {
    id: usize,
    voice: TtsVoice,
    frames: Vec<Block>,
    segments: Vec<Segment>,
}

fn clip(id: usize, edge: &Edge, voice: TtsVoice, timings: &mut Vec<f64>) -> Clip {
    let (left, right, gap) = CASES[id];
    let (mut frames, first, complete) = render(edge, voice, left);
    timings.push(first);
    println!(
        "tts case={} voice={} part=1 ttfa_ms={first:.2} complete_ms={complete:.2}",
        id + 1,
        voice.id()
    );
    let span = active(&frames);
    let mut segments = vec![Segment {
        text: left.into(),
        onset: LEAD + span.start(),
        end: LEAD + span.end(),
    }];
    if gap != 0 {
        frames.truncate(span.end() + 1);
        let (next, first, complete) = render(edge, voice, right);
        timings.push(first);
        println!(
            "tts case={} voice={} part=2 ttfa_ms={first:.2} complete_ms={complete:.2}",
            id + 1,
            voice.id()
        );
        frames.resize(frames.len() + gap, [0; FRAME]);
        frames.extend_from_slice(&next[active(&next)]);
        let end = LEAD + frames.len() - 1;
        if gap == 35 {
            segments.push(Segment {
                text: right.into(),
                onset: segments[0].end + gap + 1,
                end,
            });
        } else {
            segments[0].end = end;
            segments[0].text.push(' ');
            segments[0].text.push_str(right);
        }
    }
    let mut padded = vec![[0; FRAME]; LEAD];
    padded.extend(frames);
    padded.resize(padded.len() + TAIL, [0; FRAME]);
    Clip {
        id,
        voice,
        frames: padded,
        segments,
    }
}

fn stats(label: &str, mut xs: Vec<f64>) {
    if xs.is_empty() {
        println!("{label} n=0");
        return;
    }
    xs.sort_unstable_by(f64::total_cmp);
    let n = xs.len();
    let p = |q: usize| xs[(n * q).div_ceil(100) - 1];
    println!(
        "{label} n={n} min={:.2} p50={:.2} p95={:.2} max={:.2}",
        xs[0],
        p(50),
        p(95),
        xs[n - 1]
    );
}

fn interrupt(edge: &Edge) {
    let text = "Сначала спокойно прочитай весь первый абзац. Затем медленно прочитай следующий абзац.";
    let voice = TtsVoice::Male;
    let mut offsets = Vec::new();
    for target_ms in [120, 360, 720] {
        let target = target_ms * 24;
        let mut delivered = 0;
        let mut accepted = 0;
        let mut after = 0;
        let mut stopped = None;
        let error = edge
            .stream_with_speaker(text, voice.speaker(), |chunk| {
                if stopped.is_some() {
                    after += 1;
                    return Err("cut".into());
                }
                delivered += chunk.len();
                if delivered >= target {
                    stopped = Some(Instant::now());
                    return Err("cut".into());
                }
                accepted = delivered;
                Ok(())
            })
            .unwrap_err();
        let return_ms = ms(stopped.unwrap().elapsed());
        let boundary_ms = delivered as f64 / 24.0;
        // delivered counts samples presented to the callback, including the
        // rejected chunk. This is not audio sent to a playback endpoint.
        offsets.push(boundary_ms - target_ms as f64);
        println!(
            "interrupt target_ms={target_ms} accepted_ms={:.2} callback_boundary_ms={boundary_ms:.2} return_ms={return_ms:.3} later_callbacks={after}",
            accepted as f64 / 24.0
        );
        assert_eq!(error, "cut");
        assert_eq!(after, 0);
        let (replacement, first, _) = render(edge, voice.next(), "Замена готова.");
        assert!(!replacement.is_empty());
        println!(
            "interrupt recovery_voice={} recovery_ttfa_ms={first:.2}",
            voice.next().id()
        );
    }
    stats("interrupt_callback_boundary_overshoot_ms", offsets);
}

// A detector result can stay asserted across multiple frames. Credit only
// rising edges, and only to the speech span immediately preceding them.
// A positive that carries into a new span is still premature for that span.
fn raw_endpoints(segments: &[Segment], status: impl Iterator<Item = bool>) -> (Vec<Vec<i64>>, usize) {
    let mut delays = vec![Vec::new(); segments.len()];
    let mut span = 0;
    let mut previous = false;
    let mut early = 0;
    for (i, positive) in status.enumerate() {
        if segments.get(span + 1).is_some_and(|s| i >= s.onset) {
            span += 1;
        }
        if positive && i >= segments[span].onset {
            if i < segments[span].end {
                early += 1;
            } else if !previous {
                delays[span].push(block_ms(i - segments[span].end));
            }
        }
        previous = positive;
    }
    (delays, early)
}

#[test]
fn eou_counts_edges_per_span_and_flags_held_positives() {
    let spans = [(2, 4), (10, 12)].map(|(onset, end)| Segment {
        text: String::new(),
        onset,
        end,
    });
    let clean = (0..18).map(|i| matches!(i, 0 | 4..=6 | 14..=16));
    assert_eq!(raw_endpoints(&spans, clean), (vec![vec![0], vec![40]], 0));
    // Two events for span 1 cannot make up for a missing event for span 2.
    // The first (early) positive must not be credited at the end of span 1.
    let broken = (0..18).map(|i| matches!(i, 2..=4 | 6..=7 | 9..=13));
    assert_eq!(raw_endpoints(&spans, broken), (vec![vec![40, 100], vec![]], 4));
}

fn replay(model: &mut Giga, clips: &[Clip], label: &str) -> Result<(), String> {
    let (mut exact, mut shape, mut last, mut edits, mut ref_words) = (0, 0, 0, 0, 0);
    let (mut count, mut gate_count, mut raw_one, mut raw_early, mut cuts, mut late) = (0, 0, 0, 0, 0, 0);
    let (mut raw_times, mut release_times, mut end_errors) = (Vec::new(), Vec::new(), Vec::new());
    for clip in clips {
        let segments = &clip.segments;
        model.reset();
        let status = clip.frames.iter().map(|f| model.phrase_ended(f) == Some(true));
        let (raw, early) = raw_endpoints(segments, status);
        raw_early += early;
        raw_one += raw.iter().filter(|d| d.len() == 1).count();
        raw_times.extend(raw.iter().flatten().map(|&t| t as f64));

        model.reset();
        let mut gate = Gate::new(false);
        let start = Instant::now();
        let mut got = Vec::new();
        let mut endpoints = Vec::new();
        for (i, frame) in clip.frames.iter().enumerate() {
            let at = start + Duration::from_millis(block_ms(i) as u64);
            if let Some((text, end)) = gate.feed(model, frame, at).unwrap() {
                endpoints.push((end.duration_since(start).as_millis() as i64, block_ms(i)));
                got.push(text);
            }
        }
        let wanted: Vec<_> = segments.iter().map(|s| words(&s.text)).collect();
        let actual: Vec<_> = got.iter().map(|s| words(s)).collect();
        exact += usize::from(actual == wanted);
        let correct_count = actual.len() == wanted.len();
        shape += usize::from(correct_count);
        count += wanted.len();
        gate_count += actual.len();
        ref_words += wanted.iter().map(Vec::len).sum::<usize>();
        let mut clip_cuts = 0;
        let mut clip_late = 0;
        let err = if correct_count {
            for (i, (&(end, at), s)) in endpoints.iter().zip(segments).enumerate() {
                let reference = block_ms(s.end);
                clip_cuts += usize::from(end < reference || at < reference);
                clip_late += usize::from(segments.get(i + 1).is_some_and(|next| at >= block_ms(next.onset)));
                end_errors.push((end - reference) as f64);
                release_times.push((at - reference) as f64);
            }
            last += wanted.iter().zip(&actual).filter(|(w, a)| w.last() == a.last()).count();
            wanted.iter().zip(&actual).map(|(w, a)| distance(w, a)).sum()
        } else {
            // Still report a WER for failures; the wrong segmentation fails independently.
            let w: Vec<_> = wanted.into_iter().flatten().collect();
            let a: Vec<_> = actual.into_iter().flatten().collect();
            distance(&w, &a)
        };
        cuts += clip_cuts;
        late += clip_late;
        edits += err;
        println!(
            "asr {label} case={} voice={} expected={:?} got={got:?} edits={err} spans_ms={:?} gate_end_release_ms={endpoints:?} gate_cuts={clip_cuts} gate_late={clip_late} raw_eou_delay_ms={raw:?} raw_early_frames={early}",
            clip.id + 1,
            clip.voice.id(),
            segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            segments
                .iter()
                .map(|s| (block_ms(s.onset), block_ms(s.end)))
                .collect::<Vec<_>>()
        );
    }
    let n = clips.len();
    let raw_count = raw_times.len();
    let wer = 100.0 * edits as f64 / ref_words as f64;
    let summary = format!(
        "{label} exact={exact}/{n} segment_count_correct={shape}/{n} final_word={last}/{count} edits={edits}/{ref_words} wer_pct={wer:.2} gate_endpoints={gate_count}/{count} gate_cuts={cuts} gate_late={late} raw_eou={raw_count}/{count} raw_one_per_span={raw_one}/{count} raw_early_frames={raw_early}"
    );
    println!("asr_summary {summary}");
    stats(&format!("{label}_raw_eou_delay_ms"), raw_times);
    stats(&format!("{label}_gate_release_delay_ms"), release_times);
    stats(&format!("{label}_reported_end_error_ms"), end_errors);
    // Punctuation/case are normalized, but e.g. "408" vs spoken number
    // words can legitimately differ. Allow a small word/clip error budget.
    if n == 0
        || shape != n
        || cuts != 0
        || late != 0
        || raw_one != count
        || raw_early != 0
        || last != count
        || exact * 100 < 90 * n
        || edits * 100 > 5 * ref_words
    {
        return Err(format!(
            "{summary}; require correct segmentation, no cuts/late releases, one non-premature EOU and correct final word per span, >=90% exact clips and <=5% WER"
        ));
    }
    Ok(())
}

#[test]
fn offline_corpus() {
    let Some(pack) = std::env::var_os("WINDIVE_PHASE_B_PACK").map(PathBuf::from) else {
        eprintln!("Phase B PCM corpus not requested (WINDIVE_PHASE_B_PACK is unset)");
        return;
    };
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("isolated LOCALAPPDATA"));
    assert!(root.is_absolute(), "isolated LOCALAPPDATA must be absolute");
    assert_eq!(pack.parent(), Some(root.join("WinDive/Models").as_path()));
    let registry = crate::giga::registry::Registry::installed(&pack).expect("local signed ASR registry");
    assert!(
        pack.join("dictation").is_dir() && registry.data["profiles"]["dictation"]["head"] == "e2e_rnnt",
        "RNN-T assets required; do not fall back to CTC"
    );
    let start = Instant::now();
    let mut model = prepared(&pack, true).expect("load and prime GigaAM v4 RNN-T");
    println!("asr_load_prime_ms={:.2}", ms(start.elapsed()));
    let start = Instant::now();
    let edge = Edge::new().expect("load GigaEdge TTS");
    println!("edge_load_ms={:.2}", ms(start.elapsed()));
    let probe = "Сейчас выбран голос для чтения.";
    let (a, first, _) = render(&edge, TtsVoice::Female, probe);
    let (b, second, _) = render(&edge, TtsVoice::Female.next(), probe);
    let (again, third, _) = render(&edge, TtsVoice::Male.next(), probe);
    let (male_again, fourth, _) = render(&edge, TtsVoice::Female.next(), probe);
    let [a, b, a2, b2] = [&a, &b, &again, &male_again].map(|pcm| pitch(pcm));
    println!(
        "switch voice_1/voice_2/voice_1/voice_2 ttfa_ms={first:.2}/{second:.2}/{third:.2}/{fourth:.2} median_pitch_hz={a:.1}/{b:.1}/{a2:.1}/{b2:.1}"
    );
    let between = (a - b).abs().min((a2 - b2).abs());
    assert!(
        between > (a - a2).abs().max((b - b2).abs()),
        "voice switch pitch separation"
    );
    interrupt(&edge);
    let mut times = [Vec::new(), Vec::new()];
    let mut clips = Vec::new();
    for id in 0..CASES.len() {
        let voices = [TtsVoice::Female, TtsVoice::Male];
        for idx in [id % 2, 1 - id % 2] {
            clips.push(clip(id, &edge, voices[idx], &mut times[idx]));
        }
    }
    let [female, male] = times;
    stats("voice_1_warm_ttfa_ms", female);
    stats("voice_2_warm_ttfa_ms", male);
    drop(edge);
    let rnnt = replay(&mut model, &clips, "rnnt_dictation");
    drop(model);
    let start = Instant::now();
    let mut model = prepared(&pack, false).expect("load and prime GigaAM v4 CTC");
    println!("ctc_load_prime_ms={:.2}", ms(start.elapsed()));
    let ctc = replay(&mut model, &clips, "ctc_commands");
    let failures: Vec<_> = [rnnt, ctc].into_iter().filter_map(Result::err).collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    println!("phase_b_completed");
}
