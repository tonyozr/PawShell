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
//!
//! A new background fades in over the one before it. What a display shows is
//! therefore a pile of [`Layer`]s, mostly of one; those under a layer that
//! has fully arrived are let go. A change during a fade puts one more on
//! top, and nothing jumps. Only the very first background, when the shell
//! starts, is there at once: there is nothing before it to fade from. It
//! is read while the rest of the shell starts ([`First`]), so that the
//! desktop's window opens with it.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gpui::RenderImage;
use paw_core::{ReducedPicture, Wallpaper, WallpaperVersion};

/// A decoded picture, in the forms it is needed in.
#[derive(Clone)]
pub struct Picture {
    pub image: Arc<RenderImage>,
    /// Its size in pixels.
    pub size: (u32, u32),
    pub reduced: Arc<ReducedPicture>,
    /// Nothing shows through it.
    pub opaque: bool,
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
        let opaque = reduced.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
        // As GPUI draws it: BGRA.
        let mut pixels = image.into_rgba8();
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Self {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
            size,
            reduced: Arc::new(reduced),
            opaque,
            frost,
        }
    }
}

/// The background to start with, being read since early in `main`: a large
/// HEIC takes a third of a second, about as long as the rest of the start.
pub struct First {
    /// The display it is for, if that has a name.
    pub monitor: Option<String>,
    read: mpsc::Receiver<FirstRead>,
}

/// What came of [`First`].
pub struct FirstRead {
    key: PictureKey,
    file: Arc<paw_wallpaper::Source>,
    picture: Picture,
}

impl First {
    /// The desktop comes without its picture rather than later than this (a
    /// file in the cloud, say).
    const PATIENCE: Duration = Duration::from_secs(1);

    /// Starts reading what `monitor` is to show. `choose` as for
    /// [`Board::settle`].
    pub fn read(
        monitor: Option<String>,
        wallpaper: &Wallpaper,
        choose: impl Fn(&paw_wallpaper::Source) -> (usize, usize) + Send + 'static,
    ) -> Self {
        let (done, read) = mpsc::channel();
        if let Some(version) = wallpaper.version() {
            // What fails here is tried again, and logged, the usual way.
            std::thread::spawn(move || {
                let Ok(file) = paw_wallpaper::Source::open(&version.path) else {
                    return;
                };
                let picture = choose(&file).0;
                let Ok(decoded) = file.decode(picture) else {
                    return;
                };
                let decoded = Picture::new(decoded);
                // Written to meanwhile: may be half of each.
                if WallpaperVersion::of(version.path.clone()) == version {
                    let _ = done.send(FirstRead {
                        key: PictureKey {
                            file: version,
                            picture,
                        },
                        file: Arc::new(file),
                        picture: decoded,
                    });
                }
            });
        }
        Self { monitor, read }
    }

