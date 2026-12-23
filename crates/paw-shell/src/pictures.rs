//! The desktops' pictures: from the wallpaper files the platform or the
//! config names to what is on the screen.
//!
//! A file is first looked into ([`paw_wallpaper::Source`]), then the
//! picture to show now is chosen and only that one decoded, both off the
//! UI thread. Until the new picture is ready a display keeps the one it
//! has. Everyone who needs the wallpaper (the desktop, the menu bar's
//! contrast, the glass, Mica) takes it from the one decoded [`Picture`].
//!
//! [`Board`] keeps the books and does nothing itself: it says what is to be
//! read, and is told what came of it. A result is filed under what it is a
//! picture of, so one that comes late never takes the place of a newer
//! choice.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use gpui::RenderImage;
use paw_core::{ReducedPicture, Wallpaper, WallpaperVersion};

/// A decoded picture, in the forms it is needed in.
#[derive(Clone)]
pub struct Picture {
    pub image: Arc<RenderImage>,
    /// Its size in pixels.
    pub size: (u32, u32),
    pub reduced: Arc<ReducedPicture>,
    /// Blurred, for the glass.
    pub frost: Option<Arc<RenderImage>>,
}

/// Longest side of [`Picture::reduced`].
const REDUCED: u32 = 1024;

impl Picture {
    /// From the decoded file (off the UI thread).
    pub fn new(image: image::DynamicImage) -> Self {
        // No larger than any display needs.
        const MAX: u32 = 8192;
        let image = if image.width() > MAX || image.height() > MAX {
            image.resize(MAX, MAX, image::imageops::FilterType::Triangle)
        } else {
            image
        };
        let size = (image.width(), image.height());
        let small = if size.0 > REDUCED || size.1 > REDUCED {
            image.thumbnail(REDUCED, REDUCED)
        } else {
            image.clone()
        };
        let frost = paw_ui::render_image(crate::frost::prepare(&small));
        let small = small.into_rgba8();
        let reduced = ReducedPicture {
            original: size,
            width: small.width(),
            height: small.height(),
            rgba: small.into_raw(),
        };
        // As GPUI draws it: BGRA.
        let mut pixels = image.into_rgba8();
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Self {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
            size,
            reduced: Arc::new(reduced),
            frost,
        }
    }
}

/// One picture of one version of a file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PictureKey {
    pub file: WallpaperVersion,
    pub picture: usize,
}

enum Slot<T> {
    Reading,
    Ready(T),
    Failed,
}

/// What a display shows, or the displays without a background of their own.
struct Place<P> {
    wanted: Wallpaper,
    version: Option<WallpaperVersion>,
    shown: Wallpaper,
    picture: Option<(PictureKey, P)>,
}

/// Something to read, off the UI thread.
#[derive(Debug, PartialEq)]
pub enum Job<S> {
    /// Then [`Board::opened`].
    Open(WallpaperVersion),
    /// Then [`Board::decoded`].
    Decode(S, PictureKey),
}

/// What [`Board::settle`] found.
pub struct Settled<S, P> {
    pub jobs: Vec<Job<S>>,
    /// Pictures nobody shows any more.
    pub dropped: Vec<P>,
    /// Some display shows something else than before.
    pub changed: bool,
}

/// `S`: an opened file. `P`: a decoded picture. (Others in the tests.)
pub struct Board<S = Arc<paw_wallpaper::Source>, P = Picture> {
    files: HashMap<WallpaperVersion, Slot<S>>,
    /// Those shown or about to be: no others are kept.
    pictures: HashMap<PictureKey, Slot<P>>,
    /// By display id; `None`: the common background.
    places: HashMap<Option<String>, Place<P>>,
}

impl<S: Clone, P: Clone> Board<S, P> {
    pub fn new() -> Self {
        let mut board = Self {
            files: HashMap::new(),
            pictures: HashMap::new(),
            places: HashMap::new(),
        };
        board.set(vec![(None, Wallpaper::default())]);
        board
    }

