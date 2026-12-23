//! HEIF containers (HEIC): the top-level pictures of a file, its XMP, and
//! one picture at a time decoded.
//!
//! Apple's metadata numbers pictures from zero, in the order of the file's
//! top-level images: tiles, thumbnails, alpha planes, depth and gain maps
//! do not count. Those numbers are not HEIF's item ids.
//!
//! A dynamic wallpaper can weigh over 100 MB: only the parts needed are
//! read. The decoder (heifer) reads that way for the primary picture only,
//! so for another one it is given the file with that one named as primary
//! ([`Repointed`]); nothing is written.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use heifer_isobmff::boxes::ConstructionMethod;
use heifer_isobmff::{HeifFile, ItemId};

/// Larger `ftyp` and `meta` boxes are not read (Apple's `meta` with 16
/// pictures of 60 tiles is about 60 KB).
const MAX_HEAD: u64 = 16 << 20;
/// Larger XMP is not read (Apple's is about 3 KB).
const MAX_XMP: u64 = 4 << 20;
/// Pictures larger than this many pixels are not decoded (they would take
/// 512 MB, which is also the `image` crate's limit).
const MAX_PIXELS: u64 = 1 << 27;
/// Pictures counted in one file; Apple's have at most a few dozen.
const MAX_PICTURES: usize = 4096;
/// Threads of the decoder: quick, and the desktop stays responsive.
const THREADS: usize = 4;

/// A HEIF file, looked into but not decoded.
#[derive(Debug)]
pub struct Heif {
    path: PathBuf,
    /// Item ids of the top-level pictures, in the file's order.
    pictures: Vec<ItemId>,
    primary: usize,
    /// Where the file names its primary picture.
    pointer: Pointer,
    /// XMP packets, the primary picture's first.
    xmp: Vec<Vec<u8>>,
}

/// Whether a file that begins like this is HEIF: its `ftyp` box names a
/// brand of HEVC-coded (or unspecified) still pictures. The extension does
/// not matter.
pub fn is_heif(head: &[u8]) -> bool {
    let Some((size, b"ftyp")) = head
        .first_chunk::<8>()
        .map(|h| (u32::from_be_bytes([h[0], h[1], h[2], h[3]]), &h[4..8]))
    else {
        return false;
    };
    // The major brand, a version, then the compatible brands.
    head[8..head.len().min(size as usize).max(8)]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .any(|(i, brand)| {
            i != 1
                && matches!(
                    brand,
                    b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
                )
        })
}

/// [`is_heif`], of a file.
pub fn is_heif_file(path: &Path) -> bool {
    let mut head = Vec::new();
    File::open(path)
        .and_then(|f| f.take(256).read_to_end(&mut head))
        .is_ok()
        && is_heif(&head)
}

impl Heif {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let mut file = File::open(path)?;
        let head = Head::read(&mut file)?;
        let heif = HeifFile::parse(&head.bytes).context("not a readable HEIF file")?;
        let pictures = heif.top_level_image_ids();
        ensure!(pictures.len() <= MAX_PICTURES, "too many pictures");
        let primary = pictures
            .iter()
            .position(|id| *id == heif.primary_id)
            .context("no primary picture")?;
        let xmp = read_xmp(&mut file, &heif);
        Ok(Self {
            path: path.to_path_buf(),
            primary,
            pointer: head.pointer,
            pictures,
            xmp,
        })
    }

    /// How many pictures there are, at least one.
    pub fn count(&self) -> usize {
        self.pictures.len()
    }

    /// The index of the primary picture, what a viewer shows.
    pub fn primary(&self) -> usize {
        self.primary
    }

    pub fn xmp(&self) -> &[Vec<u8>] {
        &self.xmp
    }

    /// Decodes one picture, turned upright and in sRGB.
    pub fn decode(&self, index: usize) -> anyhow::Result<image::RgbaImage> {
        let id = *self.pictures.get(index).context("no such picture")?;
        let options = heifer::Options::new()
            .with_max_threads(THREADS)
            .with_max_pixels(MAX_PIXELS)
            .with_fallback_to_coded_color(true);
        let file = Repointed {
            inner: std::io::BufReader::new(File::open(&self.path)?),
            at: 0,
            patch: self.pointer.naming(id)?,
        };
        let picture = heifer::decode_reader_srgb_rgba8(file, &options)?;
        image::RgbaImage::from_raw(picture.width, picture.height, picture.data)
            .context("a picture of the wrong size")
    }
}

/// The item id in the `pitm` box: where in the file, and in how many bytes.
#[derive(Clone, Copy, Debug)]
struct Pointer {
    offset: u64,
    bytes: usize,
}

impl Pointer {
    fn naming(self, id: ItemId) -> anyhow::Result<(u64, Vec<u8>)> {
        let bytes = match self.bytes {
            2 => u16::try_from(id)?.to_be_bytes().to_vec(),
            _ => id.to_be_bytes().to_vec(),
        };
        Ok((self.offset, bytes))
    }
}

/// The file's `ftyp` and `meta` boxes: all it says about its items.
struct Head {
    bytes: Vec<u8>,
    pointer: Pointer,
}

