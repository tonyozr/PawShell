//! Modern widgets: they redraw at the size the shell gives them
//! (`_PAW_WIDGET`), on see-through windows, with core X primitives that
//! PawShell's X server smooths.

use std::f32::consts::TAU;

use x11rb::protocol::xproto::EventMask;

use crate::dockapp::{DockApp, RESIZABLE, Result, Spec, Widget};
use crate::stats;

/// An analog clock.
pub struct Clock;

impl Widget for Clock {
    fn spec(&self) -> Spec<'static> {
        Spec {
            instance: "clock",
            class: "PawClock",
            size: (128, 128),
            argb: true,
            background: 0,
            events: EventMask::NO_EVENT,
            widget: Some((RESIZABLE, 0, &[(2, 2), (1, 1), (3, 3)])),
        }
    }

    fn draw(&mut self, app: &DockApp, (w, h): (u16, u16)) -> Result {
        const FACE: u32 = 0xfffa_fafa;
        const TICKS: u32 = 0xff8e_8e93;
        const HANDS: u32 = 0xff1c_1c1e;
        const SECONDS: u32 = 0xffff_9500;
        let now = jiff::Zoned::now();
        app.clear()?;
        let side = w.min(h) as f32;
        let (cx, cy) = (w as f32 / 2., h as f32 / 2.);
        let r = side / 2. * 0.86;
        let at = |angle: f32, length: f32| (cx + angle.sin() * length, cy - angle.cos() * length);

        app.color(FACE)?;
        app.disc(cx, cy, r)?;
        let marks: Vec<_> = (0..12)
            .map(|i| {
                let a = i as f32 / 12. * TAU;
                (
                    at(a, r * 0.92),
                    at(a, r * if i % 3 == 0 { 0.74 } else { 0.8 }),
                )
            })
            .collect();
        app.pen(TICKS, side / 48.)?;
        app.segments(&marks)?;
        if side >= 128. {
            let minutes: Vec<_> = (0..60)
                .filter(|i| i % 5 != 0)
                .map(|i| {
                    let a = i as f32 / 60. * TAU;
                    (at(a, r * 0.92), at(a, r * 0.88))
                })
                .collect();
            app.pen(TICKS, side / 128.)?;
            app.segments(&minutes)?;
        }
        let (hour, minute, second) = (
            (now.hour() % 12) as f32,
            now.minute() as f32,
            now.second() as f32,
        );
        let hours = (hour + minute / 60.) / 12. * TAU;
        let minutes = (minute + second / 60.) / 60. * TAU;
        let seconds = second / 60. * TAU;
        app.pen(HANDS, side / 22.)?;
        app.line(&[at(hours, -r * 0.08), at(hours, r * 0.5)])?;
        app.pen(HANDS, side / 32.)?;
        app.line(&[at(minutes, -r * 0.08), at(minutes, r * 0.78)])?;
        app.pen(SECONDS, side / 96.)?;
        app.line(&[at(seconds, -r * 0.16), at(seconds, r * 0.86)])?;
        app.color(SECONDS)?;
        app.disc(cx, cy, side / 40.)?;
        Ok(())
    }
}

/// This month, today marked: a white card, as on the Mac.
#[derive(Default)]
pub struct Calendar {
    shown: Option<jiff::civil::Date>,
}

const MONTHS: [&str; 12] = [
    "JANUARY",
    "FEBRUARY",
    "MARCH",
    "APRIL",
    "MAY",
    "JUNE",
    "JULY",
    "AUGUST",
    "SEPTEMBER",
    "OCTOBER",
    "NOVEMBER",
    "DECEMBER",
];