    /// Waits for what is left of it.
    pub fn wait(&self) -> Option<FirstRead> {
        let since = Instant::now();
        let read = self.read.recv_timeout(Self::PATIENCE).ok();
        log::info!(
            "first background: {} after waiting {:?}",
            if read.is_some() { "ready" } else { "not ready" },
            since.elapsed()
        );
        read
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

/// How long another background takes to fade in.
const ANOTHER: Duration = Duration::from_millis(800);
/// The same for another picture of the same dynamic wallpaper: mostly the
/// same view in another light, so it changes as light does.
const SAME_FILE: Duration = Duration::from_millis(2000);
/// Backgrounds on top of each other at most, however fast they change: each
/// may be a picture of many megabytes.
const MAX_LAYERS: usize = 4;

/// Something appearing gradually.
#[derive(Clone, Copy, Debug)]
pub struct Fade {
    since: Instant,
    over: Duration,
}

impl Fade {
    /// 0 to 1, slow at both ends.
    pub fn opacity(&self, now: Instant) -> f32 {
        if self.over.is_zero() {
            return 1.;
        }
        let gone = now.saturating_duration_since(self.since);
        let t = (gone.as_secs_f32() / self.over.as_secs_f32()).min(1.);
        t * t * (3. - 2. * t)
    }
}

/// A background, and its picture if any, fading in over the one below.
#[derive(Clone)]
pub struct Layer<P = Picture> {
    pub wallpaper: Wallpaper,
    picture: Option<(PictureKey, P)>,
    pub fade: Fade,
}

impl<P> Layer<P> {
    pub fn picture(&self) -> Option<&P> {
        self.picture.as_ref().map(|(_, p)| p)
    }

    fn key(&self) -> Option<&PictureKey> {
        self.picture.as_ref().map(|(key, _)| key)
    }
}

/// The layers still to be seen: not those under one that is all there.
fn visible<P>(layers: &[Layer<P>], now: Instant) -> &[Layer<P>] {
    let lowest = layers.iter().rposition(|l| l.fade.opacity(now) >= 1.);
    &layers[lowest.unwrap_or(0)..]
}

/// What a display shows, or the displays without a background of their own.
struct Place<P> {
    wanted: Wallpaper,
    version: Option<WallpaperVersion>,
    /// Bottom to top, never empty: the last is what is shown, or will be
    /// once it has faded in.
    layers: Vec<Layer<P>>,
    /// Has shown a background that was asked for, not just the plain colour
    /// the shell starts with. The first one does not fade in.
    started: bool,
}

impl<P> Place<P> {
    fn top(&self) -> &Layer<P> {
        self.layers.last().expect("a place always shows something")
    }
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
    /// How long that takes to fade in. Settle again then: what is below is
    /// dropped.
    pub fade: Duration,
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
        let common = Place {
            wanted: Wallpaper::default(),
            version: None,
            layers: vec![Layer {
                wallpaper: Wallpaper::default(),
                picture: None,
                fade: Fade {
                    since: Instant::now(),
                    over: Duration::ZERO,
                },
            }],
            started: false,
        };
        Self {
            files: HashMap::new(),
            pictures: HashMap::new(),
            places: HashMap::from([(None, common)]),
        }
    }

    /// A picture read beforehand. It is let go again unless it is wanted
    /// when the books are next settled.
    pub fn add(&mut self, key: PictureKey, file: S, picture: P) {
        self.files.insert(key.file.clone(), Slot::Ready(file));
        self.pictures.insert(key, Slot::Ready(picture));
    }

    /// The backgrounds as they are to be now, the common one (`None`)
    /// among them.
    pub fn set(&mut self, wanted: Vec<(Option<String>, Wallpaper)>) {
        self.places
            .retain(|id, _| wanted.iter().any(|(other, _)| other == id));
        // What a display without a place of its own has shown so far: it goes
        // on from there.
        let common = self.places.get(&None);
        let common = common.map(|p| (p.layers.clone(), p.started));
        for (id, wallpaper) in wanted {
            let version = wallpaper.version();
            match self.places.get_mut(&id) {
                Some(place) => {
                    place.wanted = wallpaper;
                    place.version = version;
                }
                None => {
                    let (layers, started) = common.clone().expect("the common background is there");
                    self.places.insert(
                        id,
                        Place {
                            wanted: wallpaper,
                            version,
                            layers,
                            started,
                        },
                    );
                }
            }
        }
    }

    /// Brings the books in line: `choose` says which picture of a file to
    /// show, and which instead if that one cannot be read.
    pub fn settle(&mut self, now: Instant, choose: impl Fn(&S) -> (usize, usize)) -> Settled<S, P> {
        let mut jobs = Vec::new();
        let mut changed = false;
        let mut fade = Duration::ZERO;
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
                let key = picture.as_ref().map(|(key, _)| key);
                let top = place.top();
                if top.wallpaper != place.wanted || top.key() != key {
                    let another_of_file = match (top.key(), key) {
                        (Some(a), Some(b)) => a.file == b.file && a.picture != b.picture,
                        _ => false,
                    };
                    let over = match (place.started, another_of_file) {
                        (false, _) => Duration::ZERO,
                        (true, true) => SAME_FILE,
                        (true, false) => ANOTHER,
                    };
                    place.layers.push(Layer {
                        wallpaper: place.wanted.clone(),
                        picture,
                        fade: Fade { since: now, over },
                    });
                    fade = fade.max(over);
                    changed = true;
                }
                place.started = true;
            }
            let hidden = place.layers.len() - visible(&place.layers, now).len();
            let too_many = place.layers.len().saturating_sub(MAX_LAYERS);
            place.layers.drain(..hidden.max(too_many));
            // Nothing is under the lowest for it to fade in over.
            place.layers[0].fade.over = Duration::ZERO;
            in_use.extend(place.layers.iter().filter_map(|l| l.key().cloned()));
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
            fade,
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

    fn place(&self, monitor: Option<&str>) -> &Place<P> {
        monitor
            .and_then(|m| self.places.get(&Some(m.to_string())))
            .or_else(|| self.places.get(&None))
            .expect("the common background is always there")
    }

    /// Whether a display shows a background that was asked for by now, not
    /// just the plain colour before it.
    pub fn started(&self, monitor: Option<&str>) -> bool {
        self.place(monitor).started
    }

    /// What a display shows, or fades to: the background, and its picture
    /// if any.
    pub fn shown(&self, monitor: Option<&str>) -> (&Wallpaper, Option<&P>) {
        let top = self.place(monitor).top();
        (&top.wallpaper, top.picture())
    }

    /// What there is to draw on a display now, bottom to top; more than one
    /// layer while a background fades in. The lowest is drawn whole.
    pub fn layers(&self, monitor: Option<&str>, now: Instant) -> &[Layer<P>] {
        visible(&self.place(monitor).layers, now)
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

impl Board {
    /// [`Board::add`], of the one the shell starts with.
    pub fn add_first(&mut self, first: FirstRead) {
        self.add(first.key, first.file, first.picture);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A file is its name, a picture its name and number.
    type TestBoard = Board<String, String>;

    /// Later than anything before, by more than a fade: each change in these
    /// tests finds the one before it done.
    fn later() -> Instant {
        use std::sync::atomic::{AtomicU32, Ordering};
        static CALLS: AtomicU32 = AtomicU32::new(0);
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        start + (SAME_FILE + ANOTHER) * CALLS.fetch_add(1, Ordering::Relaxed)
    }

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
            let jobs = board.settle(later(), |_| choice).jobs;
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
        let settled = board.settle(later(), |_| (1, 0));
        assert!(settled.jobs.is_empty() && !settled.changed);
    }

    #[test]
    fn the_same_file_another_picture() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        run(&mut board, (0, 0), |_| false);
        // The look turned dark: the old picture stays until the new one is
        // there and has faded in, and is let go then.
        let turning = board.settle(later(), |_| (1, 0));
        assert!(!turning.changed && turning.dropped.is_empty());
        assert_eq!(shown(&board, None).as_deref(), Some("a#0"));
        let [Job::Decode(_, key)] = &turning.jobs[..] else {
            panic!("{:?}", turning.jobs);
        };
        board.decoded(key, Some("a#1".into()));
        let turned = board.settle(later(), |_| (1, 0));
        assert!(turned.changed && turned.dropped.is_empty());
        assert_eq!(board.settle(later(), |_| (1, 0)).dropped, ["a#0"]);
        assert_eq!(shown(&board, None).as_deref(), Some("a#1"));
    }

    #[test]
    fn late_results_change_nothing() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        run(&mut board, (0, 0), |_| false);
        // Light, dark and light again before the dark picture is decoded.
        let jobs = board.settle(later(), |_| (1, 0)).jobs;
        let [Job::Decode(_, dark)] = &jobs[..] else {
            panic!("{jobs:?}");
        };
        assert!(board.settle(later(), |_| (0, 0)).jobs.is_empty());
        board.decoded(dark, Some("a#1".into()));
        let settled = board.settle(later(), |_| (0, 0));
        assert!(!settled.changed && settled.jobs.is_empty());
        assert_eq!(shown(&board, None).as_deref(), Some("a#0"));

        // Another file chosen while one is being opened.
        board.set(common("b"));
        let jobs = board.settle(later(), |_| (0, 0)).jobs;
        let [Job::Open(b)] = &jobs[..] else {
            panic!("{jobs:?}");
        };
        board.set(common("c"));
        run(&mut board, (0, 0), |_| false);
        board.opened(b, Some("b".into()));
        assert!(!board.settle(later(), |_| (0, 0)).changed);
        assert_eq!(shown(&board, None).as_deref(), Some("c#0"));
    }

    #[test]
    fn when_a_picture_cannot_be_read() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        // The primary one instead, and each tried once.
        assert_eq!(run(&mut board, (2, 0), |n| n == "a#2"), ["a#2", "a#0"]);
        assert_eq!(shown(&board, None).as_deref(), Some("a#0"));
        assert!(board.settle(later(), |_| (2, 0)).jobs.is_empty());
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
        assert_eq!(board.settle(later(), |_| (0, 0)).dropped, ["b#0"]);
    }

