use super::*;
use std::{
    fs,
    process::Command,
    sync::{Arc, Barrier},
};

// A child process redirects production scratch as well as the fixture file.
pub(super) fn isolated(test: &str) -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("WINDIVE_MEMORY_FIXTURE") {
        assert_eq!(Some(root.clone()), std::env::var_os("LOCALAPPDATA"));
        return Some(PathBuf::from(root).join("memory.json"));
    }
    let id = unsafe { windows::Win32::System::Com::CoCreateGuid().unwrap() };
    let root = std::env::temp_dir().join(format!("windive-memory-stress-{id:?}"));
    fs::create_dir(&root).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("LOCALAPPDATA", &root)
        .env("TEMP", &root)
        .env("TMP", &root)
        .env("WINDIVE_MEMORY_FIXTURE", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("running 1 test") && stdout.contains("1 passed; 0 failed"),
        "{}\n{}",
        stdout,
        String::from_utf8_lossy(&output.stderr)
    );
    print!("{}", String::from_utf8_lossy(&output.stdout));
    None
}

#[test]
fn regression_duplicate_prunes_disk() {
    let Some(path) = isolated("memory::stress::regression_duplicate_prunes_disk") else {
        return;
    };
    let a = safe_law("не нажимать кнопку alpha").unwrap();
    let b = safe_law("не нажимать кнопку beta").unwrap();
    let mut s = State {
        saved: Saved {
            laws: vec![(a.clone(), 100), (b.clone(), 101)],
            ..Saved::default()
        },
        blocked: false,
    };
    persist_at(&s.saved, &path).unwrap();
    remember_law_locked(&mut s, b, LAW_TTL + 100, |s, saved| {
        commit_with(s, saved, |v| persist_at(v, &path))
    })
    .unwrap();
    let disk = Saved::decode(&fs::read(&path).unwrap(), 101).unwrap();
    assert!(
        !disk.laws.iter().any(|(law, _)| law == &a),
        "expired rule resurrected after clock rollback"
    );
}

#[test]
fn regression_extreme_position() {
    let Some(path) = isolated("memory::stress::regression_extreme_position") else {
        return;
    };
    let current = AtomicU64::new(0);
    let mut s = State::default();
    assert!(
        set_position_with(&mut s, (i32::MIN, i32::MAX), 0, &current, |s, saved| commit_with(
            s,
            saved,
            |v| persist_at(v, &path)
        ))
        .is_err()
    );
    for coords in [
        "[-2147483648,2147483647]",
        "[2147483648,-2147483649]",
        "[-9223372036854775808,0]",
    ] {
        fs::write(&path, format!("{{\"position\":{coords},\"voice\":\"voice_2\"}}")).unwrap();
        let loaded = load_at(&path, 1);
        assert_eq!(loaded.saved.position, None);
        assert_eq!(loaded.saved.voice, Some(TtsVoice::Male));
        assert_eq!(Saved::decode(&fs::read(&path).unwrap(), 1).unwrap().position, None);
    }
}

fn random(n: &mut u64) -> u64 {
    *n ^= *n << 13;
    *n ^= *n >> 7;
    *n ^= *n << 17;
    *n
}
fn save(s: &mut State, saved: Saved, path: &Path) -> Result<(), String> {
    commit_with(s, saved, |v| persist_at(v, path))
}
fn reset_fixture(s: &mut State, generation: &AtomicU64, path: &Path) {
    reset_locked(s, generation, |v| persist_at(v, path)).unwrap();
}
fn model_prune(model: &mut Saved, clock: u64) {
    model.laws.retain(|(_, at)| *at <= clock && clock - *at < LAW_TTL);
}

