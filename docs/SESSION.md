# Choosing the session

Like a Unix display manager, PawShell lets the user pick the shell for
the session: PawShell or the system's own shell (Explorer).

## Now: `pawsession` after sign-in (Windows)

`pawsession.exe` is registered as the **per-user** shell:

```
HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon  Shell = "…\pawsession.exe"
```

This needs no administrator rights and affects only this user. Other users
and the machine-wide `HKLM` value are left alone.

```
pawsession --install     # set the value (pawshell.exe must sit next to it)
pawsession --uninstall   # remove it: Explorer again at next sign-in
pawsession --preview     # show the chooser, start nothing
```

After sign-in it shows a full-screen chooser with these choices:

- PawShell
- Windows Explorer
- Sign Out

Behavior:

- **Default session.** It starts after a countdown (`[session]` in
  `config.toml`: `default`, `timeout_secs`, `remember_last`).
- **Shortcuts.** Arrow keys and Enter work, and so does the mouse. Any key
  stops the countdown.
- **No chooser.** With `timeout_secs = 0` the chooser is skipped. Holding
  **Shift** while signing in shows it anyway.
- **PawShell is supervised.** When it quits or crashes, the chooser comes
  back instead of leaving an empty screen.
- **Explorer as the real shell (taskbar and desktop).** Explorer only acts
  as the shell when it is the configured shell. So `pawsession` briefly sets
  the per-user value to `explorer.exe`, starts Explorer, waits for
  `Shell_TrayWnd`, and puts the value back. If something fails halfway, the
  user is left with Explorer, the safe default.

What the session takes over from Explorer when PawShell is chosen:

- **Startup programs.** About 3 s after PawShell starts, `pawsession`
  runs the `Run` and `RunOnce` keys (HKLM, HKLM WOW64, HKCU) and the Startup
  folders. It skips entries disabled in Task Manager (`StartupApproved`).
  It does this once per session. A Store app's startup task runs the
  program its manifest names, which may be a starter that opens the app in
  the background, rather than the app itself.
  `cargo run -p paw-win32 --example startup` lists them without starting
  anything.
- **Notification area.** PawShell creates `Shell_TrayWnd` and broadcasts
  `TaskbarCreated`. Tray icons appear in the menu bar, and clicks are passed
  back to the app.
- **Restart and crash handling.** *Restart PawShell* exits with code 75,
  and `pawsession` starts it again at once. After a crash that happens more
  than 30 s after start, PawShell is restarted. *Quit PawShell*, or a crash
  right at start, brings back the chooser.
- **Sign-out and shutdown.** PawShell ends at once on `WM_ENDSESSION`,
  with code 76 (a normal exit hangs in the immersive shell's DLLs, and
  Windows then says PawShell is holding up the shutdown). `pawsession`
  starts nothing then, unless the session is still there 10 s later.
- **Logs.** `%LOCALAPPDATA%\PawShell\session.log` and `pawshell.log`; the
  previous session's logs are kept as `*.old`.

Installed copy: `%LOCALAPPDATA%\Programs\PawShell\` holds `pawshell.exe`
and `pawsession.exe`, built in release mode. Development builds in
`target\` stay separate, so rebuilding never fights the running shell.

**Recovery.** If something goes wrong:

1. Press Ctrl+Alt+Del, open Task Manager, choose *Run new task*, and start
   `explorer.exe`.
2. Run `pawsession --uninstall`, or delete the `Shell` value with
   `reg delete "HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon" /v Shell /f`.

## Later: choosing on the logon screen (Credential Provider)

Windows lets you add your own fields to the logon screen through a
**Credential Provider** (a COM DLL loaded by LogonUI). The plan:

- **A wrapping provider.** Implement `ICredentialProvider` /
  `ICredentialProviderCredential2` so that it wraps the system password
  provider (`{60b78e88-ead8-445c-9cfd-0b87f74ea6cd}`). The wrapper adds one
  `CPFT_COMBOBOX` field, "Session: PawShell / Windows Explorer", and passes
  the rest through to the original provider. This is the documented
  "wrap the existing provider" pattern, so password, PIN and Hello keep
  working.
- **Storing the choice.** On `GetSerialization` the choice is written to
  `HKLM\SOFTWARE\PawShell\Sessions\<SID>`. Only the provider (SYSTEM) can
  write there, and it does so before the user's profile is loaded.
  `pawsession` reads the value and starts the chosen session at once,
  without its own screen.
- **Language.** Rust is possible (`windows` crate, `implement` macro), but a
  thin C++ DLL is also acceptable: the less code inside LogonUI, the better.
- **Risks.** A broken provider can block sign-in. So:
  - develop it only in a VM with snapshots;
  - install it with an MSI (admin) and keep the original provider
    available (no filter);
  - keep a recovery path: Safe Mode and remove the registration under
    `HKLM\…\Authentication\Credential Providers`.

## Unix-likes

`packaging/xsessions/pawshell.desktop` → `/usr/share/xsessions/` (on
FreeBSD, `/usr/local/share/xsessions/`). Any display manager (SDDM,
LightDM, GDM) will then show *PawShell* in its session list.
