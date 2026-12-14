# Patched dependencies

`gpui_renderer_wgpu` 0.3.0 (crates.io), used through `[patch.crates-io]` in
the workspace `Cargo.toml`. One change, in `src/cosmic_text_system.rs`:
variable fonts are drawn at the requested weight. GPUI loaded every face at
weight 400, shaped with the face's default weight and drew glyphs with the
default axis values, so with a variable system font (Fedora's Adwaita Sans,
Cantarell, Noto Sans) bold and semibold text came out regular.

- `LoadedFont` keeps the weight it is drawn at.
- `font_id` loads a variable face once per requested weight
  (`at_weight`, cached in `weighted_fonts`); faces of fixed weight are
  unchanged.
- Shaping gets that weight (`font_match_properties`), and glyphs are
  rasterized with the `wght` axis set to it (`render_glyph_image`), as
  cosmic-text's own swash renderer does.

Drop the copy once GPUI does this itself.

`gpui` 0.3.0 (crates.io), patched in the same way. One change: FreeBSD
gets what Linux gets where `gpui_platform_linux` (which serves both) needs
it. `queue` and its `PriorityQueueSender`/`PriorityQueueReceiver`
(`src/gpui.rs`), and with the `wayland` feature `layer_shell`,
`WindowKind::LayerShell` and `set_exclusive_edge` (`src/platform.rs`,
`src/window.rs`), were behind `target_os = "linux"` alone, so the platform
crate did not build on FreeBSD. The `[[example]]` and `[[test]]` targets
are left out of `Cargo.toml` with the files they need. FreeBSD's port of
Zed carries the same change (`editors/zed/files/patch-crates_gpui_*`).

Drop the copy once GPUI builds on FreeBSD by itself.

`gpui_platform_linux` 0.3.0 (crates.io), patched in the same way. One
change, in `src/linux/x11/display.rs`: an X display's bounds are the root
window's current geometry, read when asked for. GPUI took them from the
connection's setup data, the screen's size when the connection was made,
so after a display mode change (xrandr, a settings app, a virtual machine's
window resized) the desktop, the dock and the panels kept the old size.

Drop the copy once GPUI follows the screen's size itself.
