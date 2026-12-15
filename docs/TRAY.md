# Tray icons in Control Center

As widgets stand for dockapps, Control Center tiles stand for tray icons.
Dragging a status icon onto the Control Center button keeps it there
(`menubar.control_center`) and remembers how to start the program again
(`[[tray]]` in `config.toml`), the same idea as `[[widget]]` for dockapps.

## Remembered launch

Each `[[tray]]` entry has:

- `key` — the status item key (`tray:…`), matching `menubar.control_center`
- `command` — argv to start the program (filled from the tray host when known)
- `title` — name for the tile while the icon is not up yet
- `autostart` — whether the shell should start it (default true)

When the icon leaves Control Center, its `[[tray]]` entry is removed.

## Kept running

The shell watches companions every few seconds (`companions.rs`). For each
entry that is still in Control Center with `autostart` and a non-empty
command:

- if its tray icon is already up (started by OS login or by hand), leave it
- otherwise start it; if it ends soon or never shows an icon, wait longer
  each time and give up after a few failures

While it is not up, Control Center shows a placeholder tile: *Starting…*,
*Not running*, or *Failed to start*.

OS login items (Startup folder / `Run` on Windows) still work: the shell
only starts what did not come up. Dropping a tray icon on the dock Trash
still blocks that executable from session startup.

## Demo: `paw-theme`

Shipped next to `pawshell` (MSI, `cargo xtask install`, `install.sh`). A
status icon titled **Appearance**; a click toggles light and dark
(Windows: `SystemUsesLightTheme` / `AppsUseLightTheme`; Unix: GNOME
`color-scheme`). Tooltip detail is `Light` or `Dark`, so the Control
Center tile shows that as its second line.

On first run (no `[[tray]]` yet) the shell pins it in Control Center and
records its command, then starts it like any other companion.
