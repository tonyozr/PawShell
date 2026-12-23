//! How the screen is cut: areas, and what the cuts do to them.

pub const MOST: usize = 8;
/// The least width and height of an area.
pub const LEAST: (i32, i32) = (640, 480);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    pub fn has(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }

    /// The two areas a cut makes, or none if one would be too small. `at`
    /// is of the screen: x for a vertical cut.
    pub fn cut(&self, vertical: bool, at: i32) -> Option<[Area; 2]> {
        let (mut a, mut b) = (*self, *self);
        if vertical {
            a.w = at - self.x;
            (b.x, b.w) = (at, self.w - a.w);
        } else {
            a.h = at - self.y;
            (b.y, b.h) = (at, self.h - a.h);
        }
        let fits = |a: &Area| a.w >= LEAST.0 && a.h >= LEAST.1;
        (fits(&a) && fits(&b)).then_some([a, b])
    }
}

/// The areas of a panel that was of size `from` and is `to` now: each edge
/// at the same share of the length. None if one gets too small.
#[cfg_attr(windows, allow(dead_code))]
pub fn fit(areas: &[Area], from: (i32, i32), to: (i32, i32)) -> Option<Vec<Area>> {
    let edge = |v: i32, from: i32, to: i32| {
        if v == from {
            return to;
        }
        (i64::from(v) * i64::from(to) / i64::from(from.max(1))) as i32 / 2 * 2
    };
    let one = |a: &Area| {
        let (x, y) = (edge(a.x, from.0, to.0), edge(a.y, from.1, to.1));
        Area {
            x,
            y,
            w: edge(a.x + a.w, from.0, to.0) - x,
            h: edge(a.y + a.h, from.1, to.1) - y,
        }
    };
    let new: Vec<Area> = areas.iter().map(one).collect();
    (new.iter().all(|a| a.w >= LEAST.0 && a.h >= LEAST.1)).then_some(new)
}

/// How near a share is for the cut to stick to it.
const NEAR: i32 = 28;

/// Where a cut near `at` goes: to a share of the length if one is near
/// (which is told), else where it is. Even, as screens' sizes are.
pub fn snap(from: i32, length: i32, at: i32) -> (i32, Option<(i32, i32)>) {
    let even = |v: i32| v / 2 * 2;
    // From the plainest: 1/2 before 2/4.
    let shares = (2..=6).flat_map(|of| (1..of).map(move |n| (n, of)));
    let near = shares
        .map(|(n, of)| (((at - from) - length * n / of).abs(), (n, of)))
        .min_by_key(|s| s.0)
        .filter(|s| s.0 <= NEAR);
    match near {
        Some((_, (n, of))) => (from + even((length * n + of / 2) / of), Some((n, of))),
        None => (from + even(at - from), None),
    }
}

/// An area, or a cut and what is on its two sides.
#[derive(Clone, PartialEq, Debug)]
pub enum Node {
    Whole(Area),
    Cut(Area, Box<[Node; 2]>),
}

impl Node {
    fn area(&self) -> Area {
        match self {
            Node::Whole(a) | Node::Cut(a, _) => *a,
        }
    }

    pub fn areas(&self) -> Vec<Area> {
        match self {
            Node::Whole(a) => vec![*a],
            Node::Cut(_, sides) => sides.iter().flat_map(Node::areas).collect(),
        }
    }

    /// Cuts the area at the point. False if that is not possible.
    pub fn cut(&mut self, (x, y): (i32, i32), vertical: bool, at: i32) -> bool {
        if self.areas().len() >= MOST {
            return false;
        }
        let mut node = self;
        while let Node::Cut(_, sides) = node {
            let second = !sides[0].area().has(x, y);
            node = &mut sides[usize::from(second)];
        }
        let area = node.area();
        let Some(sides) = area.cut(vertical, at) else {
            return false;
        };
        *node = Node::Cut(area, Box::new(sides.map(Node::Whole)));
        true
    }

    /// Takes away the cut that made the area at the point.
    pub fn join(&mut self, (x, y): (i32, i32)) {
        let Node::Cut(area, sides) = self else {
            return;
        };
        let side = &mut sides[usize::from(!sides[0].area().has(x, y))];
        match side {
            Node::Whole(_) => *self = Node::Whole(*area),
            Node::Cut(..) => side.join((x, y)),
        }
    }

    /// The cuts that make these areas of the whole.
    pub fn from(whole: Area, areas: &[Area]) -> Option<Node> {
        if let [one] = areas {
            return (*one == whole).then_some(Node::Whole(whole));
        }
        for a in areas {
            for (vertical, at) in [(true, a.x), (false, a.y)] {
                let Some([one, two]) = whole.cut(vertical, at) else {
                    continue;
                };
                let first = |a: &&Area| if vertical { a.x < at } else { a.y < at };
                let (left, right): (Vec<_>, Vec<_>) = areas.iter().partition(first);
                if let (Some(l), Some(r)) = (Node::from(one, &left), Node::from(two, &right)) {
                    return Some(Node::Cut(whole, Box::new([l, r])));
                }
            }
        }
        None
    }
}

