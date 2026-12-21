# GPUI: our fork

PawShell builds on GPUI 0.3.0 with a few fixes of ours. They live as
commits on the `pawshell` branch of https://github.com/tonyozr/gpui (a fork
of https://github.com/zed-industries/gpui), on top of the release's tag
`v0.3.0`, and `Cargo.toml` takes every GPUI crate from one commit of that
branch (`[patch.crates-io]`, `rev = …`), so that they are one set.

The fixes, one commit each:

| commit | crate | what |
|---|---|---|
| variable fonts at the requested weight | `gpui_renderer_wgpu` | with a variable system font (Fedora's Adwaita Sans, Cantarell, Noto Sans) bold and semibold were drawn regular |
| FreeBSD | `gpui` | parts `gpui_platform_linux` uses (`queue`, `layer_shell`, `WindowKind::LayerShell`, `set_exclusive_edge`) were behind `target_os = "linux"` alone, so it did not build on FreeBSD; FreeBSD's Zed port patches the same |
| X11 display size | `gpui_platform_linux` | a display's bounds came from the connection's setup data, the size at connection time: after a mode change, windows sized to the display kept the old size |
| X11 pop-ups grab the keyboard | `gpui_platform_linux` | an override-redirect pop-up opened with `focus: true` (our menus and panels) took the focus from the window that had it, which the window manager then drew unfocused; it grabs the keyboard instead, as X11 menus do, and gives it back to the pop-up it was opened from when it goes |

All four are bugs of GPUI's, worth sending upstream; once a release has
them, the fork goes and GPUI comes from crates.io again.

## Changing a fix

```sh
git clone https://github.com/tonyozr/gpui && cd gpui
git checkout pawshell          # edit, commit (or amend the fix's commit)
git push origin pawshell       # force-push after an amend or a rebase
git rev-parse HEAD             # into `rev` in PawShell's Cargo.toml, every line
cargo build                    # in PawShell: Cargo.lock follows
```

## Moving to a new GPUI release

```sh
git remote add upstream https://github.com/zed-industries/gpui
git fetch upstream --tags
git rebase --onto v0.4.0 v0.3.0 pawshell   # drop commits upstream now has
```

Then the new commit into `rev`, and the version in the workspace's
`gpui`/`gpui_platform` dependencies.
