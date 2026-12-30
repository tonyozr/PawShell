//! How much the user uses apps, as the platforms keep it, and what their
//! file search answers: the parts that are the same everywhere, and the
//! formats of freedesktop systems.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// How much an app is used, by how often it was started and when last: a
/// month without it halves the count.
pub fn score(runs: u32, last: SystemTime, now: SystemTime) -> f32 {
    const HALVES_IN: f32 = 30. * 24. * 3600.;
    let age = now.duration_since(last).unwrap_or(Duration::ZERO);
    runs as f32 * 0.5f32.powf(age.as_secs_f32() / HALVES_IN)
}

/// Desktop file ids and scores from GNOME Shell's `application_state`.
pub fn gnome_scores(xml: &str) -> HashMap<String, f32> {
    tags(xml, "application")
        .filter_map(|tag| {
            let score: f32 = attribute(tag, "score")?.parse().ok()?;
            (score > 0.).then_some((attribute(tag, "id")?, score))
        })
        .collect()
}

/// The path of a `file:` URI.
pub fn file_of_uri(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&b, after)) = rest.split_first() {
        let code = (b == b'%')
            .then(|| after.get(..2))
            .flatten()
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match code {
            Some(code) => {
                bytes.push(code);
                rest = &after[2..];
            }
            None => {
                bytes.push(b);
                rest = after;
            }
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    path.starts_with('/').then(|| path.into())
}

/// Files in what a search program printed: a path or a `file:` URI a line.
pub fn printed_files(output: &str) -> Vec<PathBuf> {
    output
        .lines()
        .map(str::trim)
        .filter_map(|line| match line.starts_with('/') {
            true => Some(line.into()),
            false => file_of_uri(line),
        })
        .collect()
}

/// The start tags `<name …>` of a document.
fn tags<'a>(xml: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    xml.split('<').filter_map(move |part| {
        let tag = part.split('>').next()?.strip_prefix(name)?;
        tag.starts_with(char::is_whitespace).then_some(tag)
    })
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag
        .match_indices(name)
        .find(|(i, _)| {
            tag[..*i].ends_with(char::is_whitespace) && tag[i + name.len()..].starts_with("=\"")
        })?
        .0
        + name.len()
        + 2;
    let value = &tag[at..at + tag[at..].find('"')?];
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_habits_fade() {
        let now = SystemTime::now();
        let ago = |days: u64| now - Duration::from_secs(days * 24 * 3600);
        assert_eq!(score(8, now, now), 8.);
        assert!((score(8, ago(30), now) - 4.).abs() < 0.01);
        assert!(score(3, ago(1), now) > score(40, ago(180), now));
        // A clock set back.
        assert_eq!(score(2, now + Duration::from_secs(60), now), 2.);
    }

    #[test]
    fn reads_gnome_shells_scores() {
        let scores = gnome_scores(
            r#"<?xml version="1.0"?><application-state><context id="">
            <application id="org.gnome.Nautilus.desktop" score="12.5" last-seen="1790000000"/>
            <application id="never.desktop" score="0" last-seen="1"/>
            </context></application-state>"#,
        );
        assert_eq!(scores.len(), 1);
        assert_eq!(scores["org.gnome.Nautilus.desktop"], 12.5);
    }

    #[test]
    fn reads_what_search_programs_print() {
        let files = printed_files("Files:\n  file:///home/me/a%20b.txt\n/home/me/c.txt\n\n100%\n");
        assert_eq!(
            files,
            [PathBuf::from("/home/me/a b.txt"), "/home/me/c.txt".into()]
        );
        assert_eq!(file_of_uri("file:///50%"), Some("/50%".into()));
    }
}
