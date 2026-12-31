//! Offline UI vocabulary. No provider access or profile I/O on hover.
use std::sync::{LazyLock, atomic::{AtomicU8, Ordering::Relaxed}};
#[link(name = "kernel32")]
unsafe extern "system" { fn GetUserDefaultUILanguage() -> u16; }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Lang { En, Ru, ZhCn, Hi, Es, PtBr, Fr, De, Ja, Ko }
use Lang::*;
pub const ALL: [Lang; 10] = [En, Ru, ZhCn, Hi, Es, PtBr, Fr, De, Ja, Ko];
impl Lang {
    pub fn english(self) -> &'static str {
        ["English","Russian","Simplified Chinese","Hindi","Spanish","Brazilian Portuguese","French","German","Japanese","Korean"][self as usize]
    }
    pub fn code(self) -> &'static str {
        ["en","ru","zh-CN","hi","es","pt-BR","fr","de","ja","ko"][self as usize]
    }
    pub fn name(self) -> &'static str {
        ["English","Русский","简体中文","हिन्दी","Español","Português","Français","Deutsch","日本語","한국어"][self as usize]
    }
    pub fn parse(code: &str) -> Option<Self> {
        ALL.into_iter().find(|l| l.code().eq_ignore_ascii_case(code))
    }
}
fn primary(id: u16) -> Lang {
    match id & 0x3ff { 0x19 => Ru, 4 => ZhCn, 0x39 => Hi, 10 => Es, 22 => PtBr, 12 => Fr, 7 => De, 17 => Ja, 18 => Ko, _ => En }
}
pub fn detect_system() -> Lang { primary(unsafe { GetUserDefaultUILanguage() }) }
static SYSTEM: LazyLock<Lang> = LazyLock::new(detect_system);
static UI: AtomicU8 = AtomicU8::new(255);
static HINTS: AtomicU8 = AtomicU8::new(255);
pub fn select(ui: Option<Lang>, lang: Option<Lang>) {
    UI.store(ui.map_or(255, |l| l as u8), Relaxed);
    HINTS.store(lang.map_or(255, |l| l as u8), Relaxed);
}
pub fn preferred() -> Option<Lang> { ALL.get(HINTS.load(Relaxed) as usize).copied() }
pub fn interface() -> Option<Lang> { ALL.get(UI.load(Relaxed) as usize).copied() }
pub fn hints() -> Lang { preferred().unwrap_or_else(|| *SYSTEM) }
pub fn ui() -> Lang { if interface().unwrap_or_else(|| *SYSTEM) == Ru { Ru } else { En } }
pub fn bi<'a>(en: &'a str, ru: &'a str) -> &'a str { if ui() == Ru { ru } else { en } }

macro_rules! vocabulary {
    ($($key:ident => $row:expr,)+) => {
        #[derive(Clone, Copy, Debug)]
        #[repr(u8)]
        pub enum Key { $($key,)+ }
        static WORDS: &[[&str; 10]] = &[$($row,)+];
    }
}
#[rustfmt::skip]
vocabulary! {
    Start => ["Voice control","Управлять голосом","语音控制","आवाज़ से नियंत्रण","Control por voz","Controle por voz","Commande vocale","Sprachsteuerung","音声操作","음성 제어"],
    Stop => ["Stop","Стоп","停止","रोकें","Detener","Parar","Arrêter","Stopp","停止","중지"],
    Pause => ["Paused","Пауза","已暂停","विराम","En pausa","Em pausa","En pause","Pausiert","一時停止","일시 정지"],
    Settings => ["Settings","Настройки","设置","सेटिंग","Ajustes","Configurações","Réglages","Einstellungen","設定","설정"],
    Listening => ["Listening…","Слушаю…","正在聆听…","सुन रहा हूँ…","Escuchando…","Ouvindo…","J’écoute…","Ich höre zu…","聞き取り中…","듣는 중…"],
    Analyzing => ["Analyzing…","Анализирую…","正在分析…","विश्लेषण जारी है…","Analizando…","Analisando…","Analyse en cours…","Analyse läuft…","分析中…","분석 중…"],
    Done => ["Done","Готово","已完成","हो गया","Hecho","Concluído","Terminé","Fertig","完了","완료"],
    BadKey => ["Check your API key.","Проверьте ключ API.","请检查 API 密钥。","API कुंजी जाँचें।","Revisa tu clave de API.","Verifique a chave de API.","Vérifiez la clé API.","API-Schlüssel prüfen.","API キーを確認してください。","API 키를 확인하세요."],
    Quota => ["Provider limit reached.","Исчерпан лимит провайдера.","已达服务商限额。","सेवा की सीमा पूरी हो गई।","Límite del proveedor alcanzado.","Limite do provedor atingido.","Limite du fournisseur atteinte.","Anbieterlimit erreicht.","利用上限に達しました。","제공업체 한도에 도달했습니다."],
    NoMic => ["Microphone unavailable.","Микрофон недоступен.","麦克风不可用。","माइक्रोफ़ोन उपलब्ध नहीं है।","Micrófono no disponible.","Microfone indisponível.","Microphone indisponible.","Mikrofon nicht verfügbar.","マイクを使用できません。","마이크를 사용할 수 없습니다."],
    Dictate => ["Dictate text","Диктовать текст","听写文本","बोलकर लिखें","Dictar texto","Ditar texto","Dicter du texte","Text diktieren","音声入力","텍스트 받아쓰기"],
    Run => ["Run","Выполнить","执行","चलाएँ","Ejecutar","Executar","Exécuter","Ausführen","実行","실행"],
    Save => ["Save","Сохранить","保存","सहेजें","Guardar","Salvar","Enregistrer","Speichern","保存","저장"],
    Back => ["Back","Назад","返回","वापस","Volver","Voltar","Retour","Zurück","戻る","뒤로"],
    Exit => ["Quit","Выйти","退出","बाहर निकलें","Salir","Sair","Quitter","Beenden","終了","종료"],
    Test => ["Test model","Проверить модель","测试模型","मॉडल जाँचें","Probar modelo","Testar modelo","Tester le modèle","Modell testen","モデルをテスト","모델 테스트"],
    Update => ["Check for updates","Проверить сейчас","检查更新","अपडेट जाँचें","Buscar actualizaciones","Verificar atualizações","Rechercher des mises à jour","Updates suchen","更新を確認","업데이트 확인"],
    Ready => ["Ready","Готов к работе","就绪","तैयार","Listo","Pronto","Prêt","Bereit","準備完了","준비됨"],
    Here => ["Here","Здесь","这里","यहाँ","Aquí","Aqui","Ici","Hier","ここ","여기"],
}
pub fn tr(lang: Lang, key: Key) -> &'static str {
    let row = &WORDS[key as usize];
    let s = row[lang as usize];
    if s.is_empty() { row[0] } else { s }
}
pub fn hint(key: Key) -> &'static str { tr(hints(), key) }

#[test]
fn complete_offline_vocabulary() {
    assert_eq!(ALL.len(), 10);
    for l in ALL { assert_eq!(Lang::parse(l.code()), Some(l)); }
    for row in WORDS.iter() {
        for s in row {
            assert!(!s.trim().is_empty());
            assert!(!s.chars().any(|c| matches!(c as u32, 0x590..=0x8ff|0x200e..=0x200f|0x202a..=0x202e|0x2066..=0x2069|0xfb1d..=0xfdff|0xfe70..=0xfeff)));
        }
    }
    assert_eq!(primary(0x419), Ru);
    assert_eq!(primary(0x804), ZhCn);
    assert_eq!(primary(0x401), En);
}
