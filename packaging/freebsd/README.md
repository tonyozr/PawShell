# The FreeBSD port

`x11/pawshell` for the ports tree: what poudriere, `make package` in the
ports tree, or a submission to FreeBSD builds the package from. The files:

| file | what |
|---|---|
| `Makefile` | the port: dependencies, options (`PICOM`, on by default; `LOCK`), installation |
| `pkg-plist` | the files the package holds |
| `pkg-descr` | the package's description (also used by `cargo xtask dist`) |
| `pkg-message` | shown after installing (also used by `cargo xtask dist`) |

Not here, because they are generated for each release: `distinfo` (the
source archive's checksum) and `Makefile.crates` (the 600-odd crates of
`Cargo.lock`, which the ports framework fetches and vendors).

## Build from it

As root, with a ports tree in `/usr/ports` (`git clone
https://git.FreeBSD.org/ports.git /usr/ports`):

```sh
cp -R packaging/freebsd /usr/ports/x11/pawshell
cd /usr/ports/x11/pawshell
rm README.md                       # not part of a port
make makesum                       # distinfo: fetches the v<version> tag from GitHub
make cargo-crates > Makefile.crates  # USES=cargo includes it by itself
make makesum                       # again, now with the crates
make stage check-plist package     # the package, in work/pkg
make install                       # or: pkg install work/pkg/pawshell-*.pkg
```

With poudriere, put the port in an overlay tree and build it there: it
builds in a clean jail, which shows whether the dependencies are right.

The release must be tagged (`v0.1.4`) on GitHub first: the port fetches
that tag. For a new release: `DISTVERSION`, then `make makesum` and
`make cargo-crates` again.

## Notes

- The ports tree builds with its own Rust (`lang/rust`), not the toolchain
  pinned in `rust-toolchain.toml`, and GPUI 0.3 needs Rust 1.100 or newer
  (`std::mem::DropGuard`): with an older `lang/rust` (1.98 at the time of
  writing) the build stops in `gpui/src/app.rs`. Until the ports tree has
  it, `cargo xtask dist` (rustup's toolchain) makes the package.
- `vendor/gpui` and `vendor/gpui_renderer_wgpu` are in the source archive
  and patched in through `Cargo.toml`, so the port builds them as they are;
  the first is what makes GPUI build on FreeBSD at all (vendor/README.md).
- fontdb (through GPUI) reads `/etc/fonts/fonts.conf`; on FreeBSD that is
  `/usr/local/etc/fonts/fonts.conf`, which PawShell points it to with
  `FONTCONFIG_FILE` at start (`crates/paw-shell/src/main.rs`).
