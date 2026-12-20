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
