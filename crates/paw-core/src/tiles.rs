//! Where status items are kept (the menu bar, Control Center or a group of
//! the user's), and how their tiles lie in a panel: sizes in cells of a
//! grid, and stacks, several icons sharing one tile.

use serde::{Deserialize, Serialize};

use crate::config::MenuBarConfig;

/// A panel is this many cells wide.
pub const COLUMNS: u32 = 4;
/// The tallest a tile can be, in cells.
pub const MAX_ROWS: u32 = 3;

const STACK: &str = "stack:";
const GROUP: &str = "group:";

/// A tile's size in cells, `[columns, rows]`.
pub type TileSize = [u32; 2];

/// An icon with its name and state beside it.
pub const NORMAL: TileSize = [2, 1];

/// A size within what a panel can hold.
pub fn clamp(size: TileSize) -> TileSize {
    [size[0].clamp(1, COLUMNS), size[1].clamp(1, MAX_ROWS)]
}

/// Where on a tile something is let go: its sides put it there in the row,
/// its middle onto the tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Before,
    Middle,
    After,
}

impl Zone {
    /// `x` from the tile's left edge; `middle` when the two can share it.
    pub fn at(x: f32, width: f32, middle: bool) -> Zone {
        let side = if middle { width * 0.28 } else { width / 2. };
        if x < side {
            Zone::Before
        } else if x >= width - side {
            Zone::After
        } else {
            Zone::Middle
        }
    }
}

/// Status items under one icon of the menu bar, in a panel of their own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    /// Its key among the status items (`group:…`).
    pub id: String,
    pub name: String,
    /// One of the shell's own icons by name, or the path of a picture or
    /// of a program with an icon. Empty: the plain group icon.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// Keys of the status items in it.
    pub items: Vec<String>,
}

/// Several icons in one tile.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stack {
    /// The tile's key (`stack:…`).
    pub id: String,
    pub items: Vec<String>,
}

/// Where a status item is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    MenuBar,
    ControlCenter,
    /// The group with this id.
    Group(String),
}

pub fn is_group(key: &str) -> bool {
    key.starts_with(GROUP)
}

pub fn is_stack(key: &str) -> bool {
    key.starts_with(STACK)
}

/// The first of `prefix1`, `prefix2`… that is not taken.
fn free_id<'a>(prefix: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|id| !taken.clone().any(|t| t == id))
        .expect("numbers do not run out")
}

impl MenuBarConfig {
    pub fn place(&self, key: &str) -> Place {
        if self.control_center.iter().any(|k| k == key) {
            return Place::ControlCenter;
        }
        self.groups
            .iter()
            .find(|g| g.items.iter().any(|k| k == key))
            .map_or(Place::MenuBar, |g| Place::Group(g.id.clone()))
    }