    #[test]
    fn placement_and_colour_change_at_once() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        run(&mut board, (0, 0), |_| false);
        let mut centred = picture("a");
        centred.fit = paw_core::WallpaperFit::Center;
        board.set(vec![(None, centred.clone())]);
        let settled = board.settle(later(), |_| (0, 0));
        assert!(settled.changed && settled.jobs.is_empty());
        assert_eq!(board.shown(None).0, &centred);
        // To no picture at all.
        board.set(vec![(None, Wallpaper::default())]);
        assert!(board.settle(later(), |_| (0, 0)).changed);
        assert_eq!(board.settle(later(), |_| (0, 0)).dropped, ["a#0"]);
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

    #[test]
    fn backgrounds_fade_into_each_other() {
        let start = later();
        let at = |ms| start + Duration::from_millis(ms);
        // Everything decoded at once.
        let show = |board: &mut TestBoard, path: &str, choice, now| {
            board.set(common(path));
            loop {
                let settled = board.settle(now, |_| (choice, 0));
                if settled.jobs.is_empty() {
                    return settled;
                }
                for job in settled.jobs {
                    match job {
                        Job::Open(v) => board.opened(&v, Some(v.path.display().to_string())),
                        Job::Decode(file, key) => {
                            board.decoded(&key, Some(format!("{file}#{}", key.picture)))
                        }
                    }
                }
            }
        };
        let drawn = |board: &TestBoard, now| -> Vec<(String, f32)> {
            let layers = board.layers(None, now).iter();
            layers
                .map(|l| {
                    (
                        l.picture().cloned().unwrap_or_default(),
                        l.fade.opacity(now),
                    )
                })
                .collect()
        };
        let mut board = TestBoard::new();
        // The first one is there at once.
        let first = show(&mut board, "a", 0, at(0));
        assert!(first.changed && first.fade.is_zero());
        assert_eq!(drawn(&board, at(0)), [("a#0".to_string(), 1.)]);

        // Another file: half there at half the time, the old one below.
        assert_eq!(show(&mut board, "b", 0, at(1000)).fade, ANOTHER);
        let both = drawn(&board, at(1400));
        assert_eq!(both[0], ("a#0".to_string(), 1.));
        assert!(both[1].0 == "b#0" && (both[1].1 - 0.5).abs() < 1e-3);
        // Meanwhile another picture of that file: over both, and slower.
        let settled = show(&mut board, "b", 1, at(1400));
        assert_eq!(settled.fade, SAME_FILE);
        assert!(settled.dropped.is_empty());
        assert_eq!(drawn(&board, at(1400)).len(), 3);
        // Covered for good, the lower ones go.
        assert_eq!(board.settle(at(1900), |_| (1, 0)).dropped, ["a#0"]);
        let over = board.settle(at(3500), |_| (1, 0));
        assert!(!over.changed && over.dropped == ["b#0"]);
        assert_eq!(drawn(&board, at(3500)), [("b#1".to_string(), 1.)]);

        // Changed faster than it can fade: no pile without end.
        for i in 0..10 {
            show(&mut board, &format!("c{i}"), 0, at(4000 + i));
        }
        assert_eq!(drawn(&board, at(4010)).len(), MAX_LAYERS);
        assert_eq!(drawn(&board, at(4010))[0].1, 1.);
    }