impl Widget for Calendar {
    fn spec(&self) -> Spec<'static> {
        Spec {
            instance: "calendar",
            class: "PawCalendar",
            size: (128, 128),
            argb: true,
            background: 0,
            events: EventMask::NO_EVENT,
            // Its own plate: white.
            widget: Some((RESIZABLE, 0xfaff_ffff, &[(2, 2), (3, 3)])),
        }
    }

    fn tick(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    fn changed(&mut self) -> bool {
        self.shown != Some(jiff::Zoned::now().date())
    }

    fn draw(&mut self, app: &DockApp, (w, h): (u16, u16)) -> Result {
        const RED: u32 = 0xffff_3b30;
        const TEXT: u32 = 0xff1c_1c1e;
        const DIM: u32 = 0xff8e_8e93;
        let today = jiff::Zoned::now().date();
        self.shown = Some(today);
        app.clear()?;
        let (w, h) = (w as f32, h as f32);
        let pad = w * 0.09;
        // A title row, the weekdays, then up to six weeks.
        let row = (h - 2. * pad) / 8.;
        let col = (w - 2. * pad) / 7.;
        let px = (row * 0.78).round() as u16;
        let bold = app.font(true, px)?;
        let plain = app.font(false, px)?;

        app.color(RED)?;
        let baseline = |r: f32| (pad + row * (r + 0.8)).round() as i16;
        app.text(
            bold,
            pad.round() as i16,
            baseline(0.),
            MONTHS[today.month() as usize - 1],
            0.,
        )?;
        let middle = |c: usize| (pad + col * (c as f32 + 0.5)).round() as i16;
        for (c, day) in ["M", "T", "W", "T", "F", "S", "S"].iter().enumerate() {
            app.color(if c >= 5 { DIM } else { TEXT })?;
            app.text(bold, middle(c), baseline(1.), day, 0.5)?;
        }
        let first = today.first_of_month();
        let offset = first.weekday().to_monday_zero_offset() as usize;
        for day in 1..=today.days_in_month() as usize {
            let at = offset + day - 1;
            let (c, r) = (at % 7, at / 7);
            let label = day.to_string();
            let y = baseline(2. + r as f32);
            if day == today.day() as usize {
                app.color(RED)?;
                app.disc(middle(c) as f32, y as f32 - row * 0.3, row * 0.48)?;
                app.color(0xffff_ffff)?;
                app.text(bold, middle(c), y, &label, 0.5)?;
                continue;
            }
            app.color(if c >= 5 { DIM } else { TEXT })?;
            app.text(plain, middle(c), y, &label, 0.5)?;
        }
        app.close_font(bold)?;
        app.close_font(plain)?;
        Ok(())
    }
}

/// The processor and the memory in use, as rings.
#[derive(Default)]
pub struct System {
    cpu: stats::Cpu,
}

impl Widget for System {
    fn spec(&self) -> Spec<'static> {
        Spec {
            instance: "system",
            class: "PawSystem",
            size: (128, 128),
            argb: true,
            background: 0,
            events: EventMask::NO_EVENT,
            // Its own plate: dark glass.
            widget: Some((RESIZABLE, 0xd82c_2c2e, &[(2, 2), (2, 1), (4, 2)])),
        }
    }

    fn tick(&self) -> std::time::Duration {
        std::time::Duration::from_secs(2)
    }

    fn draw(&mut self, app: &DockApp, (w, h): (u16, u16)) -> Result {
        let cpu = self.cpu.sample();
        let memory = stats::memory();
        app.clear()?;
        let (w, h) = (w as f32, h as f32);
        let wide = w >= 2. * h;
        // Room for a label under each ring, unless the widget is wide.
        let label = if wide { 0. } else { h * 0.2 };
        let r = ((w / 2.) * 0.34).min((h - label) * 0.36);
        let thick = (r * 0.22).max(2.);
        let font_px = (r * 0.5).round() as u16;
        let small_px = (label * 0.5).max(r * 0.3).round() as u16;
        let value = app.font(true, font_px)?;
        let small = app.font(false, small_px)?;
        for (i, (name, share, color)) in [
            ("CPU", cpu, 0xff34_c759u32),
            ("Memory", memory, 0xff0a_84ffu32),
        ]
        .into_iter()
        .enumerate()
        {
            let cx = w * (0.25 + 0.5 * i as f32);
            let cy = (h - label) / 2.;
            app.pen(0x38ff_ffff, thick)?;
            app.ring(cx, cy, r, 0., 360.)?;
            if let Some(share) = share {
                app.pen(color, thick)?;
                app.ring(cx, cy, r, 90., -360. * share.clamp(0.005, 1.))?;
            }
            app.color(0xffff_ffff)?;
            let text = share.map_or("—".to_string(), |s| format!("{:.0}", s * 100.));
            app.text(
                value,
                cx as i16,
                (cy + font_px as f32 * 0.35) as i16,
                &text,
                0.5,
            )?;
            if !wide {
                app.color(0xffa1_a1a6)?;
                app.text(small, cx as i16, (h - label * 0.35) as i16, name, 0.5)?;
            }
        }
        app.close_font(value)?;
        app.close_font(small)?;
        Ok(())
    }
}
