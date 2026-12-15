//! Old-school widgets, as Window Maker's dockapps were: 64×64, a grey
//! face with sunken wells, LCD digits and a pixel font, drawn as one
//! picture. The shell frames them and enlarges them whole times.

use x11rb::protocol::xproto::EventMask;

use crate::dockapp::{DockApp, Result, Spec, Widget};
use crate::pixels::{Canvas, FACE};
use crate::stats;

const SIZE: usize = 64;

/// The time on LCD digits, the date under it.
pub struct LcdClock;

const DAYS: [&str; 7] = ["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"];
const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];

impl Widget for LcdClock {
    fn spec(&self) -> Spec<'static> {
        Spec {
            instance: "lcdclock",
            class: "DockApp",
            size: (SIZE as u16, SIZE as u16),
            argb: false,
            background: FACE,
            events: EventMask::NO_EVENT,
            widget: None,
        }
    }

    fn draw(&mut self, app: &DockApp, _: (u16, u16)) -> Result {
        const INSIDE: u32 = 0x14201a;
        const LIT: u32 = 0x3cf0a8;
        const GHOST: u32 = 0x1f3329;
        let now = jiff::Zoned::now();
        let mut c = Canvas::new(SIZE, SIZE, FACE);
        c.bevel(0, 0, 64, 64, true, 2);

        c.well(4, 4, 56, 26, INSIDE);
        let (hour, minute) = (now.hour() as u8, now.minute() as u8);
        let x = 8;
        c.digit(x, 9, hour / 10, LIT, GHOST);
        c.digit(x + 11, 9, hour % 10, LIT, GHOST);
        // The colon blinks with the seconds.
        let colon = if now.second() % 2 == 0 { LIT } else { GHOST };
        c.fill(x + 22, 12, 2, 2, colon);
        c.fill(x + 22, 19, 2, 2, colon);
        c.digit(x + 26, 9, minute / 10, LIT, GHOST);
        c.digit(x + 37, 9, minute % 10, LIT, GHOST);

        c.well(4, 34, 56, 26, INSIDE);
        let day = format!(
            "{} {}",
            DAYS[now.weekday().to_monday_zero_offset() as usize],
            now.day()
        );
        c.text(32 - Canvas::text_width(&day, 2) / 2, 38, &day, 2, LIT);
        let month = format!("{} {}", MONTHS[now.month() as usize - 1], now.year());
        c.text(32 - Canvas::text_width(&month, 1) / 2, 51, &month, 1, LIT);
        app.put(0, 0, SIZE as u16, &c.pixels)
    }
}

/// The processor's history as a graph, the memory as a bar.
#[derive(Default)]
pub struct Load {
    cpu: stats::Cpu,
    history: Vec<f32>,
}

impl Widget for Load {
    fn spec(&self) -> Spec<'static> {
        Spec {
            instance: "load",
            class: "DockApp",
            size: (SIZE as u16, SIZE as u16),
            argb: false,
            background: FACE,
            events: EventMask::NO_EVENT,
            widget: None,
        }
    }

    fn draw(&mut self, app: &DockApp, _: (u16, u16)) -> Result {
        const INSIDE: u32 = 0x0e1216;
        const GRAPH: u32 = 0x3c9cf0;
        const GRID: u32 = 0x1c2630;
        const BAR: u32 = 0xf0b43c;
        const LABEL: u32 = 0x9ab0c0;
        if let Some(load) = self.cpu.sample() {
            self.history.push(load);
        }
        let graph_width = 52;
        if self.history.len() > graph_width {
            self.history.drain(..self.history.len() - graph_width);
        }
        let mut c = Canvas::new(SIZE, SIZE, FACE);
        c.bevel(0, 0, 64, 64, true, 2);

        c.well(4, 4, 56, 34, INSIDE);
        c.text(7, 7, "CPU", 1, LABEL);
        let now = self.history.last().copied();
        let percent = now.map_or("--".into(), |v| format!("{:.0}%", v * 100.));
        c.text(57 - Canvas::text_width(&percent, 1), 7, &percent, 1, LABEL);
        let (gx, gy, gh) = (6, 14, 22);
        for y in [gy, gy + gh / 2] {
            c.fill(gx, y, graph_width as i32, 1, GRID);
        }
        let start = graph_width - self.history.len();
        for (i, v) in self.history.iter().enumerate() {
            let bar = (v.clamp(0., 1.) * gh as f32).round() as i32;
            c.fill(gx + (start + i) as i32, gy + gh - bar, 1, bar, GRAPH);
        }

        c.well(4, 42, 56, 18, INSIDE);
        c.text(7, 45, "RAM", 1, LABEL);
        let memory = stats::memory();
        let percent = memory.map_or("--".into(), |v| format!("{:.0}%", v * 100.));
        c.text(57 - Canvas::text_width(&percent, 1), 45, &percent, 1, LABEL);
        c.fill(7, 52, 50, 5, GRID);
        if let Some(m) = memory {
            c.fill(7, 52, (m.clamp(0., 1.) * 50.).round() as i32, 5, BAR);
        }
        app.put(0, 0, SIZE as u16, &c.pixels)
    }
}

/// Window Maker's minimal dockapp, `hello.c`: a circle that changes colour when
/// clicked. For trying how the shell treats classic dockapps.
#[derive(Default)]
pub struct Hello {
    on: bool,
}

impl Widget for Hello {
    fn spec(&self) -> Spec<'static> {
        Spec {
            instance: "hello",
            class: "DockApp",
            size: (56, 56),
            argb: false,
            background: 0x202020,
            events: EventMask::BUTTON_PRESS,
            widget: None,
        }
    }

    fn tick(&self) -> std::time::Duration {
        std::time::Duration::from_secs(3600)
    }

    fn press(&mut self, _: u8, _: i16, _: i16) -> bool {
        self.on = !self.on;
        true
    }

    fn draw(&mut self, app: &DockApp, _: (u16, u16)) -> Result {
        app.clear()?;
        app.color(if self.on { 0x40d060 } else { 0xd04040 })?;
        app.disc(28., 28., 15.)
    }
}