    #[test]
    fn read_beforehand_it_is_there_at_once() {
        let mut board = TestBoard::new();
        let key = PictureKey {
            file: WallpaperVersion::of("own".into()),
            picture: 1,
        };
        board.add(key, "own".into(), "own#1".into());
        board.set(vec![
            (Some("L".into()), picture("own")),
            (None, picture("common")),
        ]);
        let settled = board.settle(later(), |_| (1, 0));
        assert!(settled.changed && settled.fade.is_zero());
        assert_eq!(shown(&board, Some("L")).as_deref(), Some("own#1"));
        assert!(board.started(Some("L")) && !board.started(None));
        // Only the other one is still to be read.
        let common = WallpaperVersion::of("common".into());
        assert_eq!(settled.jobs, [Job::Open(common)]);
    }

    #[test]
    fn a_display_getting_its_own_goes_on_from_the_common_one() {
        let mut board = TestBoard::new();
        board.set(common("a"));
        run(&mut board, (0, 0), |_| false);
        let own = vec![(None, picture("a")), (Some("R".into()), picture("b"))];
        board.set(own);
        // Not read yet: no flash of plain colour.
        assert!(!board.settle(later(), |_| (0, 0)).changed);
        assert_eq!(shown(&board, Some("R")).as_deref(), Some("a#0"));
    }
}
