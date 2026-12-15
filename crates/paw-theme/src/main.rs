//! Demo tray app for PawShell: a status icon that toggles light and dark
//! appearance. Shipped next to the shell and kept in Control Center by
//! default (see `paw_core::tray::THEME_DEMO`).
//!
//! Click the icon to switch. The tooltip's first line is the app name
//! ("Appearance"); the second is the current mode, shown as the Control
//! Center tile's detail.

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
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, RegCloseKey, RegCreateKeyExW, RegGetValueW,
        RegSetValueExW, RRF_RT_REG_DWORD,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, IDC_ARROW,
        IDI_APPLICATION, LoadCursorW, LoadIconW, MSG, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, HWND_MESSAGE,
        WINDOW_EX_STYLE, WM_APP, WM_CREATE, WM_DESTROY, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
        WS_OVERLAPPED,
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
                hIcon: LoadIconW(None, IDI_APPLICATION)?,
                ..Default::default()
            };
            RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                w!("PawShell Appearance"),
                WS_OVERLAPPED,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                // Message-only: never shown.
                HWND_MESSAGE,
                None,
                Some(instance.into()),
                None,
            )
            .context("CreateWindowExW")?;
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CREATE => {
                let _ = add_icon(hwnd);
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

    fn tip() -> String {
        if DARK.load(Ordering::Relaxed) {
            "Appearance\nDark".into()
        } else {
            "Appearance\nLight".into()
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
            ..Default::default()
        };
        unsafe {
            data.hIcon = LoadIconW(None, IDI_APPLICATION)?;
        }
        for (i, c) in tip.encode_utf16().take(data.szTip.len() - 1).enumerate() {
            data.szTip[i] = c;
        }
        Ok(data)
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
        let dark = !DARK.load(Ordering::Relaxed);
        DARK.store(dark, Ordering::Relaxed);
        let light = if dark { 0u32 } else { 1u32 };
        set_dword(w!("SystemUsesLightTheme"), light);
        set_dword(w!("AppsUseLightTheme"), light);
        log::info!("appearance: {}", if dark { "dark" } else { "light" });
    }

    fn registry_dword(value: PCWSTR) -> Option<u32> {
        let mut data = 0u32;
        let mut size = 4u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PERSONALIZE,
                value,
                RRF_RT_REG_DWORD,
                None,
                Some(&mut data as *mut _ as *mut _),
                Some(&mut size),
            )
            .ok()?;
        }
        Some(data)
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
                Default::default(),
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
            // 16×16 ARGB square: warm in light mode, cool in dark.
            let dark = *self.dark.lock().unwrap();
            let (r, g, b) = if dark { (90, 140, 220) } else { (230, 170, 60) };
            let mut px = Vec::with_capacity(16 * 16 * 4);
            for _ in 0..16 * 16 {
                px.extend_from_slice(&[255, r, g, b]);
            }
            vec![(16, 16, px)]
        }

        #[zbus(property)]
        fn tool_tip(&self) -> (String, Pixmaps, String, String) {
            let dark = *self.dark.lock().unwrap();
            let body = if dark { "Dark" } else { "Light" };
            (String::new(), Vec::new(), "Appearance".into(), body.into())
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

    fn is_dark() -> bool {
        Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .is_some_and(|s| s.contains("prefer-dark"))
    }

    fn set_dark(dark: bool) {
        let value = if dark {
            "prefer-dark"
        } else {
            "prefer-light"
        };
        let _ = Command::new("gsettings")
            .args(["set", "org.gnome.desktop.interface", "color-scheme", value])
            .status();
    }
}