impl Head {
    fn read(file: &mut (impl Read + Seek)) -> anyhow::Result<Self> {
        let end = file.seek(SeekFrom::End(0))?;
        let mut bytes = Vec::new();
        let mut pointer = None;
        let mut at = 0;
        // `meta` comes early; a file that hides it is not worth a search.
        for _ in 0..64 {
            if at + 8 > end {
                break;
            }
            let (kind, header, size) = box_at(file, at, end)?;
            if matches!(&kind, b"ftyp" | b"meta") {
                ensure!(bytes.len() as u64 + size <= MAX_HEAD, "too much metadata");
                let start = bytes.len();
                bytes.resize(start + size as usize, 0);
                file.seek(SeekFrom::Start(at))?;
                file.read_exact(&mut bytes[start..])?;
                if &kind == b"meta" {
                    pointer = find_pointer(&bytes[start + header as usize..])
                        .map(|(offset, bytes)| (at + header + offset, bytes));
                    break;
                }
            }
            at += size;
        }
        let (offset, width) = pointer.context("no primary picture named")?;
        Ok(Self {
            bytes,
            pointer: Pointer {
                offset,
                bytes: width,
            },
        })
    }
}

/// The type of the box at `at`, the length of its header and its size.
fn box_at(file: &mut (impl Read + Seek), at: u64, end: u64) -> anyhow::Result<([u8; 4], u64, u64)> {
    file.seek(SeekFrom::Start(at))?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header)?;
    let [a, b, c, d, kind @ ..] = header;
    let (length, size) = match u32::from_be_bytes([a, b, c, d]) {
        0 => (8, end - at),
        1 => {
            let mut long = [0u8; 8];
            file.read_exact(&mut long)?;
            (16, u64::from_be_bytes(long))
        }
        n => (8, u64::from(n)),
    };
    if size < length || at.checked_add(size).is_none_or(|stop| stop > end) {
        bail!("truncated file");
    }
    Ok((kind, length, size))
}

/// The item id in the `pitm` box of a `meta` box's content: its offset
/// there, and its width.
fn find_pointer(meta: &[u8]) -> Option<(u64, usize)> {
    // Version and flags first, then boxes.
    let mut at = 4usize;
    loop {
        let header = meta.get(at..at.checked_add(8)?)?;
        let size = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
        if &header[4..8] == b"pitm" {
            let bytes = if *meta.get(at + 8)? == 0 { 2 } else { 4 };
            meta.get(at + 12..at + 12 + bytes)?;
            return Some((at as u64 + 12, bytes));
        }
        let size = match size {
            1 => usize::try_from(u64::from_be_bytes(
                meta.get(at + 8..at + 16)?.try_into().ok()?,
            ))
            .ok()?,
            n => n,
        };
        if size < 8 {
            return None;
        }
        at = at.checked_add(size)?;
    }
}

/// The file's XMP packets: first those that describe the primary picture,
/// then any other.
fn read_xmp(file: &mut (impl Read + Seek), heif: &HeifFile) -> Vec<Vec<u8>> {
    let mut items: Vec<_> = heif
        .items
        .iter()
        .filter(|i| {
            &i.item_type.0 == b"mime" && i.content_type.as_deref() == Some("application/rdf+xml")
        })
        .collect();
    let primary = heif.referencing_items(heif.primary_id, b"cdsc");
    items.sort_by_key(|i| !primary.contains(&i.id));
    let mut found = Vec::new();
    let mut left = MAX_XMP;
    for item in items {
        let Some(location) = &item.location else {
            continue;
        };
        let data = if location.construction_method == ConstructionMethod::File {
            let mut data = Vec::new();
            for extent in &location.extents {
                // A length of zero means "to the end of the file".
                let length = if extent.length == 0 {
                    left + 1
                } else {
                    extent.length
                };
                if data.len() as u64 + length.min(left + 1) > left
                    || file.seek(SeekFrom::Start(extent.offset)).is_err()
                    || file.by_ref().take(length).read_to_end(&mut data).is_err()
                {
                    log::debug!("XMP item {} left out", item.id);
                    data.clear();
                    break;
                }
            }
            data
        } else {
            heif.item_data(item.id)
                .map(|d| d.into_owned())
                .unwrap_or_default()
        };
        if data.is_empty() || data.len() as u64 > left {
            continue;
        }
        left -= data.len() as u64;
        found.push(data);
    }
    found
}

/// A file read with a few of its bytes replaced.
struct Repointed<R> {
    inner: R,
    at: u64,
    /// Where, and what is there instead.
    patch: (u64, Vec<u8>),
}

impl<R: Read> Read for Repointed<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        let (start, bytes) = &self.patch;
        for (at, byte) in (*start..).zip(bytes) {
            if let Some(i) = at.checked_sub(self.at)
                && i < read as u64
            {
                buf[i as usize] = *byte;
            }
        }
        self.at += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for Repointed<R> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.at = self.inner.seek(to)?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognised_by_content() {
        assert!(is_heif(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"));
        assert!(is_heif(b"\0\0\0\x18ftypabcd\0\0\0\0mif1heic"));
        assert!(!is_heif(b"\0\0\0\x14ftypisom\0\0\0\0mp41"));
        // A brand beyond the box does not count, nor does the version.
        assert!(!is_heif(b"\0\0\0\x10ftypisomheicheic"));
        assert!(!is_heif(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(!is_heif(b"\0\0"));
        assert!(!is_heif(b"\0\0\0\x02ftyp"));
    }

    #[test]
    fn patches_whatever_way_it_is_read() {
        let data: Vec<u8> = (0..20).collect();
        for step in 1..20 {
            let mut file = Repointed {
                inner: std::io::Cursor::new(&data),
                at: 0,
                patch: (7, vec![100, 101]),
            };
            let mut out = Vec::new();
            let mut buf = vec![0; step];
            loop {
                match file.read(&mut buf).unwrap() {
                    0 => break,
                    n => out.extend_from_slice(&buf[..n]),
                }
            }
            assert_eq!(out[6..10], [6, 100, 101, 9]);
            file.seek(SeekFrom::Start(8)).unwrap();
            file.read_exact(&mut buf[..1]).unwrap();
            assert_eq!(buf[0], 101);
        }
    }
}
