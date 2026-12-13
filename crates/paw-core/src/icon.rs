/// A decoded icon, ready to be uploaded to the GPU.
#[derive(Clone)]
pub struct IconData {
    pub width: u32,
    pub height: u32,
    /// Straight (non-premultiplied) BGRA, row-major, top-down.
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for IconData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IconData({}x{})", self.width, self.height)
    }
}

impl IconData {
    /// Converts premultiplied BGRA (what GDI and most compositors hand out)
    /// into straight alpha in place.
    pub fn unpremultiply(&mut self) {
        for px in self.bgra.as_chunks_mut::<4>().0 {
            let a = px[3] as u32;
            if a != 0 && a != 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }

    pub fn is_fully_transparent(&self) -> bool {
        self.bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 0)
    }
}
