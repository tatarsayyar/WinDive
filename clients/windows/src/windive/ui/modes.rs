//! Route selection is a preference, never a rewrite of a stored credential.
use super::*;
use crate::settings::{self, GO, OPENAI, ROUTER, GOOGLE};
use std::sync::atomic::AtomicU8;

pub(super) const HOME_MODE:i32=153;
pub(super) const PREF_MODE:i32=154;
pub(super) const CUSTOM:i32=155;
pub(super) const FAST:i32=156;
pub(super) const ACCURATE:i32=157;
pub(super) const RU_FAST:i32=158;
pub(super) const LOCAL:i32=159;
pub(super) const CONFIGURE:i32=160;
static CURRENT:AtomicU8=AtomicU8::new(0);
thread_local! {
    static PANEL:Cell<bool>=const{Cell::new(false)};
    static SERVICES:RefCell<[bool;6]>=const{RefCell::new([false;6])};
}
const CLOUDS:[&str;4]=[GO, OPENAI, ROUTER, GOOGLE];

pub(super) fn restore() {
    CURRENT.store(settings::ui_route(),Ordering::Release);
}
fn selected()->i32{CUSTOM+i32::from(CURRENT.load(Ordering::Acquire))}
pub(super) fn manual()->bool{matches!(selected(),ACCURATE|RU_FAST)}
pub(super) fn offline()->bool{selected()==LOCAL}
pub(super) fn open()->bool{PANEL.get()}
pub(super) fn active(id:i32)->bool{id==selected()}
pub(super) fn close(){PANEL.set(false);}
pub(super) fn caption(id:i32)->&'static str {
    match id {
        FAST=>bi("Fast hybrid", "Быстрый гибрид"),
        ACCURATE=>bi("Best accuracy","Максимум точности"),
        RU_FAST=>bi("Fast RU", "Быстрый RU"),
        LOCAL=>bi("Offline", "Локально"),
        CUSTOM=>bi("My provider", "Мой провайдер"),
        CONFIGURE=>bi("Connections and keys", "Подключения и ключи"),
        PREF_MODE=>bi("Modes and status", "Режимы и статус"),
        _=>bi("Modes", "Режимы"),
    }
}
fn resolve(id:i32, base:&Settings, mut read:impl FnMut(&str)->Settings)->Result<Settings,String>{
    if id==CUSTOM {return Ok(base.clone());}
    if id==LOCAL {
        let mut cfg=base.clone();
        cfg.provider=Provider::Api;
        cfg.endpoint.clear();
        cfg.key.clear();
        cfg.model.clear();
        return Ok(cfg);
    }
    let endpoints:&[&str]=match id { FAST=>&[GO,OPENAI,ROUTER], ACCURATE=>&[OPENAI], _=>&[ROUTER] };
    for &endpoint in endpoints {
        let mut cfg=read(endpoint);
        if cfg.key.trim().is_empty() || cfg.provider!=Provider::Api || cfg.endpoint!=endpoint {continue;}
        cfg.model=match endpoint {
            GO=>settings::GO_MODELS[0], OPENAI=>"gpt-6.1-terra", _=>settings::DEFAULT_MODEL,
        }.to_owned();
        cfg.speech=base.speech.clone();
        cfg.lang=base.lang;
        cfg.ui_lang=base.ui_lang;
        cfg.light=base.light;
        return Ok(cfg);
    }
    let service=match id{ACCURATE=>"OpenAI", RU_FAST=>"RouterAI",_=>"OpenCode Go / OpenAI / RouterAI"};
    Err(format!("{} {service}. {}",bi("No key for", "Нет ключа"),bi("Add it under Connections and save.","Добавьте ключ в подключениях и сохраните.")))
}
pub(super) fn config(base:&Settings)->Result<Settings,String>{
    resolve(selected(),base,settings::for_endpoint)
}
pub(super) fn labels(hwnd:HWND){
    set(child(hwnd,HOME_MODE),&format!("{} · {}  ▾",caption(HOME_MODE),caption(selected())));
}
fn refresh(hwnd:HWND) {
    let mut present=[false;6];
    for (i,url) in CLOUDS.into_iter().enumerate(){
        present[i]=!settings::for_endpoint(url).key.is_empty();
    }
    let path=std::path::PathBuf::from(text(child(hwnd,SPEECH)));
    present[4]=crate::giga::registry::Registry::installed(&path).ok().is_some_and(|reg|{
        reg.rnnt().is_ok_and(|parts|parts.iter().all(|part|path.join("dictation").join(part).is_file()))
    });
    present[5]=crate::giga::edge::present();
    SERVICES.replace(present);
}
pub(super) fn show(hwnd:HWND){
    refresh(hwnd);
    PANEL.set(true);
    render_page(hwnd,PREFS.get());
    status(hwnd,bi("Choose a mode. Saved provider keys are kept separately.", "Выберите режим. Сохранённые ключи останутся на месте."),false);
}
pub(super) fn select(hwnd:HWND,id:i32){
    let base=settings(hwnd);
    let result=resolve(id,&base,settings::for_endpoint)
        .and_then(|cfg|settings::save_ui_route((id-CUSTOM) as u8).map(|_|cfg));
    match result {
        Ok(cfg)=>{
            CURRENT.store((id-CUSTOM) as u8,Ordering::Release);
            CLOUD.set(!offline() && crate::drive::ai_configured(&cfg));
            close();
            render_page(hwnd,PREFS.get());
            let msg=if offline() {bi("Offline. Local commands and dictation only.", "Офлайн. Только локальные команды и диктовка.")}
                else {caption(id)};
            status(hwnd,msg,false);
        }
        Err(err)=>status(hwnd,&err,true),
    }
}
pub(super) fn service(url:&str,key:bool)->String {
    if !key {return bi("No key","Нет ключа").to_owned();}
    if let Some(ms)=crate::brain::last_http_ms(url){
        format!("{} · {ms} {}",bi("Connected","Подключён"),bi("ms","мс"))
    }else{bi("Key saved","Ключ сохранён").to_owned()}
}
pub(super) fn draw(dc:HDC,p:Palette) {
    let line=|r:Area,s:&str,font,color|label(dc,rect(r),s,font,color,DT_SINGLELINE|DT_VCENTER);
    line([32,76,534,29],bi("Control mode","Режим управления"),2,p.ink);
    for (i,detail) in [
        bi("Recommended · Go Fast → Terra → RouterAI","Рекомендуем · Go Fast → Terra → RouterAI"),
        "OpenAI · GPT-6.1 Terra",
        "RouterAI · DeepSeek Flash",
        bi("GigaAM · no cloud requests for tasks","GigaAM · задачи без отправки в облако"),
    ].into_iter().enumerate(){line([237,111+i as i32*42,331,36],detail,0,p.muted);}
    rounded(dc,rect([32,283,534,1]),0,p.edge);
    line([32,289,534,26],bi("Connections and local speech","Подключения и речь"),2,p.ink);
    SERVICES.with_borrow(|available|{
        for (i,name) in ["OpenCode Go", "OpenAI", "RouterAI", "Google Gemini",
            bi("GigaAM v4 RNN-T · dictation","GigaAM v4 RNN-T · диктовка"),
            bi("GigaEdge TTS · spoken replies","GigaEdge TTS · озвучка")
        ].into_iter().enumerate(){
            let y=317+i as i32*24;
            let present=available[i];
            let state=if i<4 {service(CLOUDS[i],present)}
                else if present {bi("Installed","Установлено").to_owned()}
                else {bi("Not installed","Не установлено").to_owned()};
            rounded(dc,rect([34,y+9,7,7]),4,if present {p.red} else {p.edge});
            line([52,y,295,24],name,0,p.ink);
            label(dc,rect([353,y,213,24]),&state,0,p.muted,DT_SINGLELINE|DT_RIGHT|DT_VCENTER);
        }
    });
}