/// What to show: the areas, one for not split, and whether a frame may be
/// shown torn to be there sooner.
#[derive(Clone, PartialEq, Debug)]
pub struct Layout {
    pub areas: Vec<Area>,
    pub tear: bool,
}

impl Layout {
    pub fn text(&self) -> String {
        let mut parts: Vec<_> = self
            .areas
            .iter()
            .map(|a| format!("{},{},{},{}", a.x, a.y, a.w, a.h))
            .collect();
        if self.tear {
            parts.push("tear".into());
        }
        parts.join(";")
    }

    /// Only what can be got by cutting a screen of this size: it comes from
    /// a program with fewer rights.
    pub fn parse(text: &str, (w, h): (i32, i32)) -> Option<Layout> {
        let (mut areas, mut tear) = (Vec::new(), false);
        for part in text.split(';') {
            if part == "tear" {
                tear = true;
                continue;
            }
            let numbers: Vec<i32> = part
                .split(',')
                .map(|n| n.parse().ok())
                .collect::<Option<_>>()?;
            let [x, y, w, h] = numbers[..] else {
                return None;
            };
            areas.push(Area { x, y, w, h });
            if areas.len() > MOST {
                return None;
            }
        }
        let whole = Area { x: 0, y: 0, w, h };
        Node::from(whole, &areas)?;
        Some(Layout { areas, tear })
    }
}

