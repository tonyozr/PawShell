//! MIT-MAGIC-COOKIE-1 authorization: a random cookie per server run, kept
//! in the user's Xauthority file (`$XAUTHORITY`, else `~/.Xauthority`) for
//! the clients that read it (libxcb, x11rb, `xauth`), and checked when a
//! client connects.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) const PROTOCOL: &[u8] = b"MIT-MAGIC-COOKIE-1";
pub(crate) const COOKIE_LEN: usize = 16;

const FAMILY_INTERNET: u16 = 0;
const FAMILY_LOCAL: u16 = 256;
const FAMILY_WILD: u16 = 0xffff;

/// One file at a time within this process; other processes are not locked
/// out (the file is replaced atomically, so it never reads half-written).
static FILE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    family: u16,
    address: Vec<u8>,
    number: Vec<u8>,
    name: Vec<u8>,
    data: Vec<u8>,
}

pub(crate) fn new_cookie() -> io::Result<[u8; COOKIE_LEN]> {
    let mut cookie = [0u8; COOKIE_LEN];
    getrandom::fill(&mut cookie).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(cookie)
}

/// Whether a client's protocol name and data are the cookie. The data is
/// compared in time independent of where it differs.
pub(crate) fn accepts(cookie: &[u8; COOKIE_LEN], name: &[u8], data: &[u8]) -> bool {
    let name_ok = name == PROTOCOL;
    let data_ok =
        data.len() == COOKIE_LEN && data.iter().zip(cookie).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0;
    name_ok & data_ok
}

/// `$XAUTHORITY`, else `~/.Xauthority`.
pub(crate) fn path() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("XAUTHORITY").filter(|p| !p.is_empty()) {
        return Ok(path.into());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .ok_or_else(|| io::Error::other("neither XAUTHORITY nor HOME is set"))?;
    Ok(Path::new(&home).join(".Xauthority"))
}

