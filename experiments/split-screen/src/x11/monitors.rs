//! The panels, and the monitors of RandR made on them. How a panel is split
//! is kept nowhere else: the X server knows it, by the monitors' names.

use anyhow::{Context, Result, ensure};
use x11rb::{
    connection::{Connection as _, RequestConnection as _},
    protocol::{
        randr::{Connection, ConnectionExt as _, MonitorInfo},
        xinerama::{self, ConnectionExt as _},
        xproto::{Atom, ConnectionExt as _, Window},
    },
    rust_connection::RustConnection,
};

use crate::layout::{Area, Node};

/// How the monitors are called: this, the panel's name, a number, and where
/// they are. Qt does not tell programs when a monitor of the same name gets
/// another size, so one that changes is another.
const OWN: &str = "PawSplit ";

fn name_of(panel: &str, number: usize, a: &Area) -> String {
    format!("{OWN}{panel} {number} {}x{}+{}+{}", a.w, a.h, a.x, a.y)
}

/// The panel and the number in a name of ours.
fn own(name: &str) -> Option<(&str, usize)> {
    let (name, _place) = name.strip_prefix(OWN)?.rsplit_once(' ')?;
    let (panel, number) = name.rsplit_once(' ')?;
    Some((panel, number.parse().ok()?))
}

/// The least that holds all.
fn around(areas: &[Area]) -> Option<Area> {
    let x = areas.iter().map(|a| a.x).min()?;
    let y = areas.iter().map(|a| a.y).min()?;
    let w = areas.iter().map(|a| a.x + a.w).max()? - x;
    let h = areas.iter().map(|a| a.y + a.h).max()? - y;
    Some(Area { x, y, w, h })
}

/// x, y, width, height.
type Rect = (i32, i32, i32, i32);

/// A real monitor.
#[derive(Clone, Debug)]
pub struct Panel {
    pub name: String,
    /// Several for one that is driven as tiles.
    outputs: Vec<u32>,
    /// What its monitors of ours are said to be on: see [`Display::claim`].
    claimed: Vec<u32>,
    /// Where it is on the X screen now.
    pub rect: Area,
    /// Its outputs show something.
    pub lit: bool,
    /// Its size in millimetres.
    mm: (u32, u32),
    primary: bool,
    /// How it is split, from the corner of the first area; one whole if not.
    pub areas: Vec<Area>,
    /// The corner they are from.
    pub corner: (i32, i32),
    /// Its monitors of ours.
    monitors: Vec<Atom>,
}

impl Panel {
    /// A display that is not the X server's to split.
    pub fn elsewhere(name: String, rect: Area, areas: Vec<Area>) -> Self {
        Panel {
            name,
            outputs: Vec::new(),
            claimed: Vec::new(),
            rect,
            lit: true,
            mm: (0, 0),
            primary: false,
            areas,
            corner: (rect.x, rect.y),
            monitors: Vec::new(),
        }
    }

    pub fn is_split(&self) -> bool {
        !self.monitors.is_empty()
    }

    /// The size the areas were made for.
    pub fn made_for(&self) -> (i32, i32) {
        around(&self.areas).map_or((0, 0), |a| (a.w, a.h))
    }

    pub fn whole(&self) -> Area {
        Area {
            x: 0,
            y: 0,
            ..self.rect
        }
    }
}

pub struct Display {
    pub conn: RustConnection,
    pub screen: usize,
    pub root: Window,
}

impl Display {
    pub fn open() -> Result<Self> {
        let (conn, screen) =
            x11rb::connect(None).context("Splitting the screen needs an X11 session")?;
        let version = conn
            .randr_query_version(1, 5)
            .context("The X server has no RandR")?
            .reply()?;
        ensure!(
            (version.major_version, version.minor_version) >= (1, 5),
            "The X server's RandR is older than 1.5."
        );
        let root = conn.setup().roots[screen].root;
        Ok(Display { conn, screen, root })
    }

