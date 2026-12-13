//! Makes the paw frames from the original GIF (white background):
//! `paw_from_gif <gif> <out-dir> <size>`.
//!
//! The background is what is reached from the border through near-white
//! pixels; small gaps in the outline (through which the white of curled
//! toes would leak out) are closed first by growing the drawing by a few
//! pixels, and the background grown back afterwards. Frames are cropped to
//! the square around the drawing (the same for all) and resampled with
//! premultiplied alpha.
use image::AnimationDecoder;

const WHITE: u8 = 252;
const CLOSE: i32 = 3;

fn main() {
    let mut args = std::env::args().skip(1);
    let gif = args.next().expect("gif");
    let out = std::path::PathBuf::from(args.next().expect("out dir"));
    let size: u32 = args.next().map(|s| s.parse().unwrap()).unwrap_or(128);
    let file = std::io::BufReader::new(std::fs::File::open(gif).unwrap());
    let frames: Vec<image::RgbaImage> = image::codecs::gif::GifDecoder::new(file)
        .unwrap()
        .into_frames()
        .collect_frames()
        .unwrap()
        .into_iter()
        .map(|f| f.into_buffer())
        .collect();
    let cut: Vec<image::RgbaImage> = frames.iter().map(cut_out).collect();
    // The square around every frame's drawing.
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for f in &cut {
        for (x, y, p) in f.enumerate_pixels() {
            if p.0[3] > 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    let side = (x1 - x0 + 1).max(y1 - y0 + 1);
    let left = (x0 + x1).div_ceil(2).saturating_sub(side / 2);
    println!("drawing {x0},{y0}..{x1},{y1}; square {side} at {left},{y0}");
    for (i, f) in cut.iter().enumerate() {
        let mut square = image::RgbaImage::new(side, side);
        image::imageops::overlay(&mut square, f, -(left as i64), -(y0 as i64));
        premultiply(&mut square, true);
        let mut small =
            image::imageops::resize(&square, size, size, image::imageops::FilterType::Triangle);
        premultiply(&mut small, false);
        small.save(out.join(format!("{i:02}.png"))).unwrap();
    }
}

fn cut_out(frame: &image::RgbaImage) -> image::RgbaImage {
    let (w, h) = frame.dimensions();
    let white = |x: u32, y: u32| {
        let p = frame.get_pixel(x, y).0;
        p[3] == 0 || (p[0] >= WHITE && p[1] >= WHITE && p[2] >= WHITE)
    };
    // The drawing, grown by CLOSE pixels: a wall the fill cannot cross.
    let mut wall = vec![false; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            if white(x, y) {
                continue;
            }
            for dy in -CLOSE..=CLOSE {
                for dx in -CLOSE..=CLOSE {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx >= 0
                        && ny >= 0
                        && (nx as u32) < w
                        && (ny as u32) < h
                        && dx * dx + dy * dy <= CLOSE * CLOSE
                    {
                        wall[(ny as u32 * w + nx as u32) as usize] = true;
                    }
                }
            }
        }
    }
    let mut background = vec![false; (w * h) as usize];
    let mut stack: Vec<(u32, u32)> = Vec::new();
    for x in 0..w {
        stack.push((x, 0));
        stack.push((x, h - 1));
    }
    for y in 0..h {
        stack.push((0, y));
        stack.push((w - 1, y));
    }
    while let Some((x, y)) = stack.pop() {
        let i = (y * w + x) as usize;
        if background[i] || wall[i] || !white(x, y) {
            continue;
        }
        background[i] = true;
        if x > 0 {
            stack.push((x - 1, y));
        }
        if y > 0 {
            stack.push((x, y - 1));
        }
        if x + 1 < w {
            stack.push((x + 1, y));
        }
        if y + 1 < h {
            stack.push((x, y + 1));
        }
    }
    // Grow the background back over the white margin the wall kept.
    for _ in 0..CLOSE {
        let snapshot = background.clone();
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize;
                if snapshot[i] || !white(x, y) {
                    continue;
                }
                let near = [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)]
                    .iter()
                    .any(|(dx, dy)| {
                        let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                        nx >= 0
                            && ny >= 0
                            && (nx as u32) < w
                            && (ny as u32) < h
                            && snapshot[(ny as u32 * w + nx as u32) as usize]
                    });
                if near {
                    background[i] = true;
                }
            }
        }
    }
    let mut out = frame.clone();
    for (i, p) in out.pixels_mut().enumerate() {
        if background[i] {
            *p = image::Rgba([0, 0, 0, 0]);
        } else {
            p.0[3] = 255;
        }
    }
    out
}

fn premultiply(image: &mut image::RgbaImage, forward: bool) {
    for p in image.pixels_mut() {
        let a = p.0[3] as u32;
        for c in &mut p.0[..3] {
            *c = if forward {
                ((*c as u32 * a + 127) / 255) as u8
            } else {
                (*c as u32 * 255 + a / 2)
                    .checked_div(a)
                    .map_or(0, |v| v.min(255) as u8)
            };
        }
    }
}