/// What a monitor of the Windows driver says of itself. `mm` is the size of the area; the colours
/// and brightness are those of the panel it was made for (Odyssey Neo G9),
/// for programs to fit HDR to it. The number is also of the area's size, so
/// that Windows does not take it for one of another size it knew.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn edid(index: usize, area: &Area, hz: u32, mm: (i32, i32)) -> [u8; 256] {
    fn check(block: &mut [u8]) {
        let sum = block[..127].iter().fold(0u8, |s, b| s.wrapping_add(*b));
        block[127] = 0u8.wrapping_sub(sum);
    }
    fn words(to: &mut [u8], tag: u8, text: &str) {
        to[3] = tag;
        to[5..18].fill(b' ');
        to[5..5 + text.len()].copy_from_slice(text.as_bytes());
        to[5 + text.len()] = b'\n';
    }
    let mut e = [0; 256];
    e[1..7].fill(0xff);
    let id = "PAW"
        .bytes()
        .fold(0u16, |id, c| id << 5 | u16::from(c - b'@'));
    e[8..10].copy_from_slice(&id.to_be_bytes());
    (e[10], e[11]) = (index as u8 + 1, 0x50);
    e[12..14].copy_from_slice(&(area.w as u16).to_le_bytes());
    e[14..16].copy_from_slice(&(area.h as u16).to_le_bytes());
    // Of 2026, EDID 1.4, 10 bits a colour.
    (e[16], e[17], e[18], e[19], e[20]) = (1, 36, 1, 4, 0xb5);
    e[21] = (mm.0 / 10).clamp(1, 255) as u8;
    e[22] = (mm.1 / 10).clamp(1, 255) as u8;
    (e[23], e[24]) = (0x78, 0x3a);
    e[25..35].copy_from_slice(&[0xc7, 0x25, 0xb1, 0x4b, 0x46, 0xa8, 0x26, 0x0e, 0x50, 0x54]);
    e[38..54].fill(1);
    // The timing here holds up to 4095 pixels. The driver tells the mode
    // itself, so for a wider one it is only something valid.
    let (w, h) = if area.w <= 4095 {
        (area.w, area.h)
    } else {
        (1920, 1080)
    };
    let (more_w, more_h) = (160, 41);
    let clock = ((w + more_w) as i64 * (h + more_h) as i64 * 60 / 10_000).min(65_535) as u16;
    let d = &mut e[54..72];
    d[..2].copy_from_slice(&clock.to_le_bytes());
    let high = |a: i32, b: i32| ((a >> 8) << 4 | b >> 8) as u8;
    (d[2], d[3], d[4]) = (w as u8, more_w as u8, high(w, more_w));
    (d[5], d[6], d[7]) = (h as u8, more_h as u8, high(h, more_h));
    (d[8], d[9], d[10]) = (48, 32, 0x35);
    (d[12], d[13], d[14]) = (mm.0 as u8, mm.1 as u8, high(mm.0.min(4095), mm.1.min(4095)));
    d[17] = 0x1a;
    let d = &mut e[72..90];
    d[3] = 0xfd;
    d[5..12].copy_from_slice(&[48, hz.clamp(60, 255) as u8, 30, 250, 98, 1, b'\n']);
    d[12..].fill(b' ');
    words(&mut e[90..108], 0xfc, &format!("PawSplit {}", index + 1));
    words(&mut e[108..126], 0xff, &format!("PAWSPLIT{}", index + 1));
    e[126] = 1;
    // BT.2020, and HDR10 with the panel's brightness.
    e[128..143].copy_from_slice(&[2, 3, 15, 0, 0xe3, 5, 0xc0, 0, 0xe6, 6, 5, 1, 0x8b, 0x73, 2]);
    let (one, two) = e.split_at_mut(128);
    check(one);
    check(two);
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: Area = Area {
        x: 0,
        y: 0,
        w: 5120,
        h: 1440,
    };

    fn three() -> Node {
        let mut n = Node::Whole(WHOLE);
        assert!(n.cut((100, 100), true, 2560));
        assert!(n.cut((3000, 100), false, 720));
        n
    }

    #[test]
    fn cuts_only_the_area_under_the_pointer() {
        let a = |x, y, w, h| Area { x, y, w, h };
        let want = [
            a(0, 0, 2560, 1440),
            a(2560, 0, 2560, 720),
            a(2560, 720, 2560, 720),
        ];
        assert_eq!(three().areas(), want);
    }

    #[test]
    fn joins_what_a_cut_made() {
        let mut n = three();
        n.join((3000, 1000));
        assert_eq!(n.areas().len(), 2);
        n.join((3000, 1000));
        assert_eq!(n, Node::Whole(WHOLE));
        n.join((3000, 1000));
        assert_eq!(n, Node::Whole(WHOLE));
    }

    #[test]
    fn refuses_small_and_too_many() {
        let mut n = Node::Whole(WHOLE);
        assert!(!n.cut((0, 0), true, 600));
        assert!(!n.cut((0, 0), false, 1000));
        let mut cuts = 0;
        for _ in 0..3 {
            for a in n.areas() {
                cuts += i32::from(n.cut((a.x, a.y), true, a.x + a.w / 2));
            }
        }
        assert_eq!((cuts, n.areas().len()), (7, 8));
        assert!(!n.cut((0, 0), false, 720));
    }

    #[test]
    fn sticks_to_shares() {
        assert_eq!(snap(0, 5120, 2550), (2560, Some((1, 2))));
        assert_eq!(snap(0, 5120, 1700), (1706, Some((1, 3))));
        assert_eq!(snap(2560, 2560, 3190), (3200, Some((1, 4))));
        assert_eq!(snap(0, 1440, 963), (960, Some((2, 3))));
        assert_eq!(snap(0, 5120, 2101), (2100, None));
    }

    #[test]
    fn fits_another_size_of_the_panel() {
        let areas = three().areas();
        let fitted = fit(&areas, (5120, 1440), (3841, 1081)).unwrap();
        let a = |x, y, w, h| Area { x, y, w, h };
        let want = [
            a(0, 0, 1920, 1081),
            a(1920, 0, 1921, 540),
            a(1920, 540, 1921, 541),
        ];
        assert_eq!(fitted, want);
        assert_eq!(fit(&areas, (5120, 1440), (5120, 1440)), Some(areas.clone()));
        assert_eq!(fit(&areas, (5120, 1440), (1024, 768)), None);
        // Still cuts of the whole.
        let whole = a(0, 0, 3841, 1081);
        assert!(Node::from(whole, &fitted).is_some());
    }

    #[test]
    fn text_goes_there_and_back() {
        let layout = Layout {
            areas: three().areas(),
            tear: true,
        };
        assert_eq!(Layout::parse(&layout.text(), (5120, 1440)), Some(layout));
        assert_eq!(
            Node::from(WHOLE, &three().areas()).unwrap().areas(),
            three().areas()
        );
    }

    #[test]
    fn refuses_what_is_not_cuts_of_the_screen() {
        for bad in [
            "",
            "tear",
            "0,0,2560,1440",
            "0,0,2560,1440;2560,0,2560,1400",
            "0,0,2560,1440;0,0,2560,1440",
            "0,0,2560,1440;2560,0,2560,1440;0,0,5120,1440",
            "-2560,0,7680,1440",
            "0,0,99999999999,1",
            "0,0,2147483647,1440;2147483647,0,2147483647,1440",
        ] {
            assert_eq!(Layout::parse(bad, (5120, 1440)), None, "{bad}");
        }
    }

    #[test]
    fn edid_is_valid() {
        for (i, a) in three().areas().iter().chain([&WHOLE]).enumerate() {
            let e = edid(i, a, 240, (600, 340));
            let sum = |b: &[u8]| b.iter().fold(0u8, |s, b| s.wrapping_add(*b));
            assert_eq!((sum(&e[..128]), sum(&e[128..])), (0, 0));
            assert_eq!(&e[95..105], format!("PawSplit {}", i + 1).as_bytes());
        }
        let e = edid(0, &three().areas()[0], 240, (600, 340));
        let w = i32::from(e[56]) | i32::from(e[58] >> 4) << 8;
        let h = i32::from(e[59]) | i32::from(e[61] >> 4) << 8;
        assert_eq!((w, h), (2560, 1440));
    }
}
