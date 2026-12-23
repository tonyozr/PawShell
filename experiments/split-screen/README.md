# Split Screen

Cuts one screen into several monitors that are real for every program:
windows maximize onto them, games go full screen on them, each can be shared.
HDR and the refresh rate are those of the panel. Windows 11, one monitor.

`pawsplit` (in the paw menu, "Split Screen…") is the editor. The pointer is
the knife: moved left and right it holds a vertical line, up and down a
horizontal one, and it sticks to halves, thirds, quarters and so on of the
area it cuts.

- click: cut; right click: remove the cut that made the area
- Enter: apply; Esc: no split (ends the one there is)
- T: about 3 ms less delay, but the picture may tear
- Ctrl+Alt+Shift+F12, while split: end it

Nothing changes before Enter. The first Enter asks for administrator's
rights: that process puts in the driver and the certificate it is signed with,
holds the split, and takes both out when it ends. Until then the split can be
changed without asking again. The certificate's private key is deleted as soon
as the driver is signed, so nothing else can be signed with it. If the machine
goes down while the screen is split, they stay until the next session, or
until `pawsplit --clean` as administrator.

The lock screen and questions about rights cannot be copied by a program. While
they are shown the screen is whole, then it is split again.

## How it is built

- `driver/`: virtual monitors, from Microsoft's IddSampleDriver (MS-PL)
- `src/layout.rs`: the cuts; `editor.rs`; `session.rs`: the part with rights
- `src/moving.rs`, `colour.rs`: measuring (`--moving`, `--shared`, `--colours`)

`build.ps1 -Wdk <folder c of the package Microsoft.Windows.WDK.x64> [-Install]`