    /// The backgrounds as they are to be now, the common one (`None`)
    /// among them.
    pub fn set(&mut self, wanted: Vec<(Option<String>, Wallpaper)>) {
        self.places
            .retain(|id, _| wanted.iter().any(|(other, _)| other == id));
        for (id, wallpaper) in wanted {
            let version = wallpaper.version();
            match self.places.get_mut(&id) {
                Some(place) => {
                    place.wanted = wallpaper;
                    place.version = version;
                }
                None => {
                    // Until it is read: only its colour.
                    let shown = Wallpaper {
                        image: None,
                        ..wallpaper.clone()
                    };
                    self.places.insert(
                        id,
                        Place {
                            wanted: wallpaper,
                            version,
                            shown,
                            picture: None,
                        },
                    );
                }
            }
        }
    }

    /// Brings the books in line: `choose` says which picture of a file to
    /// show, and which instead if that one cannot be read.
    pub fn settle(&mut self, choose: impl Fn(&S) -> (usize, usize)) -> Settled<S, P> {
        let mut jobs = Vec::new();
        let mut changed = false;
        let mut in_use = Vec::new();
        for place in self.places.values_mut() {
            let ready = match &place.version {
                None => Some(None),
                Some(version) => match self.files.get(version) {
                    None => {
                        self.files.insert(version.clone(), Slot::Reading);
                        jobs.push(Job::Open(version.clone()));
                        None
                    }
                    Some(Slot::Reading) => None,
                    Some(Slot::Failed) => Some(None),
                    Some(Slot::Ready(file)) => {
                        let (first, instead) = choose(file);
                        let mut found = Some(None);
                        for picture in [first, instead] {
                            let key = PictureKey {
                                file: version.clone(),
                                picture,
                            };
                            in_use.push(key.clone());
                            match self.pictures.get(&key) {
                                None => {
                                    self.pictures.insert(key.clone(), Slot::Reading);
                                    jobs.push(Job::Decode(file.clone(), key));
                                    found = None;
                                }
                                Some(Slot::Reading) => found = None,
                                Some(Slot::Failed) => continue,
                                Some(Slot::Ready(p)) => found = Some(Some((key, p.clone()))),
                            }
                            break;
                        }
                        found
                    }
                },
            };
            // Not read yet: what is there stays, whole.
            if let Some(picture) = ready {
                let key = |p: &Option<(PictureKey, P)>| p.as_ref().map(|(key, _)| key.clone());
                if place.shown != place.wanted || key(&place.picture) != key(&picture) {
                    place.shown = place.wanted.clone();
                    place.picture = picture;
                    changed = true;
                }
            }
            in_use.extend(place.picture.iter().map(|(key, _)| key.clone()));
        }
        let versions: Vec<_> = self.places.values().map(|p| p.version.as_ref()).collect();
        self.files.retain(|v, _| versions.contains(&Some(v)));
        let dropped = self
            .pictures
            .extract_if(|key, _| !in_use.contains(key))
            .filter_map(|(_, slot)| match slot {
                Slot::Ready(picture) => Some(picture),
                _ => None,
            })
            .collect();
        Settled {
            jobs,
            dropped,
            changed,
        }
    }

    /// A file was looked into, or (`None`) could not be. Settle then.
    pub fn opened(&mut self, version: &WallpaperVersion, file: Option<S>) {
        if let Some(slot) = self.files.get_mut(version) {
            *slot = file.map_or(Slot::Failed, Slot::Ready);
        }
    }

    /// A picture was decoded, or (`None`) could not be. Settle then.
    pub fn decoded(&mut self, key: &PictureKey, picture: Option<P>) {
        if let Some(slot) = self.pictures.get_mut(key) {
            *slot = picture.map_or(Slot::Failed, Slot::Ready);
        }
    }

