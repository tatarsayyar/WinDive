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
        let work=RECT{left:-468,top:-226,right:-28,bottom:-11};
        for (i,title) in ["Перелёт","Перетаскивание","Ход задачи"].into_iter().enumerate(){
            let x=32+464*i as i32;
            header(title,x,36,440)?;
            for row in [0,1] {
                let y=112+row*370;
                g.fill(&Path::rounded(x as f32,y as f32,440.,326.,20.)?,if row==0 {0xff434752}else{0xffe5e6ea})?;
                match i {
                    0=>{
                        let from=POINT{x:56,y:237};
                        let to=POINT{x:384,y:89};
                        for ms in [24,49,71,96,121] {
                            let (pt,frame)=Surface::flight(from,to,1.5,ms)?;
                            blit(&frame,x+pt.x,y+pt.y)?;
                        }
                        for (mark,age) in [(Mark::Ring(56,237),304),(Mark::Arrow(384,89),304)] {
                            let (pt,frame)=Surface::animated(mark,1.5,"",RECT{left:0,top:0,right:440,bottom:326},age)?;
                            blit(&frame,x+pt.x,y+pt.y)?;
                        }
                    }
                    1=>{
                        let mark=Mark::Drag((-400,-91),(-98,-172));
                        let (pos,img)=Surface::animated(mark,1.5,"Рисую / тяну",work,304)?;
                        blit(&img,x+pos.x-work.left,y+40+pos.y-work.top)?;
                    }
                    _=>{
                        for (j,caption,progress) in [(0,"Ищу на Wikipedia…","Шаг 2 · Ищу статью"),(1,"Уточняю через Terra…","Шаг 3 · Проверяю ответ")] {
                            let frame=Surface::progress_bubble(caption,Kind::Topic(Instant::now()),Lang::Ru,1.5,438,1.,0.5,progress,1.)?;
                            blit(&frame,x+(440-frame.size.cx)/2,y+20+j*150)?;
                        }
                    }
                }
            }
        }
        Some(())
    })?;
    save(&board,path)
}

pub(crate) fn live(path:&std::path::Path, percent:i32)->Option<()> {
    let _runtime=Runtime::start()?;
    let s=percent as f32/100.;
    let px=|v:f32|(v*s).round() as i32;
    let (width,height)=(px(1160.),px(1064.));
    let board=Surface::draw(width,height,|g|{
        let blit=|frame:&Surface,x:i32,y:i32|{
            let source=bitmap(frame)?;
            unsafe {check(gp::GdipDrawImageRectI(g.0,source.0.cast(),x,y,frame.size.cx,frame.size.cy))}
        };
        g.fill(&Path::rounded(-1.,-1.,width as f32+2.,height as f32+2.,1.)?,0xff31333b)?;
        g.label(Lang::En,&format!("WinDive · Live · {percent}%"),gp::RectF{
            X:0.,Y:px(9.) as f32,Width:width as f32,Height:px(42.) as f32
        },20.*s,255)?;
        for row in 0..2 {
            let x=px(16.+572.*row as f32);
            let center=x+px(278.);
            let lang=if row==0 {Lang::Ru} else {Lang::En};
            let is_ru=lang==Lang::Ru;
            let local=|ru:&'static str,en:&'static str|if is_ru {ru} else {en};
            let work=RECT{left:x,top:px(52.),right:x+px(556.),bottom:px(1048.)};
            g.fill(&Path::rounded(x as f32,work.top as f32,px(556.) as f32,px(996.) as f32,20.*s)?,
                if is_ru {0xff464a56} else {0xffe7e9ef})?;
            let center_frame=|frame:&Surface,y:f32|blit(frame,center-frame.size.cx/2,px(y));
            for (i,state) in [2,3,8,7].into_iter().enumerate() {
                let frame=Surface::meter(state,lang,s,6,0.35)?;
                center_frame(&frame,56.+74.*i as f32)?;
            }
            let step=local("Шаг 2 · Сравниваю источники","Step 2 · Comparing sources");
            let topic=Surface::progress_bubble(local("Ищу подтверждение","Checking the evidence"),
                Kind::Topic(Instant::now()),lang,s,px(540.),1.,0.65,step,1.)?;
            center_frame(&topic,356.)?;
            let bubble=|text,kind,line|Surface::progress_bubble(text,kind,lang,s,px(540.),1.,0.65,line,1.);
            center_frame(&bubble(local("Проверил расписание.","I checked the schedule."),Kind::Answer,"")?,447.)?;
            center_frame(&bubble(local("Ответ подтверждён по двум источникам.\nДанные в обоих совпадают.",
                "The answer is supported by two sources.\nBoth sources give the same details."),Kind::Answer,"")?,510.)?;
            center_frame(&bubble(local("На странице два расписания. Первое\nотносится к рабочим дням, второе —\nк выходным. Ближайшая встреча\nназначена на четверг, на десять утра.",
                "The page lists two schedules. The first\nis for weekdays and the second is for\nweekends. The next meeting is on\nThursday at ten in the morning."),Kind::Answer,"")?,598.)?;
            let strip=Surface::meter(8,lang,s,7,0.2)?;
            let origin=POINT{x:center-strip.size.cx/2,y:px(723.)};
            let answer=bubble(local("Калькуляция подтверждена.\nДва источника дают одинаковые цифры.",
                "The calculation is confirmed.\nBoth sources give the same figures."),Kind::Answer,step)?;
            let pos=super::super::message_position(work,origin,strip.size.cx,answer.size.cx,s);
            blit(&strip,origin.x,origin.y)?;
            blit(&answer,pos.x,pos.y)?;
            center_frame(&bubble(local("Выберите нужный файл, затем нажмите «Открыть».",
                "Select the file you need, then choose Open."),Kind::Coach,"")?,905.)?;
            for (kind,caption,offset) in [
                (Kind::Idle,"",-204.),(Kind::Listening,"",-130.),(Kind::Thinking,"",-56.),
                (Kind::Status,local("Открываю…","Opening…"),45.),(Kind::Done,local("Готово","Done"),183.),
            ] {
                let frame=bubble(caption,kind,"")?;
                blit(&frame,center+px(offset)-frame.size.cx/2,px(979.))?;
            }
        }
        Some(())
    })?;
    save(&board,path)
}

pub(crate) fn ui_sheet(path:&std::path::Path, frames:&[Vec<u8>],width:i32,height:i32)->Option<()> {
    let _runtime = Runtime::start()?;
    let board=Surface::draw(width*2+48,height*2+48,|g|{
        g.fill(&Path::rounded(-2.,-2.,(width*2+52) as f32,(height*2+52) as f32,1.)?,0xff41434b)?;
        for (i,pixels) in frames.iter().enumerate() {
            assert_eq!(pixels.len(),(width*height*4) as usize);
            let mut image=null_mut();
            unsafe {
                check(gp::GdipCreateBitmapFromScan0(width,height,width*4,0x00022009,Some(pixels.as_ptr()),&mut image))?;
                let image=Image(image);
                check(gp::GdipDrawImageRectI(g.0,image.0.cast(),16+i as i32%2*(width+16),16+i as i32/2*(height+16),width,height))?;
            }
        }
        Some(())
    })?;
    save(&board,path)
}

fn save(board:&Surface,path:&std::path::Path)->Option<()> {
    let image=bitmap(board)?;
    let name: Vec<u16>=path.as_os_str().encode_wide().chain([0]).collect();
    let png=GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
    unsafe {check(gp::GdipSaveImageToFile(image.0.cast(),PCWSTR(name.as_ptr()),&png,std::ptr::null()))}
}
