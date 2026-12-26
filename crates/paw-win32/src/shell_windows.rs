//! The desktop as other programs find it, while PawShell is the shell.
//!
//! A program running as administrator that wants to start another one as the
//! plain user asks the shell to: it finds the desktop in `IShellWindows`,
//! goes from its browser to its view, and calls `ShellExecute` of the view's
//! `Shell.Application`, which then runs in the shell's process. Installers
//! do so for "run the program now", and Jottacloud's shortcut for every
//! start. Explorer registers its desktop there; without it they find nothing
//! and often end without a word.
//!
//! Only that way is provided: the desktop's folder, its items and the
//! selection are not.

use std::ffi::c_void;

use windows::Win32::Foundation::{
    E_NOINTERFACE, E_NOTIMPL, E_POINTER, ERROR_SUCCESS, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    CoCreateInstance, CoInitializeEx, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch,
    IDispatch_Impl, IServiceProvider, IServiceProvider_Impl, IStream, ITypeInfo,
};
use windows::Win32::System::Ole::{IOleWindow_Impl, OLEMENUGROUPWIDTHS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE,
    REG_OPTION_VOLATILE, RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegGetValueW,
    RegSetValueExW,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Controls::{LPFNSVADDPROPSHEETPAGE, TBBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    _SVGIO, FOLDERSETTINGS, Folder, FolderItem, FolderItems, IShellBrowser, IShellBrowser_Impl,
    IShellFolderViewDual, IShellFolderViewDual_Impl, IShellView, IShellView_Impl, IShellWindows,
    SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, Shell, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, HMENU, MSG, TranslateMessage,
};
use windows::core::{BOOL, BSTR, GUID, HSTRING, Interface, PCWSTR, Ref, Result, implement, w};

/// Registers `desktop` (the shell window) as the desktop. For the life of
/// the process, on a thread of its own: `ShellExecute` needs an STA.
pub fn start(desktop: isize) {
    std::thread::Builder::new()
        .name("paw-shell-windows".into())
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            // Without Explorer the list is kept by a process that lives
            // while somebody uses it: `_list` keeps it (and our entry).
            let _list = match register(desktop) {
                Ok(list) => {
                    log::info!("desktop registered in IShellWindows");
                    list
                }
                Err(err) => {
                    log::warn!("registering the desktop in IShellWindows: {err}");
                    return;
                }
            };
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
}

unsafe fn register(desktop: isize) -> Result<IShellWindows> {
    unsafe {
        let list: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        // The list may outlive the shell, and keeps the entry of one that
        // ended; the oldest is the one found, so it would hide ours. We own
        // the shell window, so any desktop there is a former one, also when
        // it still seems alive (its process is just ending).
        if has_desktop(&list)
            && let Some(cookie) = last_cookie()
        {
            log::info!("removing the last shell's desktop from IShellWindows");
            list.Revoke(cookie)?;
        }
        if has_desktop(&list) {
            log::warn!("IShellWindows has another desktop, which may hide ours");
        }
        let entry: IDispatch = Desktop { window: desktop }.into();
        // Window handles have 32 significant bits.
        let cookie = list.Register(&entry, desktop as i32, SWC_DESKTOP)?;
        remember_cookie(cookie);
        // It is found by its place only: CSIDL_DESKTOP.
        let placed = list.OnNavigate(cookie, &VARIANT::from(0i32));
        if let Err(err) = placed.and_then(|()| find(&list)) {
            let _ = list.Revoke(cookie);
            return Err(err);
        }
        Ok(list)
    }
}

/// Whether a desktop is in the list, be it alive or not.
unsafe fn has_desktop(list: &IShellWindows) -> bool {
    match unsafe { find(list) } {
        Ok(_) => true,
        Err(err) => err.code().is_err(),
    }
}

/// The desktop in the list. When there is none, the error's code is `S_OK`.
unsafe fn find(list: &IShellWindows) -> Result<IDispatch> {
    let mut window = 0;
    unsafe {
        list.FindWindowSW(
            &VARIANT::from(0i32), // CSIDL_DESKTOP
            &VARIANT::default(),
            SWC_DESKTOP,
            &mut window,
            SWFO_NEEDDISPATCH,
        )
    }
}

/// Our entry's number in the list, for the next shell. Gone at sign-out, as
/// the list is.
const STATE: &str = r"Software\PawShell\ShellWindows";
const COOKIE: PCWSTR = w!("Desktop");

fn last_cookie() -> Option<i32> {
    let mut value = 0i32;
    let mut len = size_of::<i32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(STATE),
            COOKIE,
            RRF_RT_REG_DWORD,
            None,
            Some(&raw mut value as *mut _),
            Some(&mut len),
        )
    };
    (status == ERROR_SUCCESS).then_some(value)
}

