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
