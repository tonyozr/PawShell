//! Whole files: made here (small, by heifer's encoder), then read as the
//! shell reads them.

use std::path::PathBuf;

use base64::Engine;
use heifer_isobmff::HeifFile;
use heifer_isobmff::boxes::ColorInfo;
use heifer_isobmff::writer::{HeifWriter, ImageSpec};
use paw_wallpaper::metadata::{Looks, NAMESPACE, Schedule};
use paw_wallpaper::{Conditions, Source};

const RED: [u8; 3] = [200, 30, 30];
const GREEN: [u8; 3] = [30, 160, 30];
const BLUE: [u8; 3] = [30, 30, 200];

/// A file of the test's own, deleted when it is over.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("paw-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Adds a picture of one colour, `width` by 32; returns its item id.
fn add(writer: &mut HeifWriter, width: u32, [r, g, b]: [u8; 3], auxiliary: Option<&str>) -> u32 {
    let rgba = [r, g, b, 255].repeat(width as usize * 32);
    let options = heifer::EncodeOptions::new().with_quality(95);
    let single = heifer::encode_rgba8(width, 32, &rgba, &options).unwrap();
    let file = HeifFile::parse(&single).unwrap();
    let id = file.primary_id;
    let config = file.hevc_config(id).unwrap().unwrap().clone();
    let data = file.item_data(id).unwrap();
    let mut slices = Vec::new();
    let mut rest = &data[..];
    while let Some((length, tail)) = rest.split_first_chunk::<4>() {
        let (slice, tail) = tail.split_at(u32::from_be_bytes(*length) as usize);
        slices.push(slice.to_vec());
        rest = tail;
    }
    let mut spec = ImageSpec::new(width, 32, config, &slices);
    spec.color = file.item_properties(id).unwrap().find_map(|p| match p {
        heifer_isobmff::boxes::Property::Color(c @ ColorInfo::Nclx { .. }) => Some(c.clone()),
        _ => None,
    });
    spec.auxiliary_type = auxiliary;
    writer.add_image(&spec)
}

fn xmp(property: &str, value: plist::Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    value.to_writer_binary(&mut bytes).unwrap();
    let value = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description xmlns:apple_desktop=\"{NAMESPACE}\" \
         apple_desktop:{property}=\"{value}\"/></rdf:RDF></x:xmpmeta>"
    )
    .into_bytes()
}

fn dictionary<const N: usize>(entries: [(&str, plist::Value); N]) -> plist::Value {
    plist::Value::Dictionary(
        entries
            .map(|(k, v)| (k.to_string(), v))
            .into_iter()
            .collect(),
    )
}

fn looks(light: i64, dark: i64) -> plist::Value {
    dictionary([("l", light.into()), ("d", dark.into())])
}

/// The size and the colour of a picture, in its middle.
fn seen(source: &Source, picture: usize) -> ((u32, u32), [u8; 3]) {
    let image = source.decode(picture).unwrap().to_rgb8();
    let (w, h) = image.dimensions();
    ((w, h), image.get_pixel(w / 2, h / 2).0)
}

fn assert_seen(source: &Source, picture: usize, width: u32, color: [u8; 3]) {
    let (size, found) = seen(source, picture);
    assert_eq!(size, (width, 32));
    let near = found.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 6);
    assert!(near, "picture {picture}: {found:?}, not {color:?}");
}

fn conditions(dark: bool) -> Conditions {
    Conditions {
        dark,
        now: "2026-06-01T12:00[UTC]".parse().unwrap(),
        location: None,
    }
}

/// Three pictures (red, green, blue) of different widths, with a thumbnail
/// and an auxiliary picture between them; the second is the primary one.
fn three(property: Option<(&str, plist::Value)>) -> Vec<u8> {
    let mut writer = HeifWriter::new();
    let red = add(&mut writer, 32, RED, None);
    let thumbnail = add(&mut writer, 16, RED, None);
    writer.add_reference(*b"thmb", thumbnail, &[red]);
    let depth = add(&mut writer, 32, BLUE, Some("urn:mpeg:hevc:2015:auxid:2"));
    writer.add_reference(*b"auxl", depth, &[red]);
    let green = add(&mut writer, 48, GREEN, None);
    add(&mut writer, 64, BLUE, None);
    if let Some((name, value)) = property {
        writer.add_xmp(green, &xmp(name, value));
    }
    writer.set_primary(green);
    writer.finish()
}

