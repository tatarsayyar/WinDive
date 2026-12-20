//! Compose actual DIBs on a neutral background without reading desktop pixels.
use super::*;
use std::{os::windows::ffi::OsStrExt, time::Instant};
use windows::core::GUID;

fn bitmap(frame: &Surface) -> Option<Image> {
    let mut image = null_mut();
    unsafe {
        check(gp::GdipCreateBitmapFromScan0(
            frame.size.cx, frame.size.cy, frame.size.cx * 4, 0x000e200b,
            Some(frame.pixels), &mut image,
        ))?;
    }
    Some(Image(image))
}

pub(crate) fn draw(path: &std::path::Path) -> Option<()> {
    let _runtime = Runtime::start()?;
    let board = Surface::draw(1440, 896, |g| {
        let blit = |surface: &Surface, x, y| {
            let source=bitmap(surface)?;
            unsafe {check(gp::GdipDrawImageRectI(g.0,source.0.cast(),x,y,surface.size.cx,surface.size.cy))}
        };
        g.fill(&Path::rounded(-2.,-2.,1444.,900.,1.)?,0xff151619)?;
        let header=|text:&str,x:i32,y:i32,w:i32|g.label(Lang::Ru,text,gp::RectF{
            X:x as f32,Y:y as f32,Width:w as f32,Height:36.
        },19.,234);
        let work=RECT{left:0,top:0,right:440,bottom:215};
        for (i,(title,mark,label,age)) in [
            ("32 мс",Mark::Arrow(196,154),"Вот сюда · Поиск",32),
            ("112 мс",Mark::Arrow(196,154),"Вот сюда · Поиск",112),
            ("304 мс",Mark::Arrow(196,154),"Вот сюда · Поиск",304),
            ("Нажатие",Mark::Ring(220,146),"Нажимаю",304),
            ("Ввод",Mark::Rect([108,121,332,168]),"Ввожу адрес",304),
            ("Перетаскивание",Mark::Rect([136,103,304,188]),"Рисую / тяну",304),
        ].into_iter().enumerate() {
            let x=32+464*(i as i32%3);
            let y=28+292*(i as i32/3);
            header(title,x,y,440)?;
            let card=Path::rounded(x as f32,(y+50) as f32,440.,215.,18.)?;
            g.fill(&card,if i<3 {0xff40444e} else {0xffd9dce2})?;
            let (p,frame)=Surface::animated(mark,1.75,label,work,age)?;
            blit(&frame,x+p.x,y+50+p.y)?;
        }
        for (i,(title,text)) in [("Задача","Ищу на Wikipedia…"),("Резервная модель","Уточняю через Terra…")].into_iter().enumerate(){
            let x=32+696*i as i32;
            header(title,x,617,672)?;
            g.fill(&Path::rounded(x as f32,670.,672.,194.,18.)?,0xff444751)?;
            let frame=Surface::bubble(text,Kind::Topic(Instant::now()),Lang::Ru,2.,650,1.,0.5)?;
            blit(&frame,x+(672-frame.size.cx)/2,767-frame.size.cy/2)?;
        }
        Some(())
    })?;
    let image=bitmap(&board)?;
    let name: Vec<u16>=path.as_os_str().encode_wide().chain([0]).collect();
    let png=GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
    unsafe {check(gp::GdipSaveImageToFile(image.0.cast(),PCWSTR(name.as_ptr()),&png,std::ptr::null()))}
}
