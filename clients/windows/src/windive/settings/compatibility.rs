//! Synthetic profiles only. Each test owns its temporary Windows profile tree.
use super::*;
use routes::Routes;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let id = unsafe { windows::Win32::System::Com::CoCreateGuid().unwrap() };
        let root = env::temp_dir().join(format!("WinDive-settings-{id:?}"));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn legacy(path: &Path, doc: Value) {
    write_bytes(path, dpapi(doc.to_string().as_bytes(), true).unwrap()).unwrap();
}

#[test]
fn selector_provider_and_minimal_routes_survive_language_changes() {
    // 1.0.10, 1.0.12 and 1.0.13 used these same three serialized shapes.
    let fixture = Fixture::new();
    let root = &fixture.0;
    let selector = root.join(r"WinDive\active-v2.dpapi");
    let provider = api_path(root, GOOGLE).unwrap();
    let route = root
        .join(r"WinDive\routes-v3")
        .join(format!("{}.dpapi", sha256(GOOGLE.as_bytes()).unwrap()));
    let model = "gemini-4-hydrogen";
    legacy(
        &selector,
        json!({"endpoint":GOOGLE,"model":"","key":"","speech":"speech-fixture","light":false,"codex":false,"opencode":false,"opencode_model":""}),
    );
    legacy(
        &provider,
        json!({"endpoint":GOOGLE,"model":model,"key":"fixture","speech":"","codex":false,"opencode":false}),
    );
    legacy(
        &route,
        json!({
            "endpoint":GOOGLE, "native":true, "level":"minimal",
            "router":{"protocol":"google-decisions","base_url":routes::REST,"api_key":"","model_id":DECISION},
            "live":{"protocol":"google-live","base_url":routes::WS,"api_key":"","model_id":"gemini-4-live"}
        }),
    );
    let unchanged = |p: &Path| fs::read(p).unwrap();
    let original = (unchanged(&provider), unchanged(&route));
    let cfg = load_at(root);
    assert!(cfg.lang.is_none() && cfg.ui_lang.is_none() && !cfg.light);
    assert!(cfg.model == model && cfg.key == "fixture" && cfg.speech == "speech-fixture");
    let routes = Routes::load_at(root, &cfg).unwrap();
    assert!(routes.native && routes.level == "minimal");
    assert!(routes.live.resolved(&cfg).unwrap().key == cfg.key);
    assert!(profile_warning_at(root).is_none());
    save_languages_at(root, Some(Lang::En), Some(Lang::Ru)).unwrap();
    save_theme_at(root, true).unwrap();
    let cfg = load_at(root);
    assert!(cfg.lang == Some(Lang::Ru) && cfg.ui_lang == Some(Lang::En) && cfg.light);
    assert!(cfg.endpoint == GOOGLE && cfg.key == "fixture" && cfg.model == model);
    assert!(original == (unchanged(&provider), unchanged(&route)));
    assert!(active(root).unwrap().key.is_empty());
}

#[test]
fn legacy_asr_paths_are_replaced_without_touching_the_provider() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let selector = root.join(r"WinDive\active-v2.dpapi");
    let provider = api_path(root, GOOGLE).unwrap();
    legacy(&provider, json!({"endpoint":GOOGLE,"key":"fixture"}));
    let original = fs::read(&provider).unwrap();
    for path in [r"C:\retired\asr\model", "D:/retired/ASR/Model/", ""] {
        legacy(&selector, json!({"endpoint":GOOGLE,"speech":path}));
        let cfg = load_at(root);
        assert!(cfg.key == "fixture" && Path::new(&cfg.speech) == speech());
        save_languages_at(root, Some(Lang::Ru), None).unwrap();
        assert!(read(&selector).unwrap().speech == cfg.speech);
        assert!(fs::read(&provider).unwrap() == original);
    }
}

#[test]
fn optional_provider_and_routes_can_be_absent() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    assert!(profile_warning_at(root).is_none());
    let selector = root.join(r"WinDive\active-v2.dpapi");
    legacy(
        &selector,
        json!({"endpoint":ROUTER,"speech":"existing-pack","opencode":true,"opencode_model":"service/model"}),
    );
    let cfg = load_at(root);
    assert!(cfg.provider == Provider::OpenCode && cfg.opencode_model == "service/model");
    assert!(cfg.key.is_empty() && cfg.speech == "existing-pack");
    let routes = Routes::load_at(root, &cfg).unwrap();
    assert!(routes.router.protocol == "off" && routes.level == "low");
    assert!(routes.live.resolved(&cfg).is_err());
    assert!(profile_warning_at(root).is_none());
    assert!(!root.join(r"WinDive\routes-v3").exists());
    assert!(!root.join(r"WinDive\providers-v2").exists());
}

#[test]
fn empty_cloud_key_never_replaces_saved_provider() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let mut cfg = empty(GOOGLE);
    assert!(check_cloud_key(root, &cfg, true).is_err());
    assert!(check_cloud_key(root, &cfg, false).is_ok());
    save_at(root, &cfg).unwrap();
    assert!(check_cloud_key(root, &cfg, false).is_ok());
    cfg.key = "fixture".into();
    save_at(root, &cfg).unwrap();
    cfg.key.clear();
    assert!(save_at(root, &cfg).is_err());
    assert!(load_at(root).key == "fixture");
    cfg.endpoint = "http://127.0.0.1:1234/v1".into();
    assert!(check_cloud_key(root, &cfg, true).is_ok());
    assert!(save_at(root, &cfg).is_ok());
    assert!(read_api(root, GOOGLE).key == "fixture");
}

#[test]
fn invalid_profiles_report_errors_without_overwriting_or_switching() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let selector = root.join(r"WinDive\active-v2.dpapi");
    legacy(
        &root.join(r"WinDive\profile-v1.dpapi"),
        json!({"endpoint":OPENAI,"key":"earlier"}),
    );
    for raw in [b"invalid".to_vec(), dpapi(b"{}", true).unwrap()] {
        fs::write(&selector, &raw).unwrap();
        assert!(profile_warning_at(root).is_some());
        assert!(load_at(root).key.is_empty());
        assert!(save_languages_at(root, None, None).is_err());
        assert!(save_speech_at(root, Path::new("fixture")).is_err());
        assert!(save_theme_at(root, false).is_err());
        assert!(fs::read(&selector).unwrap() == raw);
    }
    legacy(&selector, json!({"endpoint":OPENAI}));
    legacy(
        &api_path(root, OPENAI).unwrap(),
        json!({"endpoint":ROUTER,"key":"mismatched"}),
    );
    assert!(profile_warning_at(root).is_some());
    assert!(load_at(root).key.is_empty());
    legacy(
        &api_path(root, OPENAI).unwrap(),
        json!({"endpoint":OPENAI,"key":"expected"}),
    );
    let route = root
        .join(r"WinDive\routes-v3")
        .join(format!("{}.dpapi", sha256(OPENAI.as_bytes()).unwrap()));
    legacy(&route, json!({"endpoint":ROUTER}));
    assert!(profile_warning_at(root).is_some());
    assert!(Routes::load_at(root, &load_at(root)).is_err());
}
