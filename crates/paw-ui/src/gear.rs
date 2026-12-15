//! The Settings window's icon: a light gear on a grey rounded tile, drawn
//! at any size (window icons want 16, 32, 48 px and more).

use paw_core::IconData;

/// Teeth of the gear.
const TEETH: f32 = 10.;

/// The icon `size` px square (straight BGRA).
pub fn settings_icon(size: u32) -> IconData {
    // Samples per pixel along each axis: smooth edges at small sizes.
    const SS: u32 = 4;
    let mut bgra = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut tile, mut gear) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let u = ((x as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32) * 2. - 1.;
                    let v = ((y as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32) * 2. - 1.;
                    if in_tile(u, v) {
                        tile += 1;
                        if in_gear(u, v) {
                            gear += 1;
                        }
                    }
                }
            }
            if tile == 0 {
                bgra.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let fy = y as f32 / size as f32;
            // The tile: lighter at the top.
            let back = lerp(0.60, 0.36, fy);
            // The gear: nearly white, a touch darker at the bottom.
            let front = lerp(0.97, 0.86, fy);
            let g = gear as f32 / tile as f32;
            let level = lerp(back, front, g);
            // A faint blue in the grey, as macOS' tiles have.
            let r = (level * 255.).round() as u8;
            let gch = (level * 255. + 2.).round().min(255.) as u8;
            let b = (level * 255. + 6.).round().min(255.) as u8;
            let a = (tile as f32 / (SS * SS) as f32 * 255.).round() as u8;
            bgra.extend_from_slice(&[b, gch, r, a]);
        }
    }
    IconData {
        width: size,
        height: size,
        bgra,
    }
}

pub(crate) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// The rounded square, a little inside the icon's edges.
pub(crate) fn in_tile(u: f32, v: f32) -> bool {
    const HALF: f32 = 0.92;
    const RADIUS: f32 = 0.40;
    let qx = u.abs() - (HALF - RADIUS);
    let qy = v.abs() - (HALF - RADIUS);
    let outside = (qx.max(0.).powi(2) + qy.max(0.).powi(2)).sqrt();
    outside + qx.max(qy).min(0.) - RADIUS < 0.
}

/// The gear: a ring with teeth, a hole in the middle.
fn in_gear(u: f32, v: f32) -> bool {
    const OUTER: f32 = 0.70;
    const ROOT: f32 = 0.55;
    const HOLE: f32 = 0.22;
    let r = (u * u + v * v).sqrt();
    if r < HOLE {
        return false;
    }
    // Teeth with flat tops and sides that slope a little.
    let wave = (v.atan2(u) * TEETH).cos();
    let tooth = ((wave + 0.1) / 0.5).clamp(0., 1.);
    r < ROOT + (OUTER - ROOT) * tooth
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_corners_solid_middle() {
        let icon = settings_icon(32);
        assert_eq!(icon.bgra.len(), 32 * 32 * 4);
        assert_eq!(icon.bgra[3], 0, "corner");
        // The hole in the middle shows the tile: opaque.
        let mid = ((16 * 32 + 16) * 4) as usize;
        assert_eq!(icon.bgra[mid + 3], 255);
    }
}
