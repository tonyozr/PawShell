//! Apple's Dynamic Desktop metadata.
//!
//! The XMP of the file's primary picture has a property of the namespace
//! [`NAMESPACE`], whose value is a binary property list in Base64:
//! - `apr`: `{l, d}`, the pictures for the light and the dark look;
//! - `h24`: `{ap: {l, d}, ti: [{i, t}]}`: picture `i` from the time `t` on,
//!   a fraction of the day;
//! - `solar`: `{ap: {l, d}, si: [{i, a, z}]}`: picture `i` for the sun at
//!   the elevation `a` and azimuth `z`, in degrees.
//!
//! Pictures are numbered from zero (see [`crate::heif`]). Apple does not
//! document any of this; it is as existing files have it.

use anyhow::{Context, ensure};
use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use plist::Value;

pub const NAMESPACE: &str = "http://ns.apple.com/namespace/1.0/";

/// Entries read of a schedule; Apple's have a few dozen.
const MAX_ENTRIES: usize = 4096;
/// XML nodes read of an XMP packet.
const MAX_NODES: u32 = 100_000;
/// Elements within elements of an XMP packet; real ones have about five.
const MAX_DEPTH: usize = 64;

/// The pictures for the light and the dark look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Looks {
    pub light: usize,
    pub dark: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeEntry {
    pub picture: usize,
    /// From when on: a fraction of the day, from 0 up to but not 1.
    pub from: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunEntry {
    pub picture: usize,
    /// Degrees above the horizon.
    pub elevation: f64,
    /// Degrees from north, clockwise: 0 up to but not 360.
    pub azimuth: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Schedule {
    /// In the order of the day; not empty.
    Time(Vec<TimeEntry>),
    /// Not empty.
    Sun(Vec<SunEntry>),
}

/// What makes a wallpaper dynamic. At least one of the two is there.
#[derive(Clone, Debug, PartialEq)]
pub struct Dynamic {
    pub looks: Option<Looks>,
    pub schedule: Option<Schedule>,
}

/// Reads the metadata from an XMP packet, for a file of `count` pictures
/// of which `primary` is the one to fall back on. `None`: there is none
/// that can be used.
pub fn read(xmp: &[u8], count: usize, primary: usize) -> Option<Dynamic> {
    let text = String::from_utf8_lossy(xmp);
    let text = text.trim_matches(['\0', '\u{feff}', ' ', '\r', '\n', '\t']);
    let properties = properties(text)
        .inspect_err(|err| log::warn!("wallpaper metadata: {err:#}"))
        .ok()?;
    let property = |name: &str| {
        let (_, value) = properties.iter().find(|(n, _)| n == name)?;
        decode(value)
            .inspect_err(|err| log::warn!("wallpaper metadata, {name}: {err:#}"))
            .ok()
    };
    let (solar, h24, apr) = (property("solar"), property("h24"), property("apr"));
    let looks = [
        apr.as_ref(),
        solar.as_ref().and_then(|p| field(p, "ap")),
        h24.as_ref().and_then(|p| field(p, "ap")),
    ]
    .into_iter()
    .flatten()
    .find_map(|pair| looks(pair, count, primary));
    let schedule = solar
        .as_ref()
        .and_then(|p| sun_schedule(p, count))
        .or_else(|| h24.as_ref().and_then(|p| time_schedule(p, count)));
    (looks.is_some() || schedule.is_some()).then_some(Dynamic { looks, schedule })
}

/// The properties of Apple's namespace, as attributes (Apple's way) or as
/// elements, by their local names.
fn properties(xmp: &str) -> anyhow::Result<Vec<(String, String)>> {
    ensure!(depth(xmp) <= MAX_DEPTH, "nested too deeply");
    let options = roxmltree::ParsingOptions {
        nodes_limit: MAX_NODES,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(xmp, options)?;
    let mut found = Vec::new();
    for node in document.descendants().filter(|n| n.is_element()) {
        for attribute in node.attributes() {
            if attribute.namespace() == Some(NAMESPACE) {
                found.push((attribute.name().to_string(), attribute.value().to_string()));
            }
        }
        if node.tag_name().namespace() == Some(NAMESPACE) {
            let text = node
                .descendants()
                .filter(|n| n.is_text())
                .filter_map(|n| n.text())
                .collect();
            found.push((node.tag_name().name().to_string(), text));
        }
    }
    Ok(found)
}

/// How deep the elements of an XML text go, at most: checked before the
/// parser, which recurses, sees it. Counts too many rather than too few.
fn depth(xml: &str) -> usize {
    let (mut now, mut most) = (0usize, 0);
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        if rest.starts_with('/') {
            now = now.saturating_sub(1);
        } else if !rest.starts_with(['!', '?']) {
            let end = rest.find('>').unwrap_or(rest.len());
            if !rest[..end].ends_with('/') {
                now += 1;
                most = most.max(now);
            }
        }
    }
    most
}

/// A property's value: a binary property list, in Base64.
fn decode(value: &str) -> anyhow::Result<Value> {
    const BASE64: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let compact: String = value.split_whitespace().collect();
    let bytes = BASE64.decode(compact).context("not Base64")?;
    ensure!(bytes.starts_with(b"bplist0"), "not a binary property list");
    Value::from_reader(std::io::Cursor::new(bytes)).context("a broken property list")
}

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value.as_dictionary()?.get(name)
}

fn number(value: &Value, name: &str) -> Option<f64> {
    let value = field(value, name)?;
    value
        .as_real()
        .or_else(|| value.as_signed_integer().map(|n| n as f64))
        .filter(|n| n.is_finite())
}

/// A picture's number, if the file has that picture.
fn picture(value: &Value, name: &str, count: usize) -> Option<usize> {
    let number = number(value, name)?;
    (number >= 0. && number.fract() == 0. && number < count as f64).then_some(number as usize)
}

/// Of a pair with one picture missing, the primary one takes its place.
fn looks(pair: &Value, count: usize, primary: usize) -> Option<Looks> {
    let (light, dark) = (picture(pair, "l", count), picture(pair, "d", count));
    if light.is_none() || dark.is_none() {
        log::warn!("wallpaper metadata: light or dark picture missing: {pair:?}");
    }
    (light.is_some() || dark.is_some()).then(|| Looks {
        light: light.unwrap_or(primary),
        dark: dark.unwrap_or(primary),
    })
}

/// The usable entries of a schedule's list.
fn entries<T>(list: Option<&Value>, read: impl Fn(&Value) -> Option<T>) -> Option<Vec<T>> {
    let list = list?.as_array()?;
    let entries: Vec<T> = list.iter().take(MAX_ENTRIES).filter_map(read).collect();
    if entries.len() < list.len() {
        log::warn!(
            "wallpaper metadata: {} of {} entries left out",
            list.len() - entries.len(),
            list.len()
        );
    }
    (!entries.is_empty()).then_some(entries)
}

fn time_schedule(h24: &Value, count: usize) -> Option<Schedule> {
    let mut entries = entries(field(h24, "ti"), |entry| {
        let from = number(entry, "t").filter(|t| (0. ..=1.).contains(t))?;
        Some(TimeEntry {
            picture: picture(entry, "i", count)?,
            // The day's end is the next one's start.
            from: from % 1.,
        })
    })?;
    entries.sort_by(|a, b| a.from.total_cmp(&b.from));
    Some(Schedule::Time(entries))
}

fn sun_schedule(solar: &Value, count: usize) -> Option<Schedule> {
    entries(field(solar, "si"), |entry| {
        Some(SunEntry {
            picture: picture(entry, "i", count)?,
            elevation: number(entry, "a").filter(|a| (-90. ..=90.).contains(a))?,
            azimuth: number(entry, "z")?.rem_euclid(360.),
        })
    })
    .map(Schedule::Sun)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `{l: 0, d: 1}`, from an existing wallpaper.
    const APR: &str =
        "YnBsaXN0MDDSAQIDBFFsUWQQABABCA0PERMAAAAAAAABAQAAAAAAAAAFAAAAAAAAAAAAAAAAAAAAFQ==";

    fn xmp(description: &str) -> String {
        format!(
            "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
             <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
             <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
             {description}</rdf:RDF></x:xmpmeta>\n   \n<?xpacket end=\"w\"?>"
        )
    }

    fn attribute(name: &str, value: &str) -> String {
        xmp(&format!(
            "<rdf:Description rdf:about=\"\" xmlns:apple_desktop=\"{NAMESPACE}\" \
             apple_desktop:{name}=\"{value}\"/>"
        ))
    }

    fn plist(value: Value) -> String {
        let mut bytes = Vec::new();
        value.to_writer_binary(&mut bytes).unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn dictionary<const N: usize>(entries: [(&str, Value); N]) -> Value {
        Value::Dictionary(
            entries
                .map(|(k, v)| (k.to_string(), v))
                .into_iter()
                .collect(),
        )
    }

    fn pair(light: i64, dark: i64) -> Value {
        dictionary([("l", light.into()), ("d", dark.into())])
    }

    fn of(text: &str) -> Option<Dynamic> {
        read(text.as_bytes(), 4, 2)
    }

    fn looks_of(text: &str) -> Option<(usize, usize)> {
        of(text)?.looks.map(|l| (l.light, l.dark))
    }

    #[test]
    fn a_real_property() {
        let found = of(&attribute("apr", APR)).unwrap();
        assert_eq!(found.looks, Some(Looks { light: 0, dark: 1 }));
        assert_eq!(found.schedule, None);
    }

    #[test]
    fn prefixes_elements_and_whitespace() {
        let other_prefix = xmp(&format!(
            "<rdf:Description xmlns:q=\"{NAMESPACE}\" q:apr=\"{APR}\"/>"
        ));
        assert_eq!(looks_of(&other_prefix), Some((0, 1)));
        let (first, second) = APR.split_at(40);
        let element = xmp(&format!(
            "<rdf:Description><apr xmlns=\"{NAMESPACE}\">\n  {first}\n\t{second}\n</apr>\
             </rdf:Description>"
        ));
        assert_eq!(looks_of(&element), Some((0, 1)));
        let unpadded = attribute("apr", APR.trim_end_matches('='));
        assert_eq!(looks_of(&unpadded), Some((0, 1)));
        // The prefix alone says nothing.
        let foreign = attribute("apr", APR).replace(NAMESPACE, "http://example.com/");
        assert_eq!(of(&foreign), None);
    }

    #[test]
    fn any_order_of_pictures() {
        assert_eq!(
            looks_of(&attribute("apr", &plist(pair(3, 1)))),
            Some((3, 1))
        );
    }

    #[test]
    fn missing_pictures() {
        // The primary one (2) takes the place of one that is not there.
        assert_eq!(
            looks_of(&attribute("apr", &plist(pair(1, 4)))),
            Some((1, 2))
        );
        assert_eq!(
            looks_of(&attribute("apr", &plist(pair(-1, 3)))),
            Some((2, 3))
        );
        assert_eq!(of(&attribute("apr", &plist(pair(9, 10)))), None);
    }

    #[test]
    fn times() {
        let entry = |i: i64, t: f64| dictionary([("i", i.into()), ("t", t.into())]);
        let value = dictionary([
            ("ap", pair(0, 1)),
            (
                "ti",
                Value::Array(vec![
                    entry(0, 0.75),
                    entry(1, 0.25),
                    entry(9, 0.5),
                    entry(1, f64::NAN),
                    entry(1, 7.),
                ]),
            ),
            ("unknown", "ignored".into()),
        ]);
        let found = of(&attribute("h24", &plist(value))).unwrap();
        assert_eq!(found.looks, Some(Looks { light: 0, dark: 1 }));
        let entry = |picture, from| TimeEntry { picture, from };
        assert_eq!(
            found.schedule,
            Some(Schedule::Time(vec![entry(1, 0.25), entry(0, 0.75)]))
        );
    }

    #[test]
    fn sun() {
        // Whole numbers may be stored as integers.
        let value = dictionary([(
            "si",
            Value::Array(vec![dictionary([
                ("i", 3.into()),
                ("a", (-8).into()),
                ("z", 280.5.into()),
            ])]),
        )]);
        let found = of(&attribute("solar", &plist(value))).unwrap();
        assert_eq!(found.looks, None);
        let entry = SunEntry {
            picture: 3,
            elevation: -8.,
            azimuth: 280.5,
        };
        assert_eq!(found.schedule, Some(Schedule::Sun(vec![entry])));
    }

    #[test]
    fn malformed() {
        assert_eq!(of(""), None);
        assert_eq!(of("<x:xmpmeta"), None);
        assert_eq!(of(&xmp("")), None);
        for value in ["", "!!!", "AAAA", "YnBsaXN0MDA=", &APR[..60]] {
            assert_eq!(of(&attribute("apr", value)), None, "{value}");
        }
        assert_eq!(of(&attribute("apr", &plist("text".into()))), None);
        let empty = dictionary([("ti", Value::Array(Vec::new()))]);
        assert_eq!(of(&attribute("h24", &plist(empty))), None);
        // One broken property does not take the others with it.
        let both = xmp(&format!(
            "<rdf:Description xmlns:a=\"{NAMESPACE}\" a:solar=\"?\" a:apr=\"{APR}\"/>"
        ));
        assert_eq!(looks_of(&both), Some((0, 1)));
    }

    #[test]
    fn hostile_nesting() {
        let deep = "<a>".repeat(200_000) + &"</a>".repeat(200_000);
        assert_eq!(of(&deep), None);
        // A property list whose array holds itself.
        let mut list = b"bplist00".to_vec();
        list.extend([0xa1, 0x00, 8]);
        list.extend([0, 0, 0, 0, 0, 0, 1, 1]);
        list.extend(1u64.to_be_bytes());
        list.extend(0u64.to_be_bytes());
        list.extend(10u64.to_be_bytes());
        let value = base64::engine::general_purpose::STANDARD.encode(list);
        assert_eq!(of(&attribute("apr", &value)), None);
    }
}
