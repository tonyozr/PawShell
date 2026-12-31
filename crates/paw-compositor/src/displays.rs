//! The real displays, and the outputs programs are told of: one each, or
//! several where a display is split (Split Screen). A part of a split is an
//! output like any other: windows maximize onto it, games go full screen on
//! it, the shell has a menu bar there.

use paw_wayland::ipc::{self, Rect};
use smithay::output::{Mode, Output, PhysicalProperties, Scale};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::Transform;

use crate::state::{OutputId, Paw};

/// How many parts, and how small one may be: as Split Screen has it.
const MOST: usize = 8;
const LEAST: (i32, i32) = (640, 480);

pub struct Display {
    /// What the backend draws: all of it.
    pub output: Output,
    /// What programs see: it, or its areas.
    shown: Vec<(Output, GlobalId)>,
    /// The areas as they were made, and for what size.
    made: (Vec<Rect>, (i32, i32)),
}

impl Display {
    pub fn describe(&self) -> ipc::Display {
        let rect = Paw::output_rect(&self.output);
        let areas = self.is_split().then(|| {
            let areas = self.shown.iter().map(|(o, _)| Paw::output_rect(o));
            areas
                .map(|a| Rect::new(a.x - rect.x, a.y - rect.y, a.w, a.h))
                .collect()
        });
        ipc::Display {
            name: self.output.name(),
            rect,
            areas: areas.unwrap_or_default(),
        }
    }

    fn is_split(&self) -> bool {
        self.shown.len() > 1
    }
}

/// The scale asked for by hand.
fn scale() -> f64 {
    let asked = std::env::var("PAWLAND_SCALE").ok();
    let asked = asked.and_then(|s| s.parse::<f64>().ok());
    asked.filter(|s| (0.5..=4.).contains(s)).unwrap_or(1.)
}

/// Whether the areas are a display of this size, each point once.
fn covers(areas: &[Rect], (w, h): (i32, i32)) -> bool {
    let inside = |a: &Rect| a.w > 0 && a.h > 0 && a.x >= 0 && a.y >= 0;
    let within = |a: &Rect| a.w <= w - a.x && a.h <= h - a.y;
    let apart = |(i, a): (usize, &Rect)| {
        let meets =
            |b: &Rect| a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
        !areas[..i].iter().any(meets)
    };
    let sum: i64 = areas.iter().map(|a| i64::from(a.w) * i64::from(a.h)).sum();
    areas.iter().all(|a| inside(a) && within(a))
        && areas.iter().enumerate().all(apart)
        && sum == i64::from(w) * i64::from(h)
}

/// The areas for a display that has another size now.
fn fit(areas: &[Rect], from: (i32, i32), to: (i32, i32)) -> Option<Vec<Rect>> {
    let edge =
        |v: i32, from: i32, to: i32| (i64::from(v) * i64::from(to) / i64::from(from.max(1))) as i32;
    let fitted = areas.iter().map(|a| {
        let (x, y) = (edge(a.x, from.0, to.0), edge(a.y, from.1, to.1));
        let (r, d) = (edge(a.x + a.w, from.0, to.0), edge(a.y + a.h, from.1, to.1));
        Rect::new(x, y, r - x, d - y)
    });
    let fitted: Vec<Rect> = fitted.collect();
    let large = |a: &Rect| a.w >= LEAST.0 && a.h >= LEAST.1;
    fitted.iter().all(large).then_some(fitted)
}

impl Paw {
    /// A new display, right of those there are.
    pub fn add_display(
        &mut self,
        id: u32,
        name: String,
        physical: PhysicalProperties,
        mode: Mode,
        transform: Transform,
    ) -> Output {
        let output = Output::new(name, physical);
        output.user_data().insert_if_missing(|| OutputId(id));
        output.change_current_state(
            Some(mode),
            Some(transform),
            Some(Scale::Fractional(scale())),
            None,
        );
        output.set_preferred(mode);
        let global = output.create_global::<Paw>(&self.dh);
        self.displays.push(Display {
            output: output.clone(),
            shown: vec![(output.clone(), global)],
            made: Default::default(),
        });
        self.arrange();
        output
    }

    /// One that is no more.
    pub fn remove_display(&mut self, output: &Output) {
        let Some(index) = self.displays.iter().position(|d| &d.output == output) else {
            return;
        };
        for (_, global) in self.displays.remove(index).shown {
            self.dh.remove_global::<Paw>(global);
        }
        self.arrange();
    }