#[test]
fn seeded_file_operations() {
    let Some(path) = isolated("memory::stress::seeded_file_operations") else {
        return;
    };
    let seeds = [
        0x123456789abcdefu64,
        0xdeadbeefcafe1234,
        0x9e3779b97f4a7c15,
        0x74746c7265736574,
    ];
    let mut counts = [0u32; 10];
    let mut high = 0;
    for seed in seeds {
        let mut rng = seed;
        let mut clock = LAW_TTL * 2;
        let generation = AtomicU64::new(0);
        let mut s = State::default();
        reset_fixture(&mut s, &generation, &path);
        let mut model = Saved {
            voice: Some(TtsVoice::Female),
            ..Saved::default()
        };
        for step in 0..600 {
            let op = (random(&mut rng) % 10) as usize;
            counts[op] += 1;
            match op {
                0 | 1 => {
                    let text = safe_law(&format!("не нажимать кнопку item{}", random(&mut rng) % 12)).unwrap();
                    model_prune(&mut model, clock);
                    if !model.laws.iter().any(|(old, _)| old == &text) {
                        if model.laws.len() == MAX_LAWS {
                            model.laws.remove(0);
                        }
                        model.laws.push((text.clone(), clock));
                    }
                    remember_law_locked(&mut s, text, clock, |s, v| save(s, v, &path)).unwrap();
                }
                2 => {
                    model_prune(&mut model, clock);
                    let got = laws_locked(&mut s, clock, |v| persist_at(v, &path));
                    assert_eq!(got, model.laws.iter().map(|(v, _)| v.clone()).collect::<Vec<_>>());
                }
                3 => {
                    let positions = [
                        (0, 0),
                        (-2000, 1500),
                        (MAX_POSITION, -MAX_POSITION),
                        (i32::MIN, 0),
                        (0, i32::MAX),
                        (MAX_POSITION + 1, 0),
                    ];
                    let p = positions[(random(&mut rng) as usize) % positions.len()];
                    let valid = p.0.unsigned_abs() <= MAX_POSITION as u32 && p.1.unsigned_abs() <= MAX_POSITION as u32;
                    let result =
                        set_position_with(&mut s, p, generation.load(Ordering::Acquire), &generation, |s, v| {
                            save(s, v, &path)
                        });
                    assert_eq!(result.is_ok(), valid);
                    if valid {
                        model.position = Some(p);
                    }
                }
                4 => {
                    let voice = if random(&mut rng) & 1 == 0 {
                        TtsVoice::Female
                    } else {
                        TtsVoice::Male
                    };
                    set_voice_with(
                        &mut s,
                        voice,
                        generation.load(Ordering::Acquire),
                        &generation,
                        |s, v| save(s, v, &path),
                    )
                    .unwrap();
                    model.voice = Some(voice);
                }
                5 => {
                    let stale = generation.load(Ordering::Acquire);
                    reset_fixture(&mut s, &generation, &path);
                    model = Saved {
                        voice: Some(TtsVoice::Female),
                        ..Saved::default()
                    };
                    assert!(set_position_with(&mut s, (1, 2), stale, &generation, |s, v| save(s, v, &path)).is_err());
                    assert!(
                        set_voice_with(&mut s, TtsVoice::Male, stale, &generation, |s, v| save(s, v, &path)).is_err()
                    );
                }
                6 => {
                    clock += LAW_TTL / 3;
                    model_prune(&mut model, clock);
                    laws_locked(&mut s, clock, |v| persist_at(v, &path));
                }
                7 => {
                    model_prune(&mut model, clock);
                    s = load_at(&path, clock);
                    assert!(!s.blocked);
                }
                8 => {
                    let bytes = if random(&mut rng) & 1 == 0 {
                        b"{\"laws\":[".to_vec()
                    } else {
                        vec![b'x'; 32769]
                    };
                    fs::write(&path, &bytes).unwrap();
                    s = load_at(&path, clock);
                    assert!(s.blocked);
                    assert!(
                        set_position_with(
                            &mut s,
                            (0, 0),
                            generation.load(Ordering::Acquire),
                            &generation,
                            |s, v| save(s, v, &path)
                        )
                        .is_err()
                    );
                    assert_eq!(fs::read(&path).unwrap(), bytes);
                    reset_fixture(&mut s, &generation, &path);
                    model = Saved {
                        voice: Some(TtsVoice::Female),
                        ..Saved::default()
                    };
                }
                _ => {
                    assert_eq!(
                        voice_locked(&mut s, None, |s, v| save(s, v, &path)).0,
                        model.voice.unwrap_or(TtsVoice::Female)
                    );
                }
            }
            let bytes = fs::read(&path).unwrap();
            high = high.max(bytes.len());
            assert!(bytes.len() < 32768, "seed={seed:x} step={step} len={}", bytes.len());
            assert_eq!(s.saved.json(), model.json(), "seed={seed:x} step={step} op={op}");
            assert_eq!(
                Saved::decode(&bytes, clock).unwrap().json(),
                model.json(),
                "disk seed={seed:x} step={step} op={op}"
            );
        }
        println!("seed={seed:016x} operations=600 passed");
    }
    assert!(counts.iter().all(|n| *n > 100), "{counts:?}");
    println!("operations=2400 by_kind={counts:?} recovered_max_bytes={high} limit=32767");
}