#[test]
fn routes_do_not_mutate_profiles_or_fall_back_to_cloud_in_offline_mode() {
    let base=Settings{model:"manual".into(),endpoint:String::new(),key:String::new(),speech:String::new(),
        provider:Provider::Api,opencode_model:String::new(),light:false,lang:None,ui_lang:None};
    let fake=|endpoint:&str|Settings{endpoint:endpoint.into(),key:"test".into(),provider:Provider::Api,..base.clone()};
    for (mode,endpoint) in [(FAST,GO),(ACCURATE,OPENAI),(RU_FAST,ROUTER)]{
        assert_eq!(resolve(mode,&base,fake).unwrap().endpoint,endpoint);
    }
    assert!(resolve(LOCAL,&base,|_|panic!()).unwrap().endpoint.is_empty());
    assert_eq!(resolve(CUSTOM,&base,|_|panic!()).unwrap().model,"manual");
    assert!(resolve(ACCURATE,&base,|_|base.clone()).is_err());
}

#[test]
fn mode_buttons_fit_work_area_at_fractional_dpi() {
    PANEL.set(true);
    let home=DPI.get();
    for dpi in [96,120,144,192] {
        DPI.set(dpi);
        let mut shown = Vec::<RECT>::new();
        for &(id, _, area) in CONTROLS {
            if !visible(id,true) {continue;}
            let [x,y,w,h]=control_bounds(id,area);
            // Secondary monitor to the left and above the primary monitor.
            let (l,t)=(px(x)-px(WIDTH),px(y)-px(HEIGHT));
            let bounds=RECT{left:l,top:t,right:l+px(w),bottom:t+px(h)};
            assert!(l>=-px(WIDTH) && t>=-px(HEIGHT) && bounds.right<=0 && bounds.bottom<=0);
            assert!(shown.iter().all(|b| bounds.right<=b.left || l>=b.right || bounds.bottom<=b.top || t>=b.bottom));
            shown.push(bounds);
        }
        assert_eq!(shown.len(),8);
    }
    DPI.set(home);
    close();
}
