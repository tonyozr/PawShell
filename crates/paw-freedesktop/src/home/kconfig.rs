//! KDE's configuration files (KConfig's INI: `kdeglobals`, Plasma's
//! `appletsrc`): read, and changed in place, everything else in the file
//! kept as it was.
//!
//! Groups are paths: `[Containments][1][Wallpaper][org.kde.image][General]`
//! is `["Containments", "1", "Wallpaper", "org.kde.image", "General"]`.

use std::path::Path;

#[derive(Clone, Debug, Default)]
pub(super) struct KConfig {
    /// Lines before the first group (keys of the unnamed group).
    head: Vec<String>,
    groups: Vec<Group>,
}

#[derive(Clone, Debug)]
struct Group {
    path: Vec<String>,
    /// The lines after its header: `key=value`, comments, blanks.
    lines: Vec<String>,
}

impl KConfig {
    pub(super) fn read(path: &Path) -> Option<Self> {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| Self::parse(&text))
    }

    pub(super) fn parse(text: &str) -> Self {
        let mut config = Self::default();
        for line in text.lines() {
            if let Some(path) = header(line) {
                config.groups.push(Group {
                    path,
                    lines: Vec::new(),
                });
            } else if let Some(group) = config.groups.last_mut() {
                group.lines.push(line.to_string());
            } else {
                config.head.push(line.to_string());
            }
        }
        config
    }

    /// Group paths, in file order.
    pub(super) fn groups(&self) -> impl Iterator<Item = &[String]> {
        self.groups.iter().map(|g| g.path.as_slice())
    }

    /// A key's value (KConfig's escapes undone); a group may appear more
    /// than once, the last value counts.
    pub(super) fn get(&self, group: &[&str], key: &str) -> Option<String> {
        self.groups
            .iter()
            .filter(|g| same(&g.path, group))
            .flat_map(|g| g.lines.iter())
            .filter_map(|line| entry(line))
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| unescape(v))
            .next_back()
    }

    /// The keys and values of a group.
    pub(super) fn entries(&self, group: &[&str]) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for (key, value) in self
            .groups
            .iter()
            .filter(|g| same(&g.path, group))
            .flat_map(|g| g.lines.iter())
            .filter_map(|line| entry(line))
        {
            out.retain(|(k, _)| k != key);
            out.push((key.to_string(), unescape(value)));
        }
        out
    }

    /// Sets a key: in place where it is, else at the end of its group,
    /// else in a new group at the end of the file.
    pub(super) fn set(&mut self, group: &[&str], key: &str, value: &str) {
        let line = format!("{key}={}", escape(value));
        let last = self.groups.iter().rposition(|g| same(&g.path, group));
        let Some(index) = last else {
            self.groups.push(Group {
                path: group.iter().map(|s| s.to_string()).collect(),
                lines: vec![line, String::new()],
            });
            return;
        };
        let lines = &mut self.groups[index].lines;
        if let Some(at) = lines
            .iter()
            .position(|l| entry(l).is_some_and(|(k, _)| k == key))
        {
            lines[at] = line;
        } else {
            // Before the blank lines that end the group.
            let at = lines
                .iter()
                .rposition(|l| !l.trim().is_empty())
                .map_or(0, |i| i + 1);
            lines.insert(at, line);
        }
    }

    pub(super) fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.head {
            out.push_str(line);
            out.push('\n');
        }
        for group in &self.groups {
            for part in &group.path {
                out.push('[');
                out.push_str(part);
                out.push(']');
            }
            out.push('\n');
            for line in &group.lines {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }

    /// Writes the file whole, through a temporary one: a reader never sees
    /// half of it. The file stays the user's alone, as KConfig makes it.
    pub(super) fn write(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let tmp = path.with_extension("paw-tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(self.text().as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    }
}

fn same(path: &[String], group: &[&str]) -> bool {
    path.len() == group.len() && path.iter().zip(group).all(|(a, b)| a == b)
}

/// `[a][b]` → `["a", "b"]`; not a header → `None`.
fn header(line: &str) -> Option<Vec<String>> {
    let mut rest = line.trim();
    if !rest.starts_with('[') {
        return None;
    }
    let mut path = Vec::new();
    while let Some(inner) = rest.strip_prefix('[') {
        let end = inner.find(']')?;
        path.push(inner[..end].to_string());
        rest = &inner[end + 1..];
    }
    // `[$i]` after a header marks it immutable: not part of the name.
    path.retain(|p| !p.starts_with('$'));
    (rest.is_empty() && !path.is_empty()).then_some(path)
}

/// `key=value`; `key[$e]=` (flags) and `key[de]=` (translations) are
/// other keys, as KConfig keeps them.
fn entry(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    if line.starts_with('#') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    let key = key.trim_end();
    let key = key.strip_suffix("[$e]").unwrap_or(key);
    (!key.is_empty()).then_some((key, value))
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for (i, c) in value.chars().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            // Spaces at the ends would be trimmed when read.
            ' ' if i == 0 || i + 1 == value.chars().count() => out.push_str("\\s"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPLETSRC: &str = "\
[ActionPlugins][0]
RightButton;NoModifier=org.kde.contextmenu

[Containments][1]
activityId=8a02
lastScreen=0
plugin=org.kde.plasma.folder
wallpaperplugin=org.kde.image

[Containments][1][Wallpaper][org.kde.image][General]
FillMode=1
Image=file:///home/u/a b.png

[Containments][2]
activityId=
plugin=org.kde.panel
";

    #[test]
    fn reads_groups_and_keys() {
        let c = KConfig::parse(APPLETSRC);
        let image = ["Containments", "1", "Wallpaper", "org.kde.image", "General"];
        assert_eq!(c.get(&image, "FillMode").as_deref(), Some("1"));
        assert_eq!(
            c.get(&image, "Image").as_deref(),
            Some("file:///home/u/a b.png")
        );
        assert_eq!(
            c.get(&["Containments", "2"], "activityId").as_deref(),
            Some("")
        );
        assert_eq!(c.groups().count(), 4);
    }

    #[test]
    fn changes_only_what_it_sets() {
        let mut c = KConfig::parse(APPLETSRC);
        let image = ["Containments", "1", "Wallpaper", "org.kde.image", "General"];
        c.set(&image, "Image", "file:///b.png");
        c.set(&image, "Color", "0,0,0");
        c.set(&["Containments", "3", "General"], "x", " y");
        let text = c.text();
        assert!(text.starts_with(&APPLETSRC[..APPLETSRC.find("Image=").unwrap()]));
        assert!(text.contains("Image=file:///b.png\nColor=0,0,0\n\n[Containments][2]"));
        assert!(text.ends_with("[Containments][3][General]\nx=\\sy\n\n"));
        let again = KConfig::parse(&text);
        assert_eq!(
            again.get(&["Containments", "3", "General"], "x").as_deref(),
            Some(" y")
        );
    }
}