#[test]
fn file_limits_and_corruption_fail_closed() {
    let Some(path) = isolated("memory::stress::file_limits_and_corruption_fail_closed") else {
        return;
    };
    let mut padded = br#"{"voice":"voice_2"}"#.to_vec();
    padded.resize(MAX_FILE as usize, b' ');
    fs::write(&path, &padded).unwrap();
    let mut s = load_at(&path, 100);
    assert!(!s.blocked);
    assert_eq!(s.saved.voice, Some(TtsVoice::Male));
    assert!(fs::metadata(&path).unwrap().len() < 32768);
    let generation = AtomicU64::new(0);
    let corrupt = [
        Vec::new(),
        b"{\"laws\":[".to_vec(),
        vec![0xff],
        br#"{"voice":"bad"}"#.to_vec(),
        br#"{"laws":[["x","bad"]]}"#.to_vec(),
        {
            let mut v = padded.clone();
            v.push(b' ');
            v
        },
    ];
    for bytes in corrupt {
        fs::write(&path, &bytes).unwrap();
        s = load_at(&path, 100);
        assert!(s.blocked);
        assert_eq!(
            voice_locked(&mut s, Some(TtsVoice::Male), |s, v| save(s, v, &path)),
            (TtsVoice::Female, false)
        );
        assert!(
            remember_law_locked(
                &mut s,
                safe_law("не нажимать кнопку alpha").unwrap(),
                100,
                |s, v| save(s, v, &path)
            )
            .is_err()
        );
        assert!(
            set_position_with(
                &mut s,
                (1, 2),
                generation.load(Ordering::Acquire),
                &generation,
                |s, v| save(s, v, &path)
            )
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        reset_fixture(&mut s, &generation, &path);
        assert!(!load_at(&path, 100).blocked);
    }
    let old = fs::read(&path).unwrap();
    let oversized = Saved {
        laws: vec![("x".repeat(32768), 100)],
        ..Saved::default()
    };
    assert!(persist_at(&oversized, &path).is_err());
    assert_eq!(fs::read(&path).unwrap(), old);
}

#[test]
fn ttl_boundaries_eviction_and_write_failures() {
    let Some(path) = isolated("memory::stress::ttl_boundaries_eviction_and_write_failures") else {
        return;
    };
    let mut s = State::default();
    let first = safe_law("не нажимать кнопку item0").unwrap();
    for n in 0..=MAX_LAWS {
        let rule = safe_law(&format!("не нажимать кнопку item{n}")).unwrap();
        remember_law_locked(&mut s, rule, 100, |s, v| save(s, v, &path)).unwrap();
    }
    assert_eq!(s.saved.laws.len(), MAX_LAWS);
    assert!(!s.saved.laws.iter().any(|(v, _)| v == &first));
    let duplicate = s.saved.laws[0].0.clone();
    remember_law_locked(&mut s, duplicate, 101, |_, _| panic!("duplicate wrote")).unwrap();
    assert_eq!(
        laws_locked(&mut s, 100 + LAW_TTL - 1, |_| panic!("early expiry")).len(),
        MAX_LAWS
    );
    assert!(laws_locked(&mut s, 100 + LAW_TTL, |v| persist_at(v, &path)).is_empty());
    assert!(Saved::decode(&fs::read(&path).unwrap(), 100).unwrap().laws.is_empty());
    remember_law_locked(&mut s, first.clone(), 100, |s, v| save(s, v, &path)).unwrap();
    assert!(laws_locked(&mut s, 99, |_| Err(ERROR.into())).is_empty());
    assert!(s.blocked);
    assert!(remember_law_locked(&mut s, first, 99, |_, _| panic!("blocked wrote")).is_err());
}

#[test]
fn failed_reset_invalidates_delayed_bubble_and_voice() {
    let current = AtomicU64::new(7);
    let mut s = State {
        saved: Saved {
            position: Some((10, 20)),
            voice: Some(TtsVoice::Male),
            ..Saved::default()
        },
        blocked: false,
    };
    assert!(reset_locked(&mut s, &current, |_| Err(ERROR.into())).is_err());
    assert_eq!(current.load(Ordering::Acquire), 8);
    assert!(s.blocked && s.saved.position.is_none());
    assert!(set_position_with(&mut s, (10, 20), 7, &current, |_, _| panic!("stale bubble wrote")).is_err());
    assert!(set_voice_with(&mut s, TtsVoice::Male, 7, &current, |_, _| panic!("stale voice wrote")).is_err());
    assert!(
        set_position_with(&mut s, (1, 2), 8, &current, |s, v| commit_with(s, v, |_| panic!(
            "blocked wrote"
        )))
        .is_err()
    );
    reset_locked(&mut s, &current, |_| Ok(())).unwrap();
    assert!(!s.blocked);
    assert!(set_position_with(&mut s, (10, 20), 8, &current, |_, _| panic!("stale bubble wrote")).is_err());
    set_position_with(&mut s, (MAX_POSITION, -MAX_POSITION), 9, &current, |s, v| {
        commit_with(s, v, |_| Ok(()))
    })
    .unwrap();
    set_position_with(&mut s, (MAX_POSITION, -MAX_POSITION), 9, &current, |_, _| {
        panic!("no-op wrote")
    })
    .unwrap();
    set_voice_with(&mut s, TtsVoice::Female, 9, &current, |_, _| panic!("no-op wrote")).unwrap();
}

#[test]
fn seeded_session_operations() {
    let mut memory = Memory::default();
    let mut model = VecDeque::new();
    for step in 0..2048 {
        match step % 8 {
            0..=3 => {
                let task = format!("question {step}");
                let result = format!("answer {step}");
                if step % 2 == 0 {
                    memory.remember(&task, "", &result);
                } else {
                    memory.remember_live(&task, "", &result);
                }
                if model.len() == MAX_TURNS {
                    model.pop_front();
                }
                model.push_back(json!({"user":task,"result":result}));
            }
            4 => memory.remember("marker here", "marker", "done"),
            5 => memory.remember_live("question", "", "password example"),
            6 => {
                let at = Instant::now();
                for (time, _) in &mut memory.entries {
                    *time = at;
                }
                assert!(memory.snapshot_at(at + TURN_TTL).is_empty());
                memory.prune(at + TURN_TTL);
                model.clear();
            }
            _ => {
                let mut stale = Memory {
                    entries: memory.entries.clone(),
                    generation: generation().wrapping_sub(1),
                };
                assert!(stale.snapshot().is_empty());
                stale.remember("late", "", "done");
                assert!(stale.entries.is_empty());
            }
        }
        assert_eq!(
            memory.snapshot(),
            model.iter().cloned().collect::<Vec<_>>(),
            "step {step}"
        );
        let expected: Vec<_> = model
            .iter()
            .filter(|v| !v["user"].as_str().unwrap().contains("question 1"))
            .cloned()
            .collect();
        assert_eq!(
            memory.live_snapshot("question 1"),
            expected[expected.len().saturating_sub(4)..],
            "step {step}"
        );
    }
    println!("session operations=2048 passed");
}

#[test]
fn concurrent_files_and_stale_updates() {
    let Some(path) = isolated("memory::stress::concurrent_files_and_stale_updates") else {
        return;
    };
    let shared = Arc::new((Mutex::new(State::default()), AtomicU64::new(0)));
    reset_fixture(&mut shared.0.lock().unwrap(), &shared.1, &path);
    let stale = shared.1.load(Ordering::Acquire);
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        let shared = &shared;
        let path = &path;
        let barrier = &barrier;
        scope.spawn(move || {
            reset_fixture(&mut shared.0.lock().unwrap(), &shared.1, path);
            barrier.wait();
        });
        barrier.wait();
        let mut s = shared.0.lock().unwrap();
        assert!(set_position_with(&mut s, (7, 8), stale, &shared.1, |s, v| save(s, v, path)).is_err());
        assert!(set_voice_with(&mut s, TtsVoice::Male, stale, &shared.1, |s, v| save(s, v, path)).is_err());
    });
    let start = Arc::new(Barrier::new(5));
    std::thread::scope(|scope| {
        for id in 0..4 {
            let shared = &shared;
            let path = &path;
            let start = &start;
            scope.spawn(move || {
                let mut rng = 0x9e3779b97f4a7c15u64 ^ (id + 1);
                start.wait();
                for step in 0..160 {
                    let op = random(&mut rng) % 4;
                    let mut s = shared.0.lock().unwrap();
                    let generation = shared.1.load(Ordering::Acquire);
                    match op {
                        0 => reset_fixture(&mut s, &shared.1, path),
                        1 => set_voice_with(
                            &mut s,
                            if step & 1 == 0 {
                                TtsVoice::Male
                            } else {
                                TtsVoice::Female
                            },
                            generation,
                            &shared.1,
                            |s, v| save(s, v, path),
                        )
                        .unwrap(),
                        _ => set_position_with(&mut s, (id as i32, step), generation, &shared.1, |s, v| {
                            save(s, v, path)
                        })
                        .unwrap(),
                    }
                }
            });
        }
        let path = &path;
        let start = &start;
        scope.spawn(move || {
            start.wait();
            for _ in 0..1000 {
                let bytes = fs::read(path).unwrap();
                assert!(bytes.len() < 32768);
                assert!(Saved::decode(&bytes, now()).is_some());
                std::thread::yield_now();
            }
        });
    });
    let s = shared.0.lock().unwrap();
    assert_eq!(load_at(&path, now()).saved.json(), s.saved.json());
    println!("concurrent seeds=9e3779b97f4a7c14..17 writers=640 reads=1000 stale=2 passed");
}