fn remember_cookie(cookie: i32) {
    // The parent on its own first: a volatile key makes missing parents
    // volatile too, and other settings live there.
    for (path, options) in [
        (r"Software\PawShell", REG_OPTION_NON_VOLATILE),
        (STATE, REG_OPTION_VOLATILE),
    ] {
        let mut key = HKEY::default();
        unsafe {
            let status = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                None,
                options,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            );
            if status != ERROR_SUCCESS {
                log::warn!("remembering the IShellWindows entry: {status:?}");
                return;
            }
            if path == STATE {
                let _ = RegSetValueExW(key, COOKIE, None, REG_DWORD, Some(&cookie.to_le_bytes()));
            }
            let _ = RegCloseKey(key);
        }
    }
}

/// Asks the shell, whichever it is, to start a program: what the programs
/// described above do. For the `shell_windows` example.
#[doc(hidden)]
pub fn execute_through_shell(file: &str, args: &str) -> Result<()> {
    use windows::Win32::UI::Shell::IShellDispatch2;
    unsafe {
        let list: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let none = VARIANT::default();
        let browser: IShellBrowser = find(&list)?
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let background: IDispatch = browser
            .QueryActiveShellView()?
            .GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = background
            .cast::<IShellFolderViewDual>()?
            .Application()?
            .cast()?;
        shell.ShellExecute(
            &BSTR::from(file),
            &VARIANT::from(BSTR::from(args)),
            &none,
            &none,
            &none,
        )
    }
}

/// Hands out `object` as the interface asked for.
unsafe fn give<T: Interface>(object: T, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
    if iid.is_null() || out.is_null() {
        return Err(E_POINTER.into());
    }
    unsafe {
        *out = std::ptr::null_mut();
        object.query(iid, out).ok()
    }
}

/// `IDispatch` by name (scripts) is not provided, only the interfaces.
macro_rules! no_names {
    ($type:ident) => {
        impl IDispatch_Impl for $type {
            fn GetTypeInfoCount(&self) -> Result<u32> {
                Ok(0)
            }
            fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
                Err(E_NOTIMPL.into())
            }
            fn GetIDsOfNames(
                &self,
                _: *const GUID,
                _: *const PCWSTR,
                _: u32,
                _: u32,
                _: *mut i32,
            ) -> Result<()> {
                Err(E_NOTIMPL.into())
            }
            fn Invoke(
                &self,
                _: i32,
                _: *const GUID,
                _: u32,
                _: DISPATCH_FLAGS,
                _: *const DISPPARAMS,
                _: *mut VARIANT,
                _: *mut EXCEPINFO,
                _: *mut u32,
            ) -> Result<()> {
                Err(E_NOTIMPL.into())
            }
        }
    };
}

macro_rules! ole_window {
    ($type:ident) => {
        impl IOleWindow_Impl for $type {
            fn GetWindow(&self) -> Result<HWND> {
                Ok(HWND(self.window as *mut _))
            }
            fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
                Err(E_NOTIMPL.into())
            }
        }
    };
}

/// The desktop in the list, and its browser.
#[implement(IDispatch, IServiceProvider, IShellBrowser)]
struct Desktop {
    window: isize,
}