#[test]
fn light_and_dark_pictures() {
    let file = Temp::new("apr.heic", &three(Some(("apr", looks(2, 0)))));
    let source = Source::open(&file.0).unwrap();
    assert_eq!(source.primary(), 1);
    let dynamic = source.dynamic().unwrap();
    assert_eq!(dynamic.looks, Some(Looks { light: 2, dark: 0 }));
    let choose = |dark| dynamic.choose(None, 1, &conditions(dark)).picture;
    assert_seen(&source, choose(false), 64, BLUE);
    assert_seen(&source, choose(true), 32, RED);
    assert_seen(&source, source.primary(), 48, GREEN);
    assert!(source.decode(3).is_err());
}

#[test]
fn times_of_day() {
    let entry = |i: i64, t: f64| dictionary([("i", i.into()), ("t", t.into())]);
    let value = dictionary([
        ("ap", looks(0, 1)),
        (
            "ti",
            plist::Value::Array(vec![entry(2, 0.25), entry(0, 0.75)]),
        ),
    ]);
    let file = Temp::new("h24.heic", &three(Some(("h24", value))));
    let source = Source::open(&file.0).unwrap();
    let dynamic = source.dynamic().unwrap();
    assert!(matches!(&dynamic.schedule, Some(Schedule::Time(e)) if e.len() == 2));
    assert_eq!(dynamic.choose(None, 1, &conditions(true)).picture, 2);
}

/// XMP that describes another picture than the primary one still counts.
#[test]
fn metadata_elsewhere() {
    let mut writer = HeifWriter::new();
    let first = add(&mut writer, 32, RED, None);
    let second = add(&mut writer, 32, BLUE, None);
    writer.add_xmp(first, b"<x/>");
    writer.add_xmp(second, &xmp("apr", looks(0, 1)));
    let file = Temp::new("elsewhere.heic", &writer.finish());
    let source = Source::open(&file.0).unwrap();
    assert!(source.dynamic().is_some());
}

/// Whatever its extension, and with no metadata.
#[test]
fn an_ordinary_heic() {
    let file = Temp::new("still.jpg", &three(None));
    let source = Source::open(&file.0).unwrap();
    assert!(source.dynamic().is_none());
    assert_seen(&source, source.primary(), 48, GREEN);
}

/// Big pictures are grids of tiles; the tiles are no pictures of their own.
#[test]
fn tiles_and_transparency() {
    let (width, height) = (1500, 40);
    let mut rgba = [0, 0, 0, 255].repeat(width * height);
    for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel[0] = if i % width < 750 { 200 } else { 0 };
        pixel[3] = if i / width < 20 { 255 } else { 0 };
    }
    let bytes = heifer::encode_rgba8(width as u32, height as u32, &rgba, &Default::default());
    let file = Temp::new("grid.heic", &bytes.unwrap());
    let source = Source::open(&file.0).unwrap();
    assert!(source.decode(1).is_err());
    let image = source.decode(0).unwrap().to_rgba8();
    assert_eq!(image.dimensions(), (1500, 40));
    assert!(image.get_pixel(100, 5).0[0] > 180);
    assert!(image.get_pixel(1400, 5).0[0] < 20);
    assert!(image.get_pixel(100, 35).0[3] < 20);
}

#[test]
fn ordinary_formats() {
    let picture = image::RgbImage::from_pixel(20, 10, image::Rgb(RED));
    for (name, format) in [
        ("a.png", image::ImageFormat::Png),
        ("a.bmp", image::ImageFormat::Bmp),
        // As Windows' TranscodedWallpaper: no extension.
        ("transcoded", image::ImageFormat::Jpeg),
    ] {
        let mut bytes = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut bytes, format).unwrap();
        let file = Temp::new(name, bytes.get_ref());
        let source = Source::open(&file.0).unwrap();
        assert!(source.dynamic().is_none());
        assert_eq!(seen(&source, source.primary()).0, (20, 10), "{name}");
    }
}

/// Cut short or damaged anywhere: an error or a picture, nothing worse.
#[test]
fn broken_files() {
    let whole = three(Some(("apr", looks(2, 0))));
    let read = |bytes: &[u8]| {
        let file = Temp::new("broken.heic", bytes);
        if let Ok(source) = Source::open(&file.0) {
            for picture in 0..3 {
                let _ = source.decode(picture);
            }
        }
    };
    for length in (0..whole.len()).step_by(whole.len() / 40) {
        read(&whole[..length]);
    }
    for at in (0..whole.len().min(2000)).step_by(7) {
        let mut bytes = whole.clone();
        bytes[at] ^= 0xff;
        read(&bytes);
    }
    assert!(
        Source::open(std::path::Path::new("/nowhere/at/all.heic"))
            .is_ok_and(|s| s.decode(0).is_err())
    );
}
