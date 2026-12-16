//! Linux desktop visibility. Each line in .hidden is a literal basename.
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

fn open(dir: &Path, writable: bool, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(writable)
        .append(create)
        .create(create);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Never follow a redirected .hidden or block on a named pipe.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(dir.join(".hidden"))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other(".hidden is not a regular file"));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        if writable && meta.nlink() != 1 {
            return Err(io::Error::other(".hidden has multiple hard links"));
        }
    }
    Ok(file)
}

fn names(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
}

pub fn read(dir: &Path) -> io::Result<HashSet<Vec<u8>>> {
    let mut file = match open(dir, false, false) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        result => result?,
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(names(&bytes).map(<[u8]>::to_vec).collect())
}

pub fn hide(path: &Path) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?
        .as_encoded_bytes();
    if name.contains(&b'\n') || name.contains(&b'\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A name with a line break cannot be stored in .hidden",
        ));
    }
    path.symlink_metadata()?;
    let mut file = open(dir, true, true)?;
    file.lock()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if names(&bytes).any(|line| line == name) {
        return Ok(());
    }
    let mut line = Vec::new();
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        line.push(b'\n');
    }
    line.extend_from_slice(name);
    line.push(b'\n');
    file.write_all(&line)
}

/// Remove every exact match while keeping other lines byte-for-byte.
pub fn unhide(path: &Path) -> io::Result<()> {
    use std::io::Seek;
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?
        .as_encoded_bytes();
    let mut file = match open(dir, true, false) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    file.lock()?;
    let mut original = Vec::new();
    file.read_to_end(&mut original)?;
    let mut kept = Vec::with_capacity(original.len());
    for line in original.split_inclusive(|&b| b == b'\n') {
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        if content.strip_suffix(b"\r").unwrap_or(content) != name {
            kept.extend_from_slice(line);
        }
    }
    if kept.len() != original.len() {
        file.rewind()?;
        file.write_all(&kept)?;
        file.set_len(kept.len() as u64)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    #[test]
    fn hide_without_renaming_and_restore_by_editing_list() {
        let dir = std::env::temp_dir().join(format!(
            "paw-dot-hidden-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let list = dir.join(".hidden");
        let path = dir.join("Мой файл.txt");
        fs::write(&path, b"content").unwrap();
        assert!(super::read(&dir).unwrap().is_empty());
        assert!(!list.exists());
        fs::write(&list, b"first\r\nsecond").unwrap();
        super::hide(&path).unwrap();
        super::hide(&path).unwrap();
        assert_eq!(
            fs::read(&list).unwrap(),
            "first\r\nsecond\nМой файл.txt\n".as_bytes()
        );
        let hidden = super::read(&dir).unwrap();
        assert!(hidden.contains(b"first".as_slice()));
        assert!(hidden.contains(path.file_name().unwrap().as_encoded_bytes()));
        assert_eq!(fs::read(&path).unwrap(), b"content");
        super::unhide(&path).unwrap();
        super::unhide(&path).unwrap();
        assert_eq!(fs::read(&list).unwrap(), b"first\r\nsecond\n");
        assert!(
            !super::read(&dir)
                .unwrap()
                .contains(path.file_name().unwrap().as_encoded_bytes())
        );
        fs::remove_file(&list).unwrap();
        super::hide(&path).unwrap();
        assert_eq!(fs::read(&list).unwrap(), "Мой файл.txt\n".as_bytes());
        fs::remove_file(list).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