    /// What a display shows: the background, and its picture if any.
    pub fn shown(&self, monitor: Option<&str>) -> (&Wallpaper, Option<&P>) {
        let place = monitor
            .and_then(|m| self.places.get(&Some(m.to_string())))
            .or_else(|| self.places.get(&None))
            .expect("the common background is always there");
        (&place.shown, place.picture.as_ref().map(|(_, p)| p))
    }

    /// The files wanted now, as they were when last looked at.
    pub fn versions(&self) -> Vec<WallpaperVersion> {
        self.places
            .values()
            .filter_map(|p| p.version.clone())
            .collect()
    }

    /// The files wanted now that are open, the common background's first.
    pub fn files(&self) -> Vec<&S> {
        let common = self.places.get(&None);
        common
            .into_iter()
            .chain(self.places.values())
            .filter_map(|p| match self.files.get(p.version.as_ref()?)? {
                Slot::Ready(file) => Some(file),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A file is its name, a picture its name and number.
    type TestBoard = Board<String, String>;

    fn picture(path: &str) -> Wallpaper {
        Wallpaper {
            image: Some(PathBuf::from(path)),
            ..Default::default()
        }
    }

    fn common(path: &str) -> Vec<(Option<String>, Wallpaper)> {
        vec![(None, picture(path))]
    }

    /// Does what the jobs say, but for pictures `broken` says cannot be
    /// read. Returns the names of the pictures decoded.
    fn run(
        board: &mut TestBoard,
        choice: (usize, usize),
        broken: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut decoded = Vec::new();
        loop {
            let jobs = board.settle(|_| choice).jobs;
            if jobs.is_empty() {
                return decoded;
            }
            for job in jobs {
                match job {
                    Job::Open(version) => {
                        let name = version.path.display().to_string();
                        board.opened(&version, (!broken(&name)).then_some(name));
                    }
                    Job::Decode(file, key) => {
                        let name = format!("{file}#{}", key.picture);
                        board.decoded(&key, (!broken(&name)).then(|| name.clone()));
                        decoded.push(name);
                    }
                }
            }
        }
    }

    fn shown(board: &TestBoard, monitor: Option<&str>) -> Option<String> {
        board.shown(monitor).1.cloned()
    }

    #[test]
    fn one_picture_at_a_time() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        assert_eq!(run(&mut board, (1, 0), |_| false), ["a#1"]);
        assert_eq!(shown(&board, None).as_deref(), Some("a#1"));
        // Nothing new, nothing done: an accent colour changed, say.
        board.set(common("a"));
        let settled = board.settle(|_| (1, 0));
        assert!(settled.jobs.is_empty() && !settled.changed);
    }

    #[test]
    fn the_same_file_another_picture() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        run(&mut board, (0, 0), |_| false);
        // The look turned dark: the old picture stays until the new one is
        // there, and is let go then.
        let turning = board.settle(|_| (1, 0));
        assert!(!turning.changed && turning.dropped.is_empty());
        assert_eq!(shown(&board, None).as_deref(), Some("a#0"));
        let [Job::Decode(_, key)] = &turning.jobs[..] else {
            panic!("{:?}", turning.jobs);
        };
        board.decoded(key, Some("a#1".into()));
        let turned = board.settle(|_| (1, 0));
        assert!(turned.changed);
        assert_eq!(turned.dropped, ["a#0"]);
        assert_eq!(shown(&board, None).as_deref(), Some("a#1"));
    }

    #[test]
    fn late_results_change_nothing() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        run(&mut board, (0, 0), |_| false);
        // Light, dark and light again before the dark picture is decoded.
        let jobs = board.settle(|_| (1, 0)).jobs;
        let [Job::Decode(_, dark)] = &jobs[..] else {
            panic!("{jobs:?}");
        };
        assert!(board.settle(|_| (0, 0)).jobs.is_empty());
        board.decoded(dark, Some("a#1".into()));
        let settled = board.settle(|_| (0, 0));
        assert!(!settled.changed && settled.jobs.is_empty());
        assert_eq!(shown(&board, None).as_deref(), Some("a#0"));

        // Another file chosen while one is being opened.
        board.set(common("b"));
        let jobs = board.settle(|_| (0, 0)).jobs;
        let [Job::Open(b)] = &jobs[..] else {
            panic!("{jobs:?}");
        };
        board.set(common("c"));
        run(&mut board, (0, 0), |_| false);
        board.opened(b, Some("b".into()));
        assert!(!board.settle(|_| (0, 0)).changed);
        assert_eq!(shown(&board, None).as_deref(), Some("c#0"));
    }

