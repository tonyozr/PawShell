//! The Recycle Bin (the dock's Trash) and picking a folder for the dock.

use std::path::PathBuf;

use paw_core::IconData;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SHDefExtractIconW,
    SHEmptyRecycleBinW, SHGSI_ICONLOCATION, SHGetStockIconInfo, SHQUERYRBINFO, SHQueryRecycleBinW,
    SHSTOCKICONINFO, SIGDN_FILESYSPATH, SIID_RECYCLER, SIID_RECYCLERFULL,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows::core::{PCWSTR, w};

/// Whether anything is in the Recycle Bin (all drives).
pub fn is_full() -> Option<bool> {
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info).ok()? };
    Some(info.i64NumItems > 0)
}

/// The system's Recycle Bin icon, empty or full, at about `size` px.
pub fn icon(full: bool, size: u32) -> Option<IconData> {
    unsafe {
        let mut info = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        let which = if full {
            SIID_RECYCLERFULL
        } else {
            SIID_RECYCLER
        };
        SHGetStockIconInfo(which, SHGSI_ICONLOCATION, &mut info).ok()?;
        let mut large = HICON::default();
        // Size: low word for the large icon (up to 256).
        SHDefExtractIconW(
            PCWSTR(info.szPath.as_ptr()),
            info.iIcon,
            0,
            Some(&mut large),
            None,
            size.min(256),
        )
        .ok()
        .ok()?;
        let pixels = crate::icon::hicon_pixels(large);
        let _ = DestroyIcon(large);
        pixels
    }
}

/// Empties the Recycle Bin, with the system's own confirmation and
/// progress. Blocks while those are up: call it off the UI thread.
pub fn empty() {
    unsafe {
        let _ = SHEmptyRecycleBinW(None, PCWSTR::null(), 0);
    }
}

/// Asks for a folder with the system's dialog. Blocks while it is up:
/// call it off the UI thread.
pub fn pick_folder(title: &str) -> Option<PathBuf> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        let title = windows::core::HSTRING::from(title);
        let _ = dialog.SetTitle(&title);
        let _ = dialog.SetOkButtonLabel(w!("Add to Dock"));
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(PathBuf::from)
    }
}

/// Drags a file out to other programs (Explorer, a mail, an editor) the
/// way Explorer does: the shell's own data object and drag image. Call
/// with the left button down, on the UI thread (OLE is initialized there),
/// outside any handler: a modal loop runs until the drop.
pub fn drag_file(path: &std::path::Path) -> bool {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
    use windows::Win32::UI::Shell::{
        BHID_DataObject, IShellItem, SHCreateItemFromParsingName, SHDoDragDrop,
    };
    unsafe {
        let name = windows::core::HSTRING::from(path.as_os_str());
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&name, None) else {
            return false;
        };
        let Ok(data) = item.BindToHandler::<_, IDataObject>(None, &BHID_DataObject) else {
            return false;
        };
        SHDoDragDrop(
            None,
            &data,
            None,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
        )
        .is_ok()
    }
}

/// Paths as SHFileOperation wants them: each ends with a nul, the list
/// with another.
fn path_list<'a>(paths: impl IntoIterator<Item = &'a std::path::Path>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut list = Vec::new();
    for path in paths {
        list.extend(path.as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0);
    list
}

fn file_operation(
    func: u32,
    from: &[std::path::PathBuf],
    to: Option<&std::path::Path>,
    flags: u32,
) {
    use windows::Win32::UI::Shell::{SHFILEOPSTRUCTW, SHFileOperationW};
    if from.is_empty() {
        return;
    }
    let from = path_list(from.iter().map(|p| p.as_path()));
    let to = to.map(|t| path_list([t]));
    let mut op = SHFILEOPSTRUCTW {
        wFunc: func,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: to.as_ref().map_or(PCWSTR::null(), |t| PCWSTR(t.as_ptr())),
        fFlags: flags as u16,
        ..Default::default()
    };
    let result = unsafe { SHFileOperationW(&mut op) };
    if result != 0 {
        log::warn!("file operation {func} failed: {result:#x}");
    }
}

/// Moves files to the Recycle Bin, as a drop on it in Explorer does: no
/// question, unless a file is too big for the bin and would be gone for
/// good. Shows the system's progress; blocks: call it off the UI thread.
pub fn recycle(paths: &[std::path::PathBuf]) {
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING,
    };
    file_operation(
        FO_DELETE,
        paths,
        None,
        (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING).0,
    );
}

/// Moves files into a folder (copies them if they are on another drive,
/// as Explorer does), asking before anything is replaced. Blocks: call it
/// off the UI thread.
pub fn move_into(paths: &[std::path::PathBuf], folder: &std::path::Path) {
    use windows::Win32::UI::Shell::{FO_COPY, FO_MOVE, FOF_ALLOWUNDO};
    let drive = |p: &std::path::Path| {
        p.components()
            .next()
            .map(|c| c.as_os_str().to_ascii_lowercase())
    };
    let same_drive = paths.iter().all(|p| drive(p) == drive(folder));
    // Already there: nothing to do.
    let paths: Vec<_> = paths
        .iter()
        .filter(|p| p.parent() != Some(folder) && p.as_path() != folder)
        .cloned()
        .collect();
    let func = if same_drive { FO_MOVE } else { FO_COPY };
    file_operation(func, &paths, Some(folder), FOF_ALLOWUNDO.0);
}