    pub fn display_resized(&mut self, index: usize, mode: Mode) {
        let output = &self.displays[index].output;
        output.change_current_state(Some(mode), None, None, None);
        if self.displays[index].is_split() {
            let rect = Self::output_rect(&self.displays[index].output);
            let (areas, size) = self.displays[index].made.clone();
            // Too small for them: whole.
            let areas = fit(&areas, size, (rect.w, rect.h)).unwrap_or_default();
            self.show_areas(index, &areas);
        }
        self.arrange();
    }

    /// Side by side, and all that is on them after them.
    fn arrange(&mut self) {
        let mut x = 0;
        self.outputs.clear();
        for display in &self.displays {
            let before = display.output.current_location();
            let place = (x, 0).into();
            display
                .output
                .change_current_state(None, None, None, Some(place));
            for (output, _) in &display.shown {
                if output != &display.output {
                    let at = output.current_location() - before + place;
                    output.change_current_state(None, None, None, Some(at));
                }
                self.outputs.push(output.clone());
            }
            x += Self::output_rect(&display.output).w;
        }
        self.outputs_changed();
    }

    pub fn split(&mut self, display: &str, areas: &[Rect]) -> anyhow::Result<()> {
        let it = |d: &Display| d.output.name() == display;
        let Some(index) = self.displays.iter().position(it) else {
            anyhow::bail!("no display {display}");
        };
        let rect = Self::output_rect(&self.displays[index].output);
        if areas.len() > 1 {
            anyhow::ensure!(
                areas.len() <= MOST && covers(areas, (rect.w, rect.h)),
                "this is not a way to split {display}"
            );
        }
        self.displays[index].made = (areas.to_vec(), (rect.w, rect.h));
        self.show_areas(index, areas);
        self.arrange();
        Ok(())
    }

    pub fn is_split(&self) -> bool {
        self.displays.iter().any(Display::is_split)
    }

    pub fn unsplit_all(&mut self) {
        for index in 0..self.displays.len() {
            if self.displays[index].is_split() {
                self.show_areas(index, &[]);
            }
        }
        self.arrange();
    }

    /// Tells programs of these outputs in place of those before. Always new
    /// ones: few programs take an output's change of size and place well.
    fn show_areas(&mut self, index: usize, areas: &[Rect]) {
        let whole = self.displays[index].output.clone();
        for (_, global) in std::mem::take(&mut self.displays[index].shown) {
            self.dh.remove_global::<Paw>(global);
        }
        if areas.len() < 2 {
            let global = whole.create_global::<Paw>(&self.dh);
            self.displays[index].shown = vec![(whole, global)];
            return;
        }
        let rect = Self::output_rect(&whole);
        let scale = whole.current_scale();
        let physical = whole.physical_properties();
        let part = |mm: i32, of: i32, all: i32| mm * of / all.max(1);
        for (i, area) in areas.iter().enumerate() {
            let output = Output::new(
                format!("{}-{}", whole.name(), i + 1),
                PhysicalProperties {
                    size: (
                        part(physical.size.w, area.w, rect.w),
                        part(physical.size.h, area.h, rect.h),
                    )
                        .into(),
                    ..physical.clone()
                },
            );
            self.last_area += 1;
            // Apart from the displays' numbers.
            let id = 1000 + self.last_area;
            output.user_data().insert_if_missing(|| OutputId(id));
            let pixels = |v: i32| (f64::from(v) * scale.fractional_scale()).round() as i32;
            let mode = Mode {
                size: (pixels(area.w), pixels(area.h)).into(),
                refresh: whole.current_mode().map_or(60_000, |m| m.refresh),
            };
            output.change_current_state(
                Some(mode),
                Some(Transform::Normal),
                Some(scale),
                Some((rect.x + area.x, rect.y + area.y).into()),
            );
            output.set_preferred(mode);
            let global = output.create_global::<Paw>(&self.dh);
            self.displays[index].shown.push((output, global));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_split_is_all_of_the_display_once() {
        let left = Rect::new(0, 0, 1280, 1440);
        let right = Rect::new(1280, 0, 1280, 1440);
        assert!(covers(&[left, right], (2560, 1440)));
        assert!(!covers(&[left, left], (2560, 1440)));
        assert!(!covers(&[left], (2560, 1440)));
        assert!(!covers(
            &[left, Rect::new(1280, 0, 1281, 1440)],
            (2560, 1440)
        ));
    }

    #[test]
    fn areas_follow_the_size() {
        let areas = [Rect::new(0, 0, 1000, 1440), Rect::new(1000, 0, 1560, 1440)];
        let fitted = fit(&areas, (2560, 1440), (1920, 1080)).unwrap();
        assert!(covers(&fitted, (1920, 1080)));
        assert_eq!(fit(&areas, (2560, 1440), (1280, 800)), None);
    }
}