    pub fn atom(&self, name: &str) -> Result<Atom> {
        Ok(self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
    }

    /// Where the outputs show the X screen.
    fn shown(&self, outputs: &[u32]) -> Result<Option<Area>> {
        let mut areas = Vec::new();
        for &output in outputs {
            let Ok(o) = self.conn.randr_get_output_info(output, 0)?.reply() else {
                continue;
            };
            if o.crtc == x11rb::NONE {
                continue;
            }
            let c = self.conn.randr_get_crtc_info(o.crtc, 0)?.reply()?;
            if c.width == 0 || c.height == 0 {
                continue;
            }
            areas.push(Area {
                x: c.x.into(),
                y: c.y.into(),
                w: c.width.into(),
                h: c.height.into(),
            });
        }
        Ok(around(&areas))
    }

    fn output_name(&self, output: u32) -> Result<String> {
        let info = self.conn.randr_get_output_info(output, 0)?.reply()?;
        Ok(String::from_utf8_lossy(&info.name).into_owned())
    }

    /// The outputs that each area names as its own. All name the panel's,
    /// for its whole monitor to be gone, and because GTK leaves out monitors
    /// without an output. GTK 4 also takes two on one output for the same,
    /// with the size of one of them, and puts the menus of windows on the
    /// other in the wrong place. So an unused output comes first, if there
    /// is one: GTK then passes over all of them, and goes by the panel as a
    /// whole. It does so only if no monitor is left that it takes.
    pub fn claim(&self, panel: &Panel, panels: &[Panel]) -> Result<Vec<u32>> {
        let mut claim = panel.outputs.clone();
        if (panels.iter()).all(|p| p.name == panel.name || p.is_split()) {
            let all = self.conn.randr_get_screen_resources_current(self.root)?;
            for output in all.reply()?.outputs {
                let o = self.conn.randr_get_output_info(output, 0)?.reply()?;
                if o.connection == Connection::DISCONNECTED && o.crtc == x11rb::NONE {
                    claim.insert(0, output);
                    break;
                }
            }
        }
        Ok(claim)
    }

    /// Whether the monitors name the outputs that they should.
    pub fn claims_right(&self, panel: &Panel, panels: &[Panel]) -> Result<bool> {
        Ok(panel.claimed == self.claim(panel, panels)?)
    }

    pub fn panels(&self) -> Result<Vec<Panel>> {
        let all = self.conn.randr_get_monitors(self.root, false)?.reply()?;
        let mut panels: Vec<Panel> = Vec::new();
        let mut splits: Vec<(String, Vec<(usize, MonitorInfo)>)> = Vec::new();
        for m in all.monitors {
            let name = self.conn.get_atom_name(m.name)?.reply()?.name;
            let name = String::from_utf8_lossy(&name).into_owned();
            if let Some((panel, number)) = own(&name) {
                match splits.iter_mut().find(|s| s.0 == panel) {
                    Some(split) => split.1.push((number, m)),
                    None => splits.push((panel.into(), vec![(number, m)])),
                }
                continue;
            }
            // One that somebody made without outputs is no panel.
            let Some(rect) = self.shown(&m.outputs)? else {
                continue;
            };
            let areas = vec![Area { x: 0, y: 0, ..rect }];
            panels.push(Panel {
                // By this the outputs of a split are told from the unused.
                name: self.output_name(m.outputs[0])?,
                outputs: m.outputs,
                claimed: Vec::new(),
                rect,
                lit: true,
                mm: (m.width_in_millimeters, m.height_in_millimeters),
                primary: m.primary,
                areas,
                corner: (rect.x, rect.y),
                monitors: Vec::new(),
            });
        }
        for (name, mut monitors) in splits {
            monitors.sort_by_key(|m| m.0);
            let at = |m: &MonitorInfo| Area {
                x: m.x.into(),
                y: m.y.into(),
                w: m.width.into(),
                h: m.height.into(),
            };
            let mut areas: Vec<Area> = monitors.iter().map(|m| at(&m.1)).collect();
            let Some(made) = around(&areas) else {
                continue;
            };
            for a in &mut areas {
                (a.x, a.y) = (a.x - made.x, a.y - made.y);
            }
            let claimed = monitors[0].1.outputs.clone();
            let mut outputs = claimed.clone();
            while outputs.len() > 1 && self.output_name(outputs[0])? != name {
                outputs.remove(0);
            }
            let shown = self.shown(&outputs)?;
            // Of the whole, by the first area's share of it.
            let first = &monitors[0].1;
            let whole = |mm: u32, all: i32, part: u16| mm * all as u32 / u32::from(part.max(1));
            let mm = (
                whole(first.width_in_millimeters, made.w, first.width),
                whole(first.height_in_millimeters, made.h, first.height),
            );
            panels.push(Panel {
                name,
                outputs,
                claimed,
                rect: shown.unwrap_or(made),
                lit: shown.is_some(),
                mm,
                primary: monitors.iter().any(|m| m.1.primary),
                areas,
                corner: (made.x, made.y),
                monitors: monitors.iter().map(|m| m.1.name).collect(),
            });
        }
        Ok(panels)
    }

    pub fn pointer(&self) -> Result<(i32, i32)> {
        let p = self.conn.query_pointer(self.root)?.reply()?;
        Ok((p.root_x.into(), p.root_y.into()))
    }

    pub fn panel_with_pointer(&self) -> Result<Panel> {
        let (x, y) = self.pointer()?;
        let mut panels = self.panels()?;
        panels.retain(|p| p.lit);
        let here = panels.iter().position(|p| p.rect.has(x, y)).unwrap_or(0);
        ensure!(
            !panels.is_empty(),
            "The X server names no monitor to split."
        );
        Ok(panels.swap_remove(here))
    }

    /// Makes the panel's monitors these areas; one area ends the split. No
    /// program sees it half done.
    pub fn split(&self, panel: &mut Panel, areas: &[Area]) -> Result<()> {
        ensure!(
            areas.len() < 2 || Node::from(panel.whole(), areas).is_some(),
            "This is not a way to split the screen."
        );
        self.conn.grab_server()?;
        let done = self.split_grabbed(panel, areas);
        if done.is_err() {
            // Rather whole than in part.
            _ = self.split_grabbed(panel, &[]);
        }
        self.conn.ungrab_server()?;
        self.conn.flush()?;
        done
    }

    fn split_grabbed(&self, panel: &mut Panel, areas: &[Area]) -> Result<()> {
        let c = &self.conn;
        let claim = self.claim(panel, &self.panels()?)?;
        let own = panel.outputs.first().copied().unwrap_or(x11rb::NONE);
        let main = c.randr_get_output_primary(self.root)?.reply()?.output;
        // Also what an error left.
        for monitor in std::mem::take(&mut panel.monitors) {
            _ = c.randr_delete_monitor(self.root, monitor)?.check();
        }
        let mut last = if panel.primary { own } else { main };
        if areas.len() > 1 {
            let others = c.randr_get_monitors(self.root, true)?.reply()?.monitors;
            let primary = panel.primary || !others.iter().any(|m| m.primary);
            let (w, h) = (panel.rect.w.max(1) as u32, panel.rect.h.max(1) as u32);
            for (i, a) in areas.iter().enumerate() {
                let (x, y) = (panel.rect.x + a.x, panel.rect.y + a.y);
                let name = self.atom(&name_of(&panel.name, i + 1, &Area { x, y, ..*a }))?;
                panel.monitors.push(name);
                let monitor = MonitorInfo {
                    name,
                    primary: primary && i == 0,
                    automatic: false,
                    x: x as i16,
                    y: y as i16,
                    width: a.w as u16,
                    height: a.h as u16,
                    width_in_millimeters: panel.mm.0 * a.w as u32 / w,
                    height_in_millimeters: panel.mm.1 * a.h as u32 / h,
                    outputs: claim.clone(),
                };
                c.randr_set_monitor(self.root, monitor)?
                    .check()
                    .context("The X server did not take the monitors")?;
            }
            if primary {
                // The first area is, by its monitor. By the output Qt would
                // take all of them for it.
                (panel.primary, last) = (true, x11rb::NONE);
            }
            panel.areas = areas.to_vec();
            panel.claimed = claim;
        } else {
            panel.areas = vec![panel.whole()];
        }
        panel.corner = (panel.rect.x, panel.rect.y);
        // For new monitors the server sends the root window's ConfigureNotify
        // only. Many programs wait for an event of RandR, and that comes when
        // the primary output changes: so it does.
        let other = if main == x11rb::NONE {
            own
        } else {
            x11rb::NONE
        };
        for output in [other, last] {
            _ = c.randr_set_output_primary(self.root, output)?.check();
        }
        Ok(())
    }

    /// RandR's monitors that show something.
    fn monitor_rects(&self) -> Result<Vec<Rect>> {
        let all = self.conn.randr_get_monitors(self.root, true)?.reply()?;
        let rect = |m: &MonitorInfo| (m.x.into(), m.y.into(), m.width.into(), m.height.into());
        Ok(all.monitors.iter().map(rect).collect())
    }

    /// Whether Xinerama has other screens than RandR's monitors. Window
    /// managers take the monitors from it, which the X server answers from
    /// RandR's; a driver may answer it by itself, from what it knows of the
    /// panels, and Xinerama cannot be told anything.
    pub fn xinerama_differs(&self) -> Result<bool> {
        if (self.conn)
            .extension_information(xinerama::X11_EXTENSION_NAME)?
            .is_none()
        {
            return Ok(false);
        }
        let heads = self.conn.xinerama_query_screens()?.reply()?.screen_info;
        let head = |s: &xinerama::ScreenInfo| {
            let (x, y) = (s.x_org.into(), s.y_org.into());
            (x, y, s.width.into(), s.height.into())
        };
        let mut heads: Vec<Rect> = heads.iter().map(head).collect();
        let mut monitors = self.monitor_rects()?;
        heads.sort_unstable();
        monitors.sort_unstable();
        Ok(heads != monitors)
    }

    pub fn end_all(&self) -> Result<()> {
        for mut panel in self.panels()? {
            if panel.is_split() {
                self.split(&mut panel, &[])?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_tell_the_panel() {
        let area = Area {
            x: 2560,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let name = name_of("DP-1", 2, &area);
        assert_eq!(name, "PawSplit DP-1 2 2560x1440+2560+0");
        assert_eq!(own(&name), Some(("DP-1", 2)));
        let name = name_of("My screen", 11, &area);
        assert_eq!(own(&name), Some(("My screen", 11)));
        assert_eq!(own("DP-1"), None);
        assert_eq!(own("PawSplit DP-1"), None);
    }
}
