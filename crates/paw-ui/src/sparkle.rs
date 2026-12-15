//! The Discover window's icon: a white sparkle on an amber rounded tile,
//! drawn at any size, as the Settings window's gear is.

use paw_core::IconData;

use crate::gear::{in_tile, lerp};

/// The icon `size` px square (straight BGRA).
pub fn discover_icon(size: u32) -> IconData {
    // Samples per pixel along each axis: smooth edges at small sizes.
    const SS: u32 = 4;
    let mut bgra = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut tile, mut star) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let u = ((x as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32) * 2. - 1.;
                    let v = ((y as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32) * 2. - 1.;
                    if in_tile(u, v) {
                        tile += 1;
                        if in_sparkle(u, v) {
                            star += 1;
                        }
                    }
                }
            }
            if tile == 0 {
                bgra.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let fy = y as f32 / size as f32;
            // The tile: amber, deeper towards the bottom.
            let back = [
                lerp(1.00, 0.96, fy),
                lerp(0.74, 0.50, fy),
                lerp(0.20, 0.10, fy),
            ];
            let s = star as f32 / tile as f32;
            let [r, g, b] = back.map(|c| (lerp(c, 1., s) * 255.).round() as u8);
            let a = (tile as f32 / (SS * SS) as f32 * 255.).round() as u8;
            bgra.extend_from_slice(&[b, g, r, a]);
        }
    }
    IconData {
        width: size,
        height: size,
        bgra,
    }
}

/// A four-pointed star (an astroid), and a small one up to its right.
fn in_sparkle(u: f32, v: f32) -> bool {
    let star = |cx: f32, cy: f32, r: f32| {
        let (du, dv) = ((u - cx).abs() / r, (v - cy).abs() / r);
        du.powf(0.6) + dv.powf(0.6) < 1.
    };
    star(-0.08, 0.08, 0.62) || star(0.42, -0.42, 0.26)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_corners_white_middle() {
        let icon = discover_icon(32);
        assert_eq!(icon.bgra.len(), 32 * 32 * 4);
        assert_eq!(icon.bgra[3], 0, "corner");
        // The big star's centre: white.
        let mid = ((16 * 32 + 15) * 4) as usize;
        assert_eq!(&icon.bgra[mid..mid + 4], &[255, 255, 255, 255]);
    }
}
