//! PawShell's Wayland session: its compositor makes the areas outputs, over
//! the socket the shell gives us, and holds them itself: it fits them to a
//! new mode and ends them at Ctrl+Alt+Shift+F12. No session process here.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::{
    editor,
    monitors::{Display, Panel},
};
use crate::layout::{Area, Layout, Node};

pub struct Compositor(BufReader<UnixStream>);

fn area(v: &Value) -> Option<Area> {
    let of = |name: &str| v[name].as_i64().and_then(|v| i32::try_from(v).ok());
    Some(Area {
        x: of("x")?,
        y: of("y")?,
        w: of("w")?,
        h: of("h")?,
    })
}

fn panels(state: &Value) -> Option<Vec<Panel>> {
    let panel = |d: &Value| {
        let rect = area(&d["rect"])?;
        let mut areas: Vec<Area> = d["areas"].as_array()?.iter().filter_map(area).collect();
        if areas.is_empty() {
            areas = vec![Area { x: 0, y: 0, ..rect }];
        }
        let name = d["name"].as_str()?.to_string();
        Some(Panel::elsewhere(name, rect, areas))
    };
    state["displays"].as_array()?.iter().map(panel).collect()
}

impl Compositor {
    /// None outside PawShell's Wayland session.
    pub fn connect() -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("PAWLAND_SOCKET") else {
            return Ok(None);
        };
        let stream = UnixStream::connect(path).context("PawShell's compositor does not answer")?;
        Ok(Some(Compositor(BufReader::new(stream))))
    }

    fn ask(&mut self, request: Value) -> Result<Value> {
        self.0
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())?;
        let mut line = String::new();
        self.0.read_line(&mut line)?;
        let reply: Value = serde_json::from_str(&line)?;
        if let Some(error) = reply["error"].as_str() {
            bail!("{error}");
        }
        Ok(reply)
    }

    fn panels(&mut self) -> Result<Vec<Panel>> {
        let reply = self.ask(json!("state"))?;
        panels(&reply["state"]).context("PawShell's compositor is of another version")
    }

    fn split(&mut self, panel: &Panel, areas: &[Area]) -> Result<()> {
        ensure!(
            areas.len() < 2 || Node::from(panel.whole(), areas).is_some(),
            "This is not a way to split the screen."
        );
        let areas: Vec<Value> = (areas.iter())
            .map(|a| json!({ "x": a.x, "y": a.y, "w": a.w, "h": a.h }))
            .collect();
        self.ask(json!({ "split": { "display": panel.name, "areas": areas } }))?;
        Ok(())
    }

    fn with_pointer(&mut self) -> Result<Panel> {
        let at = self.ask(json!("pointer"))?;
        let of = |name: &str| at["pointer"][name].as_i64().unwrap_or(0) as i32;
        let mut panels = self.panels()?;
        ensure!(!panels.is_empty(), "There is no screen to split.");
        let here = panels.iter().position(|p| p.rect.has(of("x"), of("y")));
        Ok(panels.swap_remove(here.unwrap_or(0)))
    }
}

pub fn run(mut compositor: Compositor, args: &[String]) -> Result<()> {
    let has = |a: &str| args.iter().any(|b| b == a);
    if has("--clean") {
        for panel in compositor.panels()? {
            compositor.split(&panel, &[])?;
        }
        return Ok(());
    }
    let panel = compositor.with_pointer()?;
    if let Some(at) = args.iter().position(|a| a == "--session") {
        let Some(text) = args.get(at + 1) else {
            return Ok(());
        };
        let size = (panel.rect.w, panel.rect.h);
        let layout = Layout::parse(text, size).context("This is not a way to split the screen.")?;
        return compositor.split(&panel, &layout.areas);
    }
    let display = Display::open().context("The editor needs PawShell's X server")?;
    match editor::ask(&display, &panel, has("--only"))? {
        Some(wanted) => compositor.split(&panel, &wanted.areas),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_are_panels() {
        let state = json!({ "displays": [
            { "name": "DP-1", "rect": { "x": 0, "y": 0, "w": 2560, "h": 1440 }, "areas": [] },
            { "name": "DP-2", "rect": { "x": 2560, "y": 0, "w": 1280, "h": 800 },
              "areas": [{ "x": 0, "y": 0, "w": 640, "h": 800 }, { "x": 640, "y": 0, "w": 640, "h": 800 }] },
        ]});
        let panels = panels(&state).unwrap();
        assert_eq!(panels[0].areas, [panels[0].whole()]);
        assert_eq!((panels[1].areas.len(), panels[1].rect.x), (2, 2560));
    }
}
