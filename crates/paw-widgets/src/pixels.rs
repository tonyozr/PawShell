//! Old-school dockapps draw pixels, as their XPMs did: a picture of their
//! own, put on the window whole. Bevels in Window Maker's greys, LCD
//! digits of seven segments (the unlit ones faintly there), a 3×5 font.

/// 0xRRGGBB pixels.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

/// The face, and its light and shaded edges.
pub const FACE: u32 = 0xb4b4b4;
pub const LIGHT: u32 = 0xf0f0f0;
pub const SHADE: u32 = 0x6c6c6c;

impl Canvas {
    pub fn new(width: usize, height: usize, color: u32) -> Canvas {
        Canvas {
            width,
            height,
            pixels: vec![color; width * height],
        }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        for yy in y.max(0)..(y + h).min(self.height as i32) {
            for xx in x.max(0)..(x + w).min(self.width as i32) {
                self.pixels[yy as usize * self.width + xx as usize] = color;
            }
        }
    }

    /// A raised (light above and left) or sunken edge, `depth` pixels.
    pub fn bevel(&mut self, x: i32, y: i32, w: i32, h: i32, raised: bool, depth: i32) {
        let (top, bottom) = if raised {
            (LIGHT, SHADE)
        } else {
            (SHADE, LIGHT)
        };
        for d in 0..depth {
            let (x, y, w, h) = (x + d, y + d, w - 2 * d, h - 2 * d);
            self.fill(x, y, w, 1, top);
            self.fill(x, y, 1, h, top);
            self.fill(x, y + h - 1, w, 1, bottom);
            self.fill(x + w - 1, y, 1, h, bottom);
        }
    }

    /// A sunken well with a dark inside.
    pub fn well(&mut self, x: i32, y: i32, w: i32, h: i32, inside: u32) {
        self.fill(x, y, w, h, inside);
        self.bevel(x, y, w, h, false, 1);
    }

    /// A digit of seven segments, 9×15, 2 thick; unlit ones in `ghost`.
    pub fn digit(&mut self, x: i32, y: i32, digit: u8, lit: u32, ghost: u32) {
        // a b c d e f g
        const SEGMENTS: [u8; 10] = [
            0b1111110, 0b0110000, 0b1101101, 0b1111001, 0b0110011, 0b1011011, 0b1011111, 0b1110000,
            0b1111111, 0b1111011,
        ];
        let on = SEGMENTS[digit.min(9) as usize];
        let (w, h, t) = (9, 15, 2);
        let half = h / 2;
        let parts = [
            (x + 1, y, w - 2, t),                   // a
            (x + w - t, y + 1, t, half - 1),        // b
            (x + w - t, y + half + 1, t, half - 1), // c
            (x + 1, y + h - t, w - 2, t),           // d
            (x, y + half + 1, t, half - 1),         // e
            (x, y + 1, t, half - 1),                // f
            (x + 1, y + half, w - 2, t - 1),        // g
        ];
        for (i, &(px, py, pw, ph)) in parts.iter().enumerate() {
            let lit_now = on & (0b1000000 >> i) != 0;
            self.fill(px, py, pw, ph, if lit_now { lit } else { ghost });
        }
    }

    /// Text in the 3×5 font, each pixel `scale` square, at (x, y).
    pub fn text(&mut self, x: i32, y: i32, text: &str, scale: i32, color: u32) {
        let mut at = x;
        for ch in text.chars() {
            let rows = glyph(ch);
            for (r, bits) in rows.iter().enumerate() {
                for c in 0..3 {
                    if bits & (0b100 >> c) != 0 {
                        self.fill(at + c * scale, y + r as i32 * scale, scale, scale, color);
                    }
                }
            }
            at += 4 * scale;
        }
    }

    /// How wide `text` is in the 3×5 font.
    pub fn text_width(text: &str, scale: i32) -> i32 {
        (text.chars().count() as i32 * 4 - 1).max(0) * scale
    }
}

/// The 3×5 font: five rows of three bits, the left one high.
fn glyph(ch: char) -> [u8; 5] {
    match ch.to_ascii_uppercase() {
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 6, 2, 2, 7],
        '2' => [7, 1, 7, 4, 7],
        '3' => [7, 1, 7, 1, 7],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 7, 1, 7],
        '6' => [7, 4, 7, 5, 7],
        '7' => [7, 1, 1, 1, 1],
        '8' => [7, 5, 7, 5, 7],
        '9' => [7, 5, 7, 1, 7],
        'A' => [2, 5, 7, 5, 5],
        'B' => [6, 5, 6, 5, 6],
        'C' => [3, 4, 4, 4, 3],
        'D' => [6, 5, 5, 5, 6],
        'E' => [7, 4, 6, 4, 7],
        'F' => [7, 4, 6, 4, 4],
        'G' => [3, 4, 5, 5, 3],
        'H' => [5, 5, 7, 5, 5],
        'I' => [7, 2, 2, 2, 7],
        'J' => [1, 1, 1, 5, 2],
        'K' => [5, 5, 6, 5, 5],
        'L' => [4, 4, 4, 4, 7],
        'M' => [5, 7, 7, 5, 5],
        'N' => [6, 5, 5, 5, 5],
        'O' => [2, 5, 5, 5, 2],
        'P' => [6, 5, 6, 4, 4],
        'Q' => [2, 5, 5, 6, 3],
        'R' => [6, 5, 6, 5, 5],
        'S' => [3, 4, 2, 1, 6],
        'T' => [7, 2, 2, 2, 2],
        'U' => [5, 5, 5, 5, 7],
        'V' => [5, 5, 5, 5, 2],
        'W' => [5, 5, 7, 7, 5],
        'X' => [5, 5, 2, 5, 5],
        'Y' => [5, 5, 2, 2, 2],
        'Z' => [7, 1, 2, 4, 7],
        '%' => [5, 1, 2, 4, 5],
        ':' => [0, 2, 0, 2, 0],
        '-' => [0, 0, 7, 0, 0],
        '/' => [1, 1, 2, 4, 4],
        '.' => [0, 0, 0, 0, 2],
        _ => [0; 5],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_digits_stay_inside() {
        let mut c = Canvas::new(64, 64, FACE);
        c.text(60, 60, "WIDE TEXT", 2, 0);
        c.digit(58, 55, 8, 0, 1);
        c.bevel(0, 0, 64, 64, true, 2);
        assert_eq!(c.pixels.len(), 64 * 64);
        assert_eq!(c.pixels[0], LIGHT);
        assert_eq!(c.pixels[64 * 64 - 1], SHADE);
        assert_eq!(Canvas::text_width("MON", 1), 11);
    }
}