    #[test]
    fn when_a_picture_cannot_be_read() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        // The primary one instead, and each tried once.
        assert_eq!(run(&mut board, (2, 0), |n| n == "a#2"), ["a#2", "a#0"]);
        assert_eq!(shown(&board, None).as_deref(), Some("a#0"));
        assert!(board.settle(|_| (2, 0)).jobs.is_empty());
        // Not that one either, nor a file: the colour.
        board.set(common("b"));
        run(&mut board, (2, 0), |n| n.contains('#'));
        assert_eq!(shown(&board, None), None);
        assert_eq!(board.shown(None).0, &picture("b"));
        board.set(common("a"));
        run(&mut board, (2, 0), |_| false);
        board.set(common("c"));
        run(&mut board, (2, 0), |n| n == "c");
        assert_eq!(shown(&board, None), None);
    }

    #[test]
    fn displays_share_pictures() {
        let mut board = TestBoard::new();
        let wanted = |left: &str, right: &str| {
            vec![
                (None, picture(left)),
                (Some("L".into()), picture(left)),
                (Some("R".into()), picture(right)),
            ]
        };
        board.set(wanted("a", "a"));
        assert_eq!(run(&mut board, (0, 0), |_| false), ["a#0"]);
        board.set(wanted("a", "b"));
        assert_eq!(run(&mut board, (0, 0), |_| false), ["b#0"]);
        assert_eq!(shown(&board, Some("L")).as_deref(), Some("a#0"));
        assert_eq!(shown(&board, Some("R")).as_deref(), Some("b#0"));
        // One that has none of its own, or was just plugged in.
        assert_eq!(shown(&board, Some("new")).as_deref(), Some("a#0"));
        // Unplugged: its picture goes.
        board.set(wanted("a", "b")[..2].to_vec());
        assert_eq!(board.settle(|_| (0, 0)).dropped, ["b#0"]);
    }

    #[test]
    fn placement_and_colour_change_at_once() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        run(&mut board, (0, 0), |_| false);
        let mut centred = picture("a");
        centred.fit = paw_core::WallpaperFit::Center;
        board.set(vec![(None, centred.clone())]);
        let settled = board.settle(|_| (0, 0));
        assert!(settled.changed && settled.jobs.is_empty());
        assert_eq!(board.shown(None).0, &centred);
        // To no picture at all.
        board.set(vec![(None, Wallpaper::default())]);
        assert_eq!(board.settle(|_| (0, 0)).dropped, ["a#0"]);
        assert_eq!(shown(&board, None), None);
    }

    #[test]
    fn a_file_replaced_in_place() {
        let path = std::env::temp_dir().join(format!("paw-replaced-{}", std::process::id()));
        let path_text = path.display().to_string();
        std::fs::write(&path, "one").unwrap();
        let mut board = TestBoard::new();
        board.set(common(&path_text));
        run(&mut board, (0, 0), |_| false);
        std::fs::write(&path, "another").unwrap();
        assert!(board.versions() != [WallpaperVersion::of(path.clone())]);
        board.set(common(&path_text));
        assert_eq!(run(&mut board, (0, 0), |_| false).len(), 1);
        std::fs::remove_file(&path).unwrap();
    }
}