/// The name clients look the FamilyLocal entry up by: what gethostname()
/// gives them, byte for byte (the lookup is case-sensitive).
fn hostname() -> Vec<u8> {
    // gethostname(3): the BSDs have neither /proc/sys nor /etc/hostname.
    #[cfg(unix)]
    {
        let mut name = [0u8; 256];
        // SAFETY: the buffer is ours and its length is passed.
        if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0 {
            let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            if len > 0 {
                return name[..len].to_vec();
            }
        }
    }
    // Winsock's gethostname() is the DNS host name ("Horizon"), as typed;
    // %COMPUTERNAME% is the NetBIOS name, upper-cased ("HORIZON"), and
    // clients that ask gethostname() would not find it.
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{
            ComputerNameDnsHostname, GetComputerNameExW,
        };
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: the buffer is ours and its length is passed.
        let ok = unsafe {
            GetComputerNameExW(
                ComputerNameDnsHostname,
                Some(windows::core::PWSTR(name.as_mut_ptr())),
                &mut len,
            )
        };
        if ok.is_ok() && len > 0 {
            return String::from_utf16_lossy(&name[..len as usize]).into_bytes();
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_default()
        .into_bytes()
}

/// Puts the cookie for display `number` first in the file, replacing what
/// an earlier run left for it and keeping every other entry. The file is
/// private to the user (0600 on Unix; on Windows it inherits the profile's
/// permissions).
pub(crate) fn store(path: &Path, number: u16, cookie: &[u8; COOKIE_LEN]) -> io::Result<()> {
    let _guard = FILE.lock().unwrap_or_else(|e| e.into_inner());
    // Through a symlink, to the file it points at.
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let existing = std::fs::read(&path).unwrap_or_default();
    let ours = entries_for(number, cookie);
    let kept: Vec<Entry> = parse(&existing)
        .into_iter()
        .filter(|e| {
            !(e.name == PROTOCOL
                && e.number == number.to_string().as_bytes()
                && ours
                    .iter()
                    .any(|o| o.family == e.family && o.address == e.address))
        })
        .collect();
    // Ours first: clients take the first entry that matches, and one with
    // no display number matches every display (GDM writes such for its
    // own): after it, ours would never be read.
    let entries: Vec<Entry> = ours.into_iter().chain(kept).collect();
    let mut bytes = Vec::new();
    for entry in &entries {
        encode(entry, &mut bytes);
    }
    write_private(&path, &bytes)
}

fn entries_for(number: u16, cookie: &[u8; COOKIE_LEN]) -> Vec<Entry> {
    let entry = |family, address: Vec<u8>| Entry {
        family,
        address,
        number: number.to_string().into_bytes(),
        name: PROTOCOL.to_vec(),
        data: cookie.to_vec(),
    };
    vec![
        // Unix socket clients, and TCP ones that resolve to this host.
        entry(FAMILY_LOCAL, hostname()),
        entry(FAMILY_INTERNET, vec![127, 0, 0, 1]),
        entry(FAMILY_WILD, Vec::new()),
    ]
}

fn encode(entry: &Entry, out: &mut Vec<u8>) {
    out.extend(entry.family.to_be_bytes());
    for field in [&entry.address, &entry.number, &entry.name, &entry.data] {
        out.extend((field.len() as u16).to_be_bytes());
        out.extend(field.iter());
    }
}

/// The entries up to the first malformed one.
fn parse(mut bytes: &[u8]) -> Vec<Entry> {
    fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (head, tail) = bytes.split_at_checked(n)?;
        *bytes = tail;
        Some(head)
    }
    fn u16_be(bytes: &mut &[u8]) -> Option<u16> {
        let b = take(bytes, 2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }
    fn field(bytes: &mut &[u8]) -> Option<Vec<u8>> {
        let n = u16_be(bytes)? as usize;
        take(bytes, n).map(<[u8]>::to_vec)
    }
    let mut entries = Vec::new();
    while !bytes.is_empty() {
        let Some(entry) = (|| {
            Some(Entry {
                family: u16_be(&mut bytes)?,
                address: field(&mut bytes)?,
                number: field(&mut bytes)?,
                name: field(&mut bytes)?,
                data: field(&mut bytes)?,
            })
        })() else {
            break;
        };
        entries.push(entry);
    }
    entries
}

/// Writes to a new private file next to `path`, then renames it over.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".paw-{}", std::process::id()));
    let temp = PathBuf::from(temp);
    let _ = std::fs::remove_file(&temp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let result = options.open(&temp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_cookie() {
        let cookie = [7u8; COOKIE_LEN];
        assert!(accepts(&cookie, PROTOCOL, &cookie));
        assert!(!accepts(&cookie, PROTOCOL, &[8u8; COOKIE_LEN]));
        assert!(!accepts(&cookie, PROTOCOL, &[]));
        assert!(!accepts(&cookie, b"XDM-AUTHORIZATION-1", &cookie));
        assert!(!accepts(&cookie, b"", b""));
    }

    #[test]
    fn store_replaces_ours_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("paw-auth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Xauthority");
        let other = Entry {
            family: FAMILY_LOCAL,
            address: b"elsewhere".to_vec(),
            number: b"0".to_vec(),
            name: PROTOCOL.to_vec(),
            data: vec![1; COOKIE_LEN],
        };
        // As GDM writes for its own server: no number, every display.
        let any_display = Entry {
            number: Vec::new(),
            data: vec![9; COOKIE_LEN],
            ..other.clone()
        };
        let mut seed = Vec::new();
        encode(&other, &mut seed);
        encode(&any_display, &mut seed);
        std::fs::write(&file, seed).unwrap();

        store(&file, 5, &[2; COOKIE_LEN]).unwrap();
        store(&file, 5, &[3; COOKIE_LEN]).unwrap();

        let entries = parse(&std::fs::read(&file).unwrap());
        assert_eq!(entries.len(), 5);
        assert!(entries[..3].iter().all(|e| e.data == [3; COOKIE_LEN]));
        assert_eq!(entries[3..], [other, any_display]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
