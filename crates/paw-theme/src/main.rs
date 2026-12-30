//! Demo tray app for PawShell: a status icon that toggles light and dark
//! appearance. Shipped next to the shell and kept in Control Center by
//! default (see `paw_core::tray::THEME_DEMO`).
//!
//! Click the icon to switch. The tile's name is this program's own
//! (`FileDescription`, "Appearance" — on Unix the item's title), the same
//! way Stage Manager's name is taken from the program. The tooltip is only
//! the mode, `Light` or `Dark`, shown as the tile's second line. The icon
//! is a sun or a moon and changes with the mode. On Windows it follows a
//! change made elsewhere too (Settings, another program).

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if let Err(err) = run() {
        log::error!("{err:#}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    windows::run()
}

#[cfg(unix)]
fn run() -> anyhow::Result<()> {
    unix::run()
}

#[cfg(windows)]
mod windows {
    use std::sync::atomic::{AtomicBool, Ordering};

    use anyhow::Context as _;
    use windows::Win32::Foundation::{
        HANDLE, HWND, LPARAM, LRESULT, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HGDIOBJ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_SET_VALUE, REG_DWORD, REG_NOTIFY_CHANGE_LAST_SET,
        REG_OPTION_NON_VOLATILE, RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegGetValueW,
        RegNotifyChangeKeyValue, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::Win32::System::Threading::{CreateEventW, INFINITE};
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateIconIndirect, CreateWindowExW, DefWindowProcW,
        DispatchMessageW, HICON, HWND_BROADCAST, HWND_MESSAGE, ICONINFO, IDC_ARROW, LoadCursorW,
        MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT,
        RegisterClassW, RegisterWindowMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
        WINDOW_EX_STYLE, WM_APP, WM_CREATE, WM_DESTROY, WM_LBUTTONUP, WM_QUIT, WM_RBUTTONUP,
        WM_SETTINGCHANGE, WNDCLASSW, WS_OVERLAPPED,
    };
    use windows::core::{PCWSTR, w};

    const PERSONALIZE: PCWSTR =
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    /// Our callback into the message-only window.
    const CALLBACK: u32 = WM_APP + 1;

    static DARK: AtomicBool = AtomicBool::new(false);

    pub fn run() -> anyhow::Result<()> {
        DARK.store(is_dark(), Ordering::Relaxed);
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = w!("PawThemeDemo");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hIcon: mode_icon(DARK.load(Ordering::Relaxed)),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                w!("PawShell Appearance"),
                WS_OVERLAPPED,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                // Message-only: never shown.
                Some(HWND_MESSAGE),
                None,
                Some(instance.into()),
                None,
            )
            .context("CreateWindowExW")?;
            let watch = Watch::open();
            if watch.is_none() {
                log::warn!("not watching the appearance: the icon shows only our own changes");
            }
            let events: Vec<HANDLE> = watch.iter().map(|w| w.event).collect();
            loop {
                // The key written (the first handle), or messages waiting.
                let woke = MsgWaitForMultipleObjects(Some(&events), false, INFINITE, QS_ALLINPUT);
                anyhow::ensure!(woke != WAIT_FAILED, "waiting for messages failed");
                if let Some(watch) = watch.as_ref().filter(|_| woke == WAIT_OBJECT_0) {
                    watch.arm();
                    follow(hwnd);
                }
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return Ok(());
                    }
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    /// The Personalize key, watched. Settings and other programs change
    /// the mode too, and a message-only window hears no broadcast of it.
    struct Watch {
        key: HKEY,
        event: HANDLE,
    }

    impl Watch {
        fn open() -> Option<Self> {
            let mut key = HKEY::default();
            unsafe {
                RegOpenKeyExW(HKEY_CURRENT_USER, PERSONALIZE, None, KEY_NOTIFY, &mut key)
                    .ok()
                    .ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                let watch = Watch { key, event };
                watch.arm().then_some(watch)
            }
        }

        /// One notification each time: asked for again after every one.
        fn arm(&self) -> bool {
            unsafe {
                RegNotifyChangeKeyValue(
                    self.key,
                    false,
                    REG_NOTIFY_CHANGE_LAST_SET,
                    Some(self.event),
                    true,
                )
                .is_ok()
            }
        }
    }

    /// Shows the mode the registry holds now, whoever set it.
    fn follow(hwnd: HWND) {
        let dark = is_dark();
        if DARK.swap(dark, Ordering::Relaxed) != dark {
            log::info!("appearance is now {}", if dark { "dark" } else { "light" });
            let _ = modify_icon(hwnd);
        }
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CREATE => {
                if let Err(err) = add_icon(hwnd) {
                    log::error!("tray icon: {err:#}");
                }
                LRESULT(0)
            }
            m if m == taskbar_created() => {
                let _ = add_icon(hwnd);
                LRESULT(0)
            }
            CALLBACK => {
                let event = lparam.0 as u32;
                if event == WM_LBUTTONUP || event == WM_RBUTTONUP {
                    toggle();
                    let _ = modify_icon(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = remove_icon(hwnd);
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn taskbar_created() -> u32 {
        static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
    }

    /// Only the mode. The shell shows the program's name as the title and
    /// this as the second line (Stage Manager's tooltip is "Enabled" or
    /// "Disabled", not the program's name again).
    fn tip() -> String {
        if DARK.load(Ordering::Relaxed) {
            "Dark".into()
        } else {
            "Light".into()
        }
    }

    fn nid(hwnd: HWND) -> anyhow::Result<NOTIFYICONDATAW> {
        let tip = tip();
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: CALLBACK,
            hIcon: mode_icon(DARK.load(Ordering::Relaxed)),
            ..Default::default()
        };
        for (i, c) in tip.encode_utf16().take(data.szTip.len() - 1).enumerate() {
            data.szTip[i] = c;
        }
        Ok(data)
    }

    /// Sun or moon, created once and kept for the life of the process.
    fn mode_icon(dark: bool) -> HICON {
        static ICONS: std::sync::OnceLock<[isize; 2]> = std::sync::OnceLock::new();
        let icons = ICONS.get_or_init(|| {
            [
                make_icon(false).map(|icon| icon.0 as isize).unwrap_or(0),
                make_icon(true).map(|icon| icon.0 as isize).unwrap_or(0),
            ]
        });
        HICON(icons[usize::from(dark)] as *mut _)
    }

    /// 32 px, so the shell can show it without scaling a 16 px stock icon.
    fn make_icon(dark: bool) -> Option<HICON> {
        const N: i32 = 32;
        let mut px = vec![0u8; (N * N * 4) as usize];
        let put = |px: &mut [u8], x: i32, y: i32, bgr: [u8; 3], alpha: u8| {
            if (0..N).contains(&x) && (0..N).contains(&y) {
                let i = ((y * N + x) * 4) as usize;
                px[i..i + 3].copy_from_slice(&bgr);
                px[i + 3] = alpha;
            }
        };
        let disc = |px: &mut [u8], cx: i32, cy: i32, radius: i32, bgr: [u8; 3], alpha: u8| {
            for y in (cy - radius)..=(cy + radius) {
                for x in (cx - radius)..=(cx + radius) {
                    let (dx, dy) = (x - cx, y - cy);
                    if dx * dx + dy * dy <= radius * radius {
                        put(px, x, y, bgr, alpha);
                    }
                }
            }
        };
        if dark {
            // Crescent: a disc with a shifted disc cut out of it.
            let color = [220, 140, 90];
            disc(&mut px, 14, 16, 10, color, 255);
            disc(&mut px, 20, 13, 8, color, 0);
        } else {
            let color = [60, 170, 230];
            disc(&mut px, 16, 16, 7, color, 255);
            for n in 0..8 {
                let angle = n as f32 * std::f32::consts::FRAC_PI_4;
                let (s, c) = (angle.sin(), angle.cos());
                for d in 10..=14 {
                    let x = 16 + (c * d as f32).round() as i32;
                    let y = 16 + (s * d as f32).round() as i32;
                    put(&mut px, x, y, color, 255);
                    put(&mut px, x + 1, y, color, 255);
                }
            }
        }
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: N,
                    biHeight: -N,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(color.0));
                return None;
            }
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
            let mask_bytes = vec![0u8; (((N + 15) / 16) * 2 * N) as usize];
            let mask = CreateBitmap(N, N, 1, 1, Some(mask_bytes.as_ptr() as *const _));
            let made = CreateIconIndirect(&ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: color,
            });
            let _ = DeleteObject(HGDIOBJ(color.0));
            let _ = DeleteObject(HGDIOBJ(mask.0));
            made.ok()
        }
    }

    fn add_icon(hwnd: HWND) -> anyhow::Result<()> {
        let data = nid(hwnd)?;
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &data)
                .ok()
                .context("Shell_NotifyIcon ADD")?;
        }
        Ok(())
    }

    fn modify_icon(hwnd: HWND) -> anyhow::Result<()> {
        let data = nid(hwnd)?;
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data)
                .ok()
                .context("Shell_NotifyIcon MODIFY")?;
        }
        Ok(())
    }

    fn remove_icon(hwnd: HWND) -> anyhow::Result<()> {
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        Ok(())
    }

    fn is_dark() -> bool {
        registry_dword(w!("SystemUsesLightTheme")).unwrap_or(1) == 0
    }

    fn toggle() {
        // From what the registry holds, not from what was last shown.
        let dark = !is_dark();
        DARK.store(dark, Ordering::Relaxed);
        let light = if dark { 0u32 } else { 1u32 };
        set_dword(w!("SystemUsesLightTheme"), light);
        set_dword(w!("AppsUseLightTheme"), light);
        announce();
        log::info!("appearance: {}", if dark { "dark" } else { "light" });
    }

    /// Tells every window that the mode changed, as Settings does. Programs
    /// already running keep the old colours otherwise: an Explorer process
    /// from before the change opens windows half light, half dark.
    ///
    /// On a thread of its own: each busy window may take the whole timeout.
    /// (`SendNotifyMessage` would not wait, but refuses messages with a
    /// pointer.)
    fn announce() {
        let spawned = std::thread::Builder::new()
            .name("announce".into())
            .spawn(|| unsafe {
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    WPARAM(0),
                    LPARAM(w!("ImmersiveColorSet").as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    1000,
                    None,
                );
            });
        if let Err(err) = spawned {
            log::warn!("cannot announce the appearance: {err}");
        }
    }

    fn registry_dword(value: PCWSTR) -> Option<u32> {
        let mut data = 0u32;
        let mut size = 4u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PERSONALIZE,
                value,
                RRF_RT_REG_DWORD,
                None,
                Some(&mut data as *mut _ as *mut _),
                Some(&mut size),
            )
        };
        status.is_ok().then_some(data)
    }

    fn set_dword(value: PCWSTR, data: u32) {
        unsafe {
            let mut key = Default::default();
            let mut disposition = Default::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PERSONALIZE,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                Some(&mut disposition),
            )
            .is_err()
            {
                return;
            }
            let bytes = data.to_le_bytes();
            let _ = RegSetValueExW(key, value, None, REG_DWORD, Some(&bytes));
            let _ = RegCloseKey(key);
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    use anyhow::Context as _;
    use zbus::blocking::Connection;

    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    const WATCHER_PATH: &str = "/StatusNotifierWatcher";
    const PATH: &str = "/StatusNotifierItem";

    type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

    #[derive(Clone)]
    struct Item {
        dark: Arc<Mutex<bool>>,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl Item {
        #[zbus(property)]
        fn id(&self) -> &str {
            "paw-theme"
        }

        #[zbus(property)]
        fn title(&self) -> &str {
            "Appearance"
        }

        #[zbus(property)]
        fn status(&self) -> &str {
            "Active"
        }

        #[zbus(property)]
        fn category(&self) -> &str {
            "SystemServices"
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Pixmaps {
            vec![(32, 32, paint(*self.dark.lock().unwrap()))]
        }

        #[zbus(property)]
        fn tool_tip(&self) -> (String, Pixmaps, String, String) {
            let body = if *self.dark.lock().unwrap() {
                "Dark"
            } else {
                "Light"
            };
            // Title stays empty: the item's title is the name, this is only
            // the mode (the shell's second line).
            (String::new(), Vec::new(), String::new(), body.into())
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> zbus::zvariant::ObjectPath<'static> {
            zbus::zvariant::ObjectPath::try_from("/NO_DBUSMENU").unwrap()
        }

        fn activate(&self, _x: i32, _y: i32) {
            let mut dark = self.dark.lock().unwrap();
            *dark = !*dark;
            set_dark(*dark);
            log::info!("appearance: {}", if *dark { "dark" } else { "light" });
            drop(dark);
            notify_icon();
        }

        fn secondary_activate(&self, x: i32, y: i32) {
            self.activate(x, y);
        }

        fn scroll(&self, _delta: i32, _orientation: &str) {}
    }

    pub fn run() -> anyhow::Result<()> {
        let dark = Arc::new(Mutex::new(is_dark()));
        let item = Item { dark };
        let connection = Connection::session().context("session bus")?;
        let _ = BUS.set(connection.clone());
        connection
            .object_server()
            .at(PATH, item)
            .context("serve StatusNotifierItem")?;
        // Wait for a watcher (PawShell, or another desktop's).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            match connection.call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &(PATH,),
            ) {
                Ok(_) => break,
                Err(err) => {
                    anyhow::ensure!(
                        std::time::Instant::now() < deadline,
                        "StatusNotifierWatcher unavailable: {err}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
        log::info!("registered with StatusNotifierWatcher");
        // Park: zbus keeps the connection alive; park the main thread.
        loop {
            std::thread::park();
        }
    }

    static BUS: std::sync::OnceLock<Connection> = std::sync::OnceLock::new();

    /// The shell re-reads the icon and tooltip when the item signals.
    fn notify_icon() {
        let Some(bus) = BUS.get() else {
            return;
        };
        for signal in ["NewIcon", "NewToolTip"] {
            let _ = bus.emit_signal(
                None::<&str>,
                PATH,
                "org.kde.StatusNotifierItem",
                signal,
                &(),
            );
        }
    }

    /// 32×32 ARGB: a sun, or a crescent. Network byte order, as SNI wants.
    fn paint(dark: bool) -> Vec<u8> {
        const N: i32 = 32;
        let mut px = vec![0u8; (N * N * 4) as usize];
        let put = |px: &mut [u8], x: i32, y: i32, rgb: [u8; 3], alpha: u8| {
            if (0..N).contains(&x) && (0..N).contains(&y) {
                let i = ((y * N + x) * 4) as usize;
                px[i] = alpha;
                px[i + 1] = rgb[0];
                px[i + 2] = rgb[1];
                px[i + 3] = rgb[2];
            }
        };
        let disc = |px: &mut [u8], cx: i32, cy: i32, radius: i32, rgb: [u8; 3], alpha: u8| {
            for y in (cy - radius)..=(cy + radius) {
                for x in (cx - radius)..=(cx + radius) {
                    let (dx, dy) = (x - cx, y - cy);
                    if dx * dx + dy * dy <= radius * radius {
                        put(px, x, y, rgb, alpha);
                    }
                }
            }
        };
        if dark {
            let color = [90, 140, 220];
            disc(&mut px, 14, 16, 10, color, 255);
            disc(&mut px, 20, 13, 8, color, 0);
        } else {
            let color = [230, 170, 60];
            disc(&mut px, 16, 16, 7, color, 255);
            for n in 0..8 {
                let angle = n as f32 * std::f32::consts::FRAC_PI_4;
                let (s, c) = (angle.sin(), angle.cos());
                for d in 10..=14 {
                    let x = 16 + (c * d as f32).round() as i32;
                    let y = 16 + (s * d as f32).round() as i32;
                    put(&mut px, x, y, color, 255);
                    put(&mut px, x + 1, y, color, 255);
                }
            }
        }
        px
    }

    fn is_dark() -> bool {
        Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .is_some_and(|s| s.contains("prefer-dark"))
    }

    fn set_dark(dark: bool) {
        let value = if dark { "prefer-dark" } else { "prefer-light" };
        let _ = Command::new("gsettings")
            .args(["set", "org.gnome.desktop.interface", "color-scheme", value])
            .status();
    }
}
