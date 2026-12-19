//! Offline UI vocabulary. No provider access or profile I/O on hover.
use std::sync::{
    LazyLock,
    atomic::{AtomicU8, Ordering::Relaxed},
};
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Lang {
    En,
    Ru,
    ZhCn,
    Hi,
    Es,
    PtBr,
    Fr,
    De,
    Ja,
    Ko,
}
use Lang::*;
pub const ALL: [Lang; 10] = [En, Ru, ZhCn, Hi, Es, PtBr, Fr, De, Ja, Ko];
impl Lang {
    pub fn english(self) -> &'static str {
        [
            "English",
            "Russian",
            "Simplified Chinese",
            "Hindi",
            "Spanish",
            "Brazilian Portuguese",
            "French",
            "German",
            "Japanese",
            "Korean",
        ][self as usize]
    }
    pub fn code(self) -> &'static str {
        ["en", "ru", "zh-CN", "hi", "es", "pt-BR", "fr", "de", "ja", "ko"][self as usize]
    }
    pub fn name(self) -> &'static str {
        [
            "English",
            "Русский",
            "简体中文",
            "हिन्दी",
            "Español",
            "Português",
            "Français",
            "Deutsch",
            "日本語",
            "한국어",
        ][self as usize]
    }
    pub fn parse(code: &str) -> Option<Self> {
        ALL.into_iter().find(|l| l.code().eq_ignore_ascii_case(code))
    }
}
fn primary(id: u16) -> Lang {
    match id & 0x3ff {
        0x19 => Ru,
        4 => ZhCn,
        0x39 => Hi,
        10 => Es,
        22 => PtBr,
        12 => Fr,
        7 => De,
        17 => Ja,
        18 => Ko,
        _ => En,
    }
}
pub fn detect_system() -> Lang {
    primary(unsafe { GetUserDefaultUILanguage() })
}
static SYSTEM: LazyLock<Lang> = LazyLock::new(detect_system);
// Both selectors are one byte each; Auto is outside the language table.
static UI: AtomicU8 = AtomicU8::new(255);
static HINTS: AtomicU8 = AtomicU8::new(255);
pub fn select(ui: Option<Lang>, lang: Option<Lang>) {
    UI.store(ui.map_or(255, |l| l as u8), Relaxed);
    HINTS.store(lang.map_or(255, |l| l as u8), Relaxed);
}
pub fn preferred() -> Option<Lang> {
    ALL.get(HINTS.load(Relaxed) as usize).copied()
}
pub fn interface() -> Option<Lang> {
    ALL.get(UI.load(Relaxed) as usize).copied()
}
pub fn hints() -> Lang {
    preferred().unwrap_or_else(|| *SYSTEM)
}
pub fn ui() -> Lang {
    if interface().unwrap_or_else(|| *SYSTEM) == Ru {
        Ru
    } else {
        En
    }
}
pub fn bi<'a>(en: &'a str, ru: &'a str) -> &'a str {
    if ui() == Ru { ru } else { en }
}
// Derive keys and rows together so adding a translation cannot shift another key.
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
    Key => ["API key","Ключ API","API 密钥","API कुंजी","Clave de API","Chave de API","Clé API","API-Schlüssel","API キー","API 키"],
    Model => ["Model","Модель","模型","मॉडल","Modelo","Modelo","Modèle","Modell","モデル","모델"],
    Mic => ["Microphone","Микрофон","麦克风","माइक्रोफ़ोन","Micrófono","Microfone","Microphone","Mikrofon","マイク","마이크"],
    Live => ["Live WS conversation","Живой разговор","Live WS 实时对话","Live WS बातचीत","Conversación Live WS","Conversa Live WS","Conversation Live WS","Live-WS-Gespräch","Live WS 会話","Live WS 대화"],
    Language => ["Language","Язык","语言","भाषा","Idioma","Idioma","Langue","Sprache","言語","언어"],
    Listening => ["Listening…","Слушаю…","正在聆听…","सुन रहा हूँ…","Escuchando…","Ouvindo…","J’écoute…","Ich höre zu…","聞き取り中…","듣는 중…"],
    Analyzing => ["Analyzing…","Анализирую…","正在分析…","विश्लेषण जारी है…","Analizando…","Analisando…","Analyse en cours…","Analyse läuft…","分析中…","분석 중…"],
    Click => ["Clicking","Нажимаю","正在点击","क्लिक कर रहा हूँ","Pulsando","Clicando","Clic sur","Klicke auf","クリック中","클릭 중"],
    Focus => ["Selecting field","Выбираю поле","正在选择输入框","फ़ील्ड चुन रहा हूँ","Seleccionando campo","Selecionando campo","Sélection du champ","Wähle Feld","入力欄を選択中","입력란 선택 중"],
    Done => ["Done","Готово","已完成","हो गया","Hecho","Concluído","Terminé","Fertig","完了","완료"],
    Typing => ["Typing…","Ввожу текст…","正在输入…","लिख रहा हूँ…","Escribiendo…","Digitando…","Saisie…","Texteingabe…","入力中…","입력 중…"],
    Opening => ["Opening…","Открываю…","正在打开…","खोल रहा हूँ…","Abriendo…","Abrindo…","Ouverture…","Öffne…","開いています…","여는 중…"],
    Switching => ["Switching windows…","Переключаю окно…","正在切换窗口…","विंडो बदल रहा हूँ…","Cambiando de ventana…","Trocando de janela…","Changement de fenêtre…","Fensterwechsel…","ウィンドウ切替中…","창 전환 중…"],
    Scroll => ["Scrolling…","Прокручиваю…","正在滚动…","स्क्रॉल कर रहा हूँ…","Desplazando…","Rolando…","Défilement…","Scrolle…","スクロール中…","스크롤 중…"],
    Moving => ["Moving…","Перемещаю…","正在移动…","स्थान बदल रहा हूँ…","Moviendo…","Movendo…","Déplacement…","Verschiebe…","移動中…","이동 중…"],
    BadKey => ["Check your API key.","Проверьте ключ API.","请检查 API 密钥。","API कुंजी जाँचें।","Revisa tu clave de API.","Verifique a chave de API.","Vérifiez la clé API.","API-Schlüssel prüfen.","API キーを確認してください。","API 키를 확인하세요."],
    Quota => ["Provider limit reached.","Исчерпан лимит провайдера.","已达服务商限额。","सेवा की सीमा पूरी हो गई।","Límite del proveedor alcanzado.","Limite do provedor atingido.","Limite du fournisseur atteinte.","Anbieterlimit erreicht.","利用上限に達しました。","제공업체 한도에 도달했습니다."],
    NoMic => ["Microphone unavailable.","Микрофон недоступен.","麦克风不可用。","माइक्रोफ़ोन उपलब्ध नहीं है।","Micrófono no disponible.","Microfone indisponível.","Microphone indisponible.","Mikrofon nicht verfügbar.","マイクを使用できません。","마이크를 사용할 수 없습니다."],
    Speech => ["GigaAM is Russian only. For other languages use Live WS.","GigaAM для русского языка. Для других языков используйте Live WS.","GigaAM 仅支持俄语。其他语言请用 Live WS。","GigaAM केवल रूसी के लिए है। अन्य भाषाओं के लिए Live WS चुनें।","GigaAM solo admite ruso. Para otros idiomas usa Live WS.","GigaAM só aceita russo. Para outros idiomas, use Live WS.","GigaAM ne gère que le russe. Sinon, utilisez Live WS.","GigaAM erkennt nur Russisch. Sonst Live WS nutzen.","GigaAM はロシア語専用です。他の言語には Live WS を使ってください。","GigaAM은 러시아어 전용입니다. 다른 언어는 Live WS를 사용하세요."],
    Dictate => ["Dictate text","Диктовать текст","听写文本","बोलकर लिखें","Dictar texto","Ditar texto","Dicter du texte","Text diktieren","音声入力","텍스트 받아쓰기"],
    AI => ["AI commands","Команды с ИИ","AI 指令","AI निर्देश","Órdenes con IA","Comandos com IA","Commandes IA","KI-Befehle","AI コマンド","AI 명령"],
    Run => ["Run","Выполнить","执行","चलाएँ","Ejecutar","Executar","Exécuter","Ausführen","実行","실행"],
    Save => ["Save","Сохранить","保存","सहेजें","Guardar","Salvar","Enregistrer","Speichern","保存","저장"],
    Back => ["Back","Назад","返回","वापस","Volver","Voltar","Retour","Zurück","戻る","뒤로"],
    Next => ["Next","Далее","下一步","आगे","Siguiente","Avançar","Suivant","Weiter","次へ","다음"],
    Exit => ["Quit","Выйти","退出","बाहर निकलें","Salir","Sair","Quitter","Beenden","終了","종료"],
    Setup => ["Setup and tray","Установка и значок","安装和托盘","सेटअप और ट्रे","Instalación y bandeja","Instalação e bandeja","Installation et icône","Installation und Symbol","インストールとトレイ","설치 및 트레이"],
    Theme => ["Switch light or dark theme","Сменить тему","切换明暗主题","थीम बदलें","Cambiar tema","Trocar tema","Changer de thème","Design wechseln","テーマを切り替え","테마 변경"],
    Test => ["Test model","Проверить модель","测试模型","मॉडल जाँचें","Probar modelo","Testar modelo","Tester le modèle","Modell testen","モデルをテスト","모델 테스트"],
    Update => ["Check for updates","Проверить сейчас","检查更新","अपडेट जाँचें","Buscar actualizaciones","Verificar atualizações","Rechercher des mises à jour","Updates suchen","更新を確認","업데이트 확인"],
    Choose => ["Select a provider","Выбрать провайдера","选择服务商","प्रदाता चुनें","Elegir proveedor","Escolher provedor","Choisir le fournisseur","Anbieter auswählen","プロバイダーを選択","제공업체 선택"],
    Find => ["Browse models","Найти и выбрать","浏览模型","मॉडल खोजें","Buscar modelos","Buscar modelos","Parcourir les modèles","Modelle suchen","モデルを探す","모델 찾기"],
    Routes => ["Connections","Три контура","连接设置","कनेक्शन","Conexiones","Conexões","Connexions","Verbindungen","接続","연결"],
    Voice => ["Download spoken replies","Скачать голосовые ответы","下载语音回复","आवाज़ में जवाब डाउनलोड करें","Descargar voz","Baixar voz","Télécharger la voix","Sprachausgabe laden","音声応答をダウンロード","음성 응답 다운로드"],
    Folder => ["Open model folder","Открыть папку модели","打开模型文件夹","मॉडल फ़ोल्डर खोलें","Abrir carpeta del modelo","Abrir pasta do modelo","Ouvrir le dossier du modèle","Modellordner öffnen","モデルフォルダーを開く","모델 폴더 열기"],
    Install => ["Install WinDive","Установить WinDive","安装 WinDive","WinDive इंस्टॉल करें","Instalar WinDive","Instalar WinDive","Installer WinDive","WinDive installieren","WinDive をインストール","WinDive 설치"],
    Tray => ["Taskbar settings","Настройки панели задач","任务栏设置","टास्कबार सेटिंग","Ajustes de barra de tareas","Configurações da barra de tarefas","Paramètres de la barre des tâches","Taskleisteneinstellungen","タスクバーの設定","작업 표시줄 설정"],
    Cancel => ["Cancel download","Отменить загрузку","取消下载","डाउनलोड रद्द करें","Cancelar descarga","Cancelar download","Annuler le téléchargement","Download abbrechen","ダウンロードを中止","다운로드 취소"],
    Task => ["Type a command, then select Run.","Введите команду и нажмите «Выполнить».","输入指令，然后选择执行。","निर्देश लिखें और चलाएँ चुनें।","Escribe una orden y pulsa Ejecutar.","Digite um comando e clique em Executar.","Saisissez une commande puis lancez-la.","Befehl eingeben und ausführen.","指示を入力し、実行を選択します。","명령을 입력하고 실행을 누르세요."],
    Address => ["Paste your provider’s API URL.","Вставьте адрес API провайдера.","粘贴服务商的 API 地址。","प्रदाता का API पता पेस्ट करें।","Pega la URL de la API.","Cole o endereço da API.","Collez l’adresse de l’API.","API-Adresse einfügen.","API の URL を貼り付けます。","API 주소를 붙여넣으세요."],
    KeyTip => ["Paste your own API key. Saved for this Windows user.","Вставьте свой ключ API. Он хранится в профиле Windows.","粘贴个人 API 密钥，仅保存在当前 Windows 用户下。","अपनी API कुंजी पेस्ट करें। यह आपके Windows खाते में रहेगी।","Pega tu clave de API. Se guarda en tu perfil de Windows.","Cole sua chave de API. Ela fica no perfil do Windows.","Collez votre clé API. Elle reste dans votre profil Windows.","Eigenen API-Schlüssel im Windows-Profil speichern.","API キーはこの Windows ユーザー用に保存されます。","API 키는 현재 Windows 사용자에게 저장됩니다."],
    Vision => ["Choose a model that understands images.","Выберите модель с поддержкой изображений.","选择支持图像的模型。","चित्र समझने वाला मॉडल चुनें।","Elige un modelo con visión.","Escolha um modelo com visão.","Choisissez un modèle qui accepte les images.","Modell mit Bilderkennung wählen.","画像対応モデルを選択します。","이미지를 지원하는 모델을 선택하세요."],
    Share => ["Live WS sends microphone audio and screen images to your provider.","Live WS передаёт звук микрофона и экран провайдеру.","Live WS 会将麦克风音频和屏幕图像发送给服务商。","Live WS आपकी आवाज़ और स्क्रीन सेवा को भेजता है।","Live WS envía audio y pantalla al proveedor.","Live WS envia áudio e tela ao provedor.","Live WS transmet le micro et l’écran au fournisseur.","Live WS sendet Mikrofonton und Bildschirm an den Anbieter.","Live WS はマイク音声と画面を送信します。","Live WS는 마이크 소리와 화면을 제공업체에 보냅니다."],
    Type => ["Voice commands while dictating in Type","Команды при диктовке в Type","在 Type 听写时使用语音指令","Type में बोलते समय निर्देश","Órdenes al dictar en Type","Comandos ao ditar no Type","Commandes pendant la dictée Type","Befehle beim Diktieren in Type","Type で音声入力中に操作","Type 받아쓰기 중 명령"],
    Login => ["Sign in with Codex","Войти через Codex","通过 Codex 登录","Codex से साइन इन करें","Iniciar sesión con Codex","Entrar com Codex","Connexion avec Codex","Mit Codex anmelden","Codex でログイン","Codex로 로그인"],
    Ready => ["Ready","Готов к работе","就绪","तैयार","Listo","Pronto","Prêt","Bereit","準備完了","준비됨"],
    StopTip => ["Stop the current session","Остановить сеанс","停止当前会话","सत्र रोकें","Detener la sesión","Parar sessão","Arrêter la session","Sitzung beenden","セッションを停止","세션 중지"],
    Prefs => ["Set up AI, speech and updates.","Настроить ИИ, речь и обновления.","设置 AI、语音和更新。","AI, आवाज़ और अपडेट सेट करें।","Configurar IA, voz y actualizaciones.","Configurar IA, voz e atualizações.","Régler l’IA, la voix et les mises à jour.","KI, Sprache und Updates einrichten.","AI、音声、更新の設定。","AI, 음성 및 업데이트 설정."],
    AiTip => ["Complex commands send a screenshot to your AI provider.","Для сложных команд снимок экрана передаётся провайдеру ИИ.","复杂指令会将屏幕截图发送给 AI 服务商。","जटिल निर्देशों के लिए स्क्रीनशॉट AI सेवा को जाता है।","Las tareas complejas envían una captura al proveedor.","Tarefas complexas enviam uma captura ao provedor.","Les tâches complexes envoient une capture au fournisseur.","Komplexe Aufgaben senden ein Bildschirmfoto an den Anbieter.","複雑な指示では画面を AI に送信します。","복잡한 명령은 AI 제공업체에 화면을 보냅니다."],
    Here => ["Here","Здесь","这里","यहाँ","Aquí","Aqui","Ici","Hier","ここ","여기"],
}
pub fn tr(lang: Lang, key: Key) -> &'static str {
    let row = &WORDS[key as usize];
    let s = row[lang as usize];
    if s.is_empty() { row[0] } else { s }
}
pub fn hint(key: Key) -> &'static str {
    tr(hints(), key)
}
#[test]
fn complete_offline_vocabulary() {
    assert_eq!(ALL.len(), 10);
    for l in ALL {
        assert_eq!(Lang::parse(l.code()), Some(l));
    }
    for row in WORDS.iter() {
        for s in row {
            assert!(!s.trim().is_empty());
            assert!(!s.chars().any(|c|matches!(c as u32,0x590..=0x8ff|0x200e..=0x200f|0x202a..=0x202e|0x2066..=0x2069|0xfb1d..=0xfdff|0xfe70..=0xfeff)));
        }
    }
    assert_eq!(primary(0x419), Ru);
    assert_eq!(primary(0x804), ZhCn);
    assert_eq!(primary(0x401), En);
}