no_names!(Desktop_Impl);
ole_window!(Desktop_Impl);

impl IServiceProvider_Impl for Desktop_Impl {
    fn QueryService(
        &self,
        service: *const GUID,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if service.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *out = std::ptr::null_mut();
            if *service != SID_STopLevelBrowser {
                return Err(E_NOINTERFACE.into());
            }
            let browser: IShellBrowser = Desktop {
                window: self.window,
            }
            .into();
            give(browser, iid, out)
        }
    }
}

impl IShellBrowser_Impl for Desktop_Impl {
    fn InsertMenusSB(&self, _: HMENU, _: *mut OLEMENUGROUPWIDTHS) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetMenuSB(&self, _: HMENU, _: isize, _: HWND) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn RemoveMenusSB(&self, _: HMENU) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetStatusTextSB(&self, _: &PCWSTR) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnableModelessSB(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn TranslateAcceleratorSB(&self, _: *const MSG, _: u16) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn BrowseObject(&self, _: *const ITEMIDLIST, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetViewStateStream(&self, _: u32) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
    fn GetControlWindow(&self, _: u32) -> Result<HWND> {
        Err(E_NOTIMPL.into())
    }
    fn SendControlMsg(&self, _: u32, _: u32, _: WPARAM, _: LPARAM, _: *mut LRESULT) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryActiveShellView(&self) -> Result<IShellView> {
        Ok(View {
            window: self.window,
        }
        .into())
    }
    fn OnViewWindowActive(&self, _: Ref<IShellView>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SetToolbarItems(&self, _: *const TBBUTTON, _: u32, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IShellView)]
struct View {
    window: isize,
}

ole_window!(View_Impl);

impl IShellView_Impl for View_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> windows::core::HRESULT {
        E_NOTIMPL
    }
    fn EnableModeless(&self, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UIActivate(&self, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Refresh(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn CreateViewWindow(
        &self,
        _: Ref<IShellView>,
        _: *const FOLDERSETTINGS,
        _: Ref<IShellBrowser>,
        _: *const RECT,
    ) -> Result<HWND> {
        Err(E_NOTIMPL.into())
    }
    fn DestroyViewWindow(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> {
        Err(E_NOTIMPL.into())
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SaveViewState(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn SelectItem(&self, _: *const ITEMIDLIST, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetItemObject(&self, item: &_SVGIO, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *out = std::ptr::null_mut();
            if *item != SVGIO_BACKGROUND {
                return Err(E_NOINTERFACE.into());
            }
            let background: IShellFolderViewDual = Background.into();
            give(background, iid, out)
        }
    }
}

/// The view as scripts see it: here only the way to `Shell.Application`.
#[implement(IShellFolderViewDual)]
struct Background;

no_names!(Background_Impl);

impl IShellFolderViewDual_Impl for Background_Impl {
    /// Windows' own object, made in this process: what it starts is started
    /// by the shell.
    fn Application(&self) -> Result<IDispatch> {
        unsafe { CoCreateInstance(&Shell, None, CLSCTX_INPROC_SERVER) }
    }
    fn Parent(&self) -> Result<IDispatch> {
        Err(E_NOTIMPL.into())
    }
    fn Folder(&self) -> Result<Folder> {
        Err(E_NOTIMPL.into())
    }
    fn SelectedItems(&self) -> Result<FolderItems> {
        Err(E_NOTIMPL.into())
    }
    fn FocusedItem(&self) -> Result<FolderItem> {
        Err(E_NOTIMPL.into())
    }
    fn SelectItem(&self, _: *const VARIANT, _: i32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn PopupItemMenu(&self, _: Ref<FolderItem>, _: &VARIANT, _: &VARIANT) -> Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn Script(&self) -> Result<IDispatch> {
        Err(E_NOTIMPL.into())
    }
    fn ViewOptions(&self) -> Result<i32> {
        Err(E_NOTIMPL.into())
    }
}