    /// Is the program of this item started with the shell? Only what is in
    /// Control Center; a group just gathers icons.
    pub fn starts_with_shell(&self, key: &str) -> bool {
        self.place(key) == Place::ControlCenter
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub fn group_mut(&mut self, id: &str) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    /// Keeps an item in `place`. A group left empty goes away. Groups and
    /// stacks themselves are not put anywhere.
    pub fn put(&mut self, key: &str, place: &Place) {
        if is_group(key) || is_stack(key) || self.place(key) == *place {
            return;
        }
        if let Place::Group(id) = place
            && self.group(id).is_none()
        {
            return;
        }
        self.unstack(key);
        self.control_center.retain(|k| k != key);
        for group in &mut self.groups {
            group.items.retain(|k| k != key);
        }
        match place {
            Place::MenuBar => {
                self.tile_sizes.remove(key);
            }
            Place::ControlCenter => self.control_center.push(key.into()),
            Place::Group(id) => {
                if let Some(group) = self.group_mut(id) {
                    group.items.push(key.into());
                }
            }
        }
        self.drop_empty_groups();
    }

    /// Makes a group with one item in it, where the item was if it was in
    /// the menu bar. `None` when the item cannot be in a group.
    pub fn new_group(&mut self, key: &str) -> Option<String> {
        if is_group(key) || is_stack(key) {
            return None;
        }
        let id = free_id(GROUP, self.groups.iter().map(|g| g.id.as_str()));
        self.groups.push(Group {
            id: id.clone(),
            name: "New Group".into(),
            ..Default::default()
        });
        self.put(key, &Place::Group(id.clone()));
        // An id used before: its old place in the bar is not this one's.
        self.status_order.retain(|k| *k != id);
        Some(id)
    }

    /// Takes a group apart: the keys that go back to the menu bar.
    pub fn ungroup(&mut self, id: &str) -> Vec<String> {
        let items = self.group(id).map(|g| g.items.clone()).unwrap_or_default();
        for key in &items {
            self.put(key, &Place::MenuBar);
        }
        self.groups.retain(|g| g.id != id);
        self.status_order.retain(|k| k != id);
        items
    }

    fn drop_empty_groups(&mut self) {
        let order = &mut self.status_order;
        self.groups.retain(|group| {
            let keep = !group.items.is_empty();
            if !keep {
                order.retain(|k| *k != group.id);
            }
            keep
        });
    }

    pub fn stack(&self, id: &str) -> Option<&Stack> {
        self.stacks.iter().find(|s| s.id == id)
    }

    /// The key of the tile an item is on: its stack's, or its own.
    pub fn tile_of<'a>(&'a self, key: &'a str) -> &'a str {
        self.stacks
            .iter()
            .find(|s| s.items.iter().any(|k| k == key))
            .map_or(key, |s| s.id.as_str())
    }

    /// The items on a tile.
    pub fn on_tile(&self, tile: &str) -> Vec<String> {
        match self.stack(tile) {
            Some(stack) => stack.items.clone(),
            None => vec![tile.to_string()],
        }
    }

    pub fn tile_size(&self, tile: &str) -> TileSize {
        clamp(self.tile_sizes.get(tile).copied().unwrap_or(NORMAL))
    }

    pub fn set_tile_size(&mut self, tile: &str, size: TileSize) {
        let size = clamp(size);
        if size == NORMAL {
            self.tile_sizes.remove(tile);
        } else {
            self.tile_sizes.insert(tile.into(), size);
        }
    }

    /// Puts what is on the tile `from` (an item or a stack) onto the tile
    /// `onto`, which becomes a stack if it was not one.
    pub fn combine(&mut self, from: &str, onto: &str) {
        let moved = self.on_tile(from);
        if from == onto
            || self
                .stack(onto)
                .is_some_and(|s| moved.iter().all(|k| s.items.contains(k)))
        {
            return;
        }
        let onto_items = self.on_tile(onto);
        let id = if is_stack(onto) {
            if self.stack(onto).is_none() {
                return;
            }
            onto.to_string()
        } else {
            let id = free_id(STACK, self.stacks.iter().map(|s| s.id.as_str()));
            self.tile_order.retain(|k| *k != id);
            // The new stack stands where the tile stood, as big as it was,
            // but not so small that it shows one icon only.
            for k in &mut self.tile_order {
                if k == onto {
                    *k = id.clone();
                }
            }
            match self.tile_sizes.remove(onto) {
                Some(size) if size != [1, 1] => self.set_tile_size(&id, size),
                _ => self.set_tile_size(&id, NORMAL),
            }
            self.stacks.push(Stack {
                id: id.clone(),
                items: onto_items,
            });
            id
        };
        for key in &moved {
            self.unstack(key);
            self.tile_sizes.remove(key);
            self.tile_order.retain(|k| k != key);
            if let Some(stack) = self.stacks.iter_mut().find(|s| s.id == id) {
                stack.items.push(key.clone());
            }
        }
    }

    /// A tile (or an item of a stack) let go on the tile `onto`, given the
    /// tiles of that panel as shown.
    pub fn drop_tile(&mut self, key: &str, onto: &str, zone: Zone, shown: &[String]) {
        if key == onto {
            return;
        }
        let mut order = shown.to_vec();
        for k in &self.tile_order {
            if !order.contains(k) {
                order.push(k.clone());
            }
        }
        self.tile_order = order;
        if zone == Zone::Middle {
            self.combine(key, onto);
            return;
        }
        // Its stack may be the one it is dropped next to, and be no more.
        let rest = self.on_tile(onto).into_iter().find(|k| k != key);
        self.unstack(key);
        let onto = rest.map_or(onto.to_string(), |k| self.tile_of(&k).to_string());
        self.tile_order.retain(|k| k != key);
        let at = self
            .tile_order
            .iter()
            .position(|k| *k == onto)
            .map_or(self.tile_order.len(), |i| {
                i + usize::from(zone == Zone::After)
            });
        self.tile_order.insert(at, key.into());
    }

    /// Takes an item out of the stack it is in, onto a tile of its own. A
    /// stack left with one item is that item's tile again.
    pub fn unstack(&mut self, key: &str) {
        let Some(at) = self
            .stacks
            .iter()
            .position(|s| s.items.iter().any(|k| k == key))
        else {
            return;
        };
        self.stacks[at].items.retain(|k| k != key);
        if self.stacks[at].items.len() > 1 {
            return;
        }
        let stack = self.stacks.remove(at);
        self.tile_sizes.remove(&stack.id);
        match stack.items.first() {
            Some(last) => {
                self.tile_order.retain(|k| k != last);
                for k in &mut self.tile_order {
                    if *k == stack.id {
                        *k = last.clone();
                    }
                }
            }
            None => self.tile_order.retain(|k| *k != stack.id),
        }
    }
}

/// Places tiles of these sizes, each at the first free cell in reading
/// order; the top left `reserved` cells are taken. Their top left cells
/// (`[column, row]`), and how many rows they need.
pub fn layout(sizes: &[TileSize], reserved: TileSize) -> (Vec<[u32; 2]>, u32) {
    let mut taken: Vec<[bool; COLUMNS as usize]> = Vec::new();
    let mut fill = |[x, y]: [u32; 2], [w, h]: TileSize| {
        while taken.len() < (y + h) as usize {
            taken.push(Default::default());
        }
        let cells = |taken: &[[bool; COLUMNS as usize]]| {
            taken[y as usize..(y + h) as usize]
                .iter()
                .any(|row| row[x as usize..(x + w) as usize].contains(&true))
        };
        if cells(&taken) {
            return false;
        }
        for row in &mut taken[y as usize..(y + h) as usize] {
            row[x as usize..(x + w) as usize].fill(true);
        }
        true
    };
    let mut rows = 0;
    if reserved[0] > 0 && reserved[1] > 0 {
        fill([0, 0], reserved);
        rows = reserved[1];
    }
    let mut places = Vec::with_capacity(sizes.len());
    for size in sizes {
        let size = clamp(*size);
        let at = (0..)
            .flat_map(|y| (0..=COLUMNS - size[0]).map(move |x| [x, y]))
            .find(|at| fill(*at, size))
            .expect("there is always a free row below");
        rows = rows.max(at[1] + size[1]);
        places.push(at);
    }
    (places, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_center(keys: &[&str]) -> MenuBarConfig {
        MenuBarConfig {
            control_center: keys.iter().map(|k| k.to_string()).collect(),
            tile_order: keys.iter().map(|k| k.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn an_item_is_in_one_place() {
        let mut m = in_center(&["a", "b"]);
        let id = m.new_group("a").unwrap();
        assert_eq!(m.place("a"), Place::Group(id.clone()));
        assert_eq!(m.control_center, ["b"]);
        m.put("b", &Place::Group(id.clone()));
        assert_eq!(m.group(&id).unwrap().items, ["a", "b"]);
        // No group in a group, none that is not there.
        assert!(m.new_group(&id).is_none());
        m.put(&id, &Place::ControlCenter);
        assert!(m.control_center.is_empty());
        m.put("a", &Place::Group("group:9".into()));
        assert_eq!(m.place("a"), Place::Group(id));
    }

    #[test]
    fn only_control_center_starts_programs() {
        let mut m = in_center(&["a"]);
        assert!(m.starts_with_shell("a"));
        assert!(!m.starts_with_shell("b"));
        let id = m.new_group("a").unwrap();
        assert!(!m.starts_with_shell("a"));
        m.put("a", &Place::ControlCenter);
        assert!(m.starts_with_shell("a"));
        assert!(m.group(&id).is_none());
    }

    #[test]
    fn an_empty_group_goes_away() {
        let mut m = MenuBarConfig::default();
        let id = m.new_group("a").unwrap();
        m.put("b", &Place::Group(id.clone()));
        m.status_order.push(id.clone());
        m.put("a", &Place::MenuBar);
        assert!(m.group(&id).is_some());
        m.put("b", &Place::ControlCenter);
        assert!(m.groups.is_empty());
        assert!(!m.status_order.contains(&id));

        let id = m.new_group("a").unwrap();
        m.put("b", &Place::Group(id.clone()));
        assert_eq!(m.ungroup(&id), ["a", "b"]);
        assert!(m.groups.is_empty());
        assert_eq!(m.place("b"), Place::MenuBar);
    }

    #[test]
    fn stacks_form_and_dissolve() {
        let mut m = in_center(&["a", "b", "c"]);
        m.set_tile_size("b", [1, 1]);
        m.combine("a", "b");
        assert_eq!(m.tile_order, ["stack:1", "c"]);
        assert_eq!(m.on_tile("stack:1"), ["b", "a"]);
        assert_eq!(m.tile_size("stack:1"), NORMAL);
        m.combine("c", "stack:1");
        assert_eq!(m.on_tile("stack:1"), ["b", "a", "c"]);
        assert_eq!(m.tile_of("c"), "stack:1");
        // Onto the stack it is on already: nothing changes.
        m.combine("c", "stack:1");
        assert_eq!(m.on_tile("stack:1"), ["b", "a", "c"]);
        m.set_tile_size("stack:1", [4, 2]);
        // Leaving the panel leaves the stack.
        m.put("a", &Place::MenuBar);
        m.unstack("b");
        assert!(m.stacks.is_empty());
        assert!(m.tile_sizes.is_empty());
        assert_eq!(m.tile_order, ["c"]);
    }

    #[test]
    fn dropping_moves_or_combines() {
        let shown = |keys: &[&str]| keys.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        let mut m = in_center(&["a", "b", "c"]);
        let all = shown(&["a", "b", "c"]);
        m.drop_tile("c", "a", Zone::Before, &all);
        assert_eq!(m.tile_order, ["c", "a", "b"]);
        m.drop_tile("c", "a", Zone::After, &shown(&["c", "a", "b"]));
        assert_eq!(m.tile_order, ["a", "c", "b"]);
        // Tiles never moved before have no order yet.
        m.tile_order.clear();
        m.drop_tile("a", "b", Zone::Middle, &all);
        assert_eq!(m.tile_order, ["stack:1", "c"]);
        // Out of a stack of two, beside it: two tiles.
        m.drop_tile("b", "stack:1", Zone::After, &shown(&["stack:1", "c"]));
        assert_eq!(m.tile_order, ["a", "b", "c"]);
        assert!(m.stacks.is_empty());
    }

    #[test]
    fn zones() {
        assert_eq!(Zone::at(5., 67., true), Zone::Before);
        assert_eq!(Zone::at(33., 67., true), Zone::Middle);
        assert_eq!(Zone::at(66., 67., true), Zone::After);
        assert_eq!(Zone::at(33., 67., false), Zone::Before);
        assert_eq!(Zone::at(34., 67., false), Zone::After);
    }

    #[test]
    fn two_stacks_become_one() {
        let mut m = in_center(&["a", "b", "c", "d"]);
        m.combine("b", "a");
        m.combine("d", "c");
        assert_eq!(m.stacks.len(), 2);
        m.combine("stack:2", "stack:1");
        assert_eq!(m.stacks.len(), 1);
        assert_eq!(m.on_tile("stack:1"), ["a", "b", "c", "d"]);
        assert_eq!(m.tile_order, ["stack:1"]);
    }

    #[test]
    fn sizes_are_kept_within_the_panel() {
        let mut m = MenuBarConfig::default();
        assert_eq!(m.tile_size("a"), NORMAL);
        m.set_tile_size("a", [9, 0]);
        assert_eq!(m.tile_size("a"), [COLUMNS, 1]);
        m.set_tile_size("a", NORMAL);
        assert!(m.tile_sizes.is_empty());
    }

    #[test]
    fn tiles_fill_the_first_gap() {
        // As Control Center always was: two beside the network, then pairs.
        let (at, rows) = layout(&[NORMAL; 5], [2, 2]);
        assert_eq!(at, [[2, 0], [2, 1], [0, 2], [2, 2], [0, 3]]);
        assert_eq!(rows, 4);
        // A small one goes in the gap a wide one left.
        let (at, rows) = layout(&[[3, 1], [2, 2], [1, 1]], [0, 0]);
        assert_eq!(at, [[0, 0], [0, 1], [3, 0]]);
        assert_eq!(rows, 3);
        assert_eq!(layout(&[], [0, 0]).1, 0);
    }

    #[test]
    fn groups_are_kept_in_the_file() {
        let mut config = crate::config::Config::default();
        let m = &mut config.menubar;
        let id = m.new_group("tray:a.exe#1").unwrap();
        m.put("tray:b.exe#1", &Place::Group(id));
        m.combine("tray:b.exe#1", "tray:a.exe#1");
        m.set_tile_size("stack:1", [2, 2]);
        let text = toml::to_string_pretty(&config).unwrap();
        let back: crate::config::Config = toml::from_str(&text).unwrap();
        assert_eq!(back.menubar.groups, config.menubar.groups);
        assert_eq!(back.menubar.stacks, config.menubar.stacks);
        assert_eq!(back.menubar.tile_sizes, config.menubar.tile_sizes);
    }
}
