#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}
impl Bgra {
    pub fn black(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: [0u8, 0, 0, 255].repeat(width as usize * height as usize),
        }
    }
}
pub fn downscale(src: Bgra, limit: u32) -> Bgra {
    if src.width <= limit {
        src
    } else {
        downscale_ref(&src, limit)
    }
}
pub fn downscale_ref(src: &Bgra, limit: u32) -> Bgra {
    if src.width <= limit || src.height == 0 {
        return src.clone();
    }
    let sw = src.width as usize;
    let sh = src.height as usize;
    let w = limit.max(1) as usize;
    let h = (sh * w / sw).max(1);
    let mut out = Bgra::black(w as _, h as _);
    for (row, dst) in out.data.chunks_exact_mut(4 * w).enumerate() {
        let rows = row * sh / h..(row + 1) * sh / h;
        for (x, pixel) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let l = x * sw / w;
            let r = (x + 1) * sw / w;
            let area = ((r - l) * rows.len()) as u32;
            let mut rgb = [0u32; 3];
            for y in rows.clone() {
                for p in src.data[(y * sw + l) * 4..(y * sw + r) * 4].as_chunks::<4>().0 {
                    for k in 0..3 {
                        rgb[k] += u32::from(p[k])
                    }
                }
            }
            for k in 0..3 {
                pixel[k] = (rgb[k] / area) as u8
            }
            pixel[3] = 255;
        }
    }
    out
}
#[test]
fn box_filter() {
    let mut b = Bgra::black(2, 2);
    b.data[0] = 200;
    assert_eq!(downscale(b, 1).data, [50, 0, 0, 255]);
}
#[test]
fn box_filter_uneven() {
    let mut b = Bgra::black(3, 2);
    for (i, pixel) in b.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel[0] = i as u8 * 10;
    }
    b.data.extend_from_slice(&[1, 2]);
    let scaled = downscale(b, 2);
    assert_eq!((scaled.width, scaled.height), (2, 1));
    assert_eq!(scaled.data, [15, 0, 0, 255, 30, 0, 0, 255]);
}
