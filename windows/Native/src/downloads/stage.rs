//! Staging and atomic publication on the destination volume.
use super::{IO, LOCAL, Result, voices};
use crate::catalog::fixed_drive;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows::Win32::System::Com::CoCreateGuid;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, GetDiskFreeSpaceExW};

pub(super) fn create(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| IO.into())
}

fn ensure_dir(path: &Path) -> Result<File> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return Err(IO.into()),
    }
    voices::lease(path, true)
        .map(|v| v.0)
        .map_err(|_| LOCAL.into())
}

// Lock parents from the drive down before creating a child. Creating the whole
// path with create_dir_all first could end up writing through a junction.
fn ensure_ancestors(path: &Path) -> Result<Vec<File>> {
    let name = path.to_str().ok_or(LOCAL)?;
    if !fixed_drive(name) {
        return Err(LOCAL.into());
    }
    let mut prefix = PathBuf::from(&name[..3]);
    let mut held = Vec::new();
    for part in name[3..].split('\\') {
        if part.is_empty() || part.ends_with([' ', '.']) {
            return Err(LOCAL.into());
        }
        prefix.push(part);
        held.push(ensure_dir(&prefix)?);
    }
    Ok(held)
}

pub(super) fn space(path: &Path, bytes: u64) -> Result<()> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    // SAFETY: NUL-terminated local path and a writable count. Other outputs are optional.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, null_mut(), null_mut()) } == 0 {
        return Err(IO.into());
    }
    if available < bytes {
        return Err(format!(
            "Free at least {} MB more to install this model.",
            (bytes - available).div_ceil(1_000_000)
        ));
    }
    Ok(())
}

pub(super) struct Stage {
    destination: PathBuf,
    root: PathBuf,
    lock: Option<File>,
    _parents: Vec<File>,
}

impl Stage {
    pub fn new(destination: &Path, bytes: u64) -> Result<Self> {
        let parent = destination.parent().ok_or(LOCAL)?;
        let held = ensure_ancestors(parent)?;
        space(parent, bytes)?;
        // SAFETY: No pointers; CoCreateGuid returns an owned GUID.
        let id = unsafe { CoCreateGuid() }.map_err(|_| IO)?;
        let root = parent.join(format!(".install-{id:?}"));
        fs::create_dir(&root).map_err(|_| IO)?;
        let lock = voices::lease(&root, true).map_err(|_| LOCAL)?.0;
        Ok(Self {
            destination: destination.to_owned(),
            root,
            lock: Some(lock),
            _parents: held,
        })
    }

    pub fn payload(&self) -> PathBuf {
        self.root.join("pack")
    }
    pub fn archive(&self) -> PathBuf {
        self.root.join("archive.zip")
    }

    pub fn folder(&self) -> Result<Folder> {
        let path = self.payload();
        fs::create_dir(&path).map_err(|_| IO)?;
        let lock = voices::lease(&path, true).map_err(|_| LOCAL)?.0;
        Ok(Folder {
            path,
            _root: lock,
            locks: HashMap::new(),
        })
    }

    pub fn publish_file(self) -> Result<()> {
        if self.destination.try_exists().map_err(|_| IO)? {
            voices::lease(&self.destination, false).map_err(|_| LOCAL)?;
        }
        fs::rename(self.payload(), &self.destination).map_err(|_| IO.into())
    }

    pub fn publish(self, repair: bool) -> Result<()> {
        // Retain a damaged pack during repair. Never discard existing user files.
        let backup = self.root.with_extension("previous");
        if repair {
            voices::lease(&self.destination, true).map_err(|_| LOCAL)?;
            fs::rename(&self.destination, &backup).map_err(|_| IO)?;
        }
        if fs::rename(self.payload(), &self.destination).is_err() {
            if repair {
                fs::rename(&backup, &self.destination)
                    .map_err(|_| "Glide couldn't restore the previous model. Its backup is still in the models folder.")?;
            }
            return Err(IO.into());
        }
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Only remove this invocation's private staging directory, never a backup.
        if let Ok(handle) = voices::lease(&self.root, true) {
            drop(handle);
            drop(self.lock.take());
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

pub(super) struct Folder {
    path: PathBuf,
    _root: File,
    locks: HashMap<PathBuf, File>,
}

impl Folder {
    pub fn file(&mut self, name: &str) -> Result<File> {
        let mut path = self.path.clone();
        let mut parts = name.split('/').peekable();
        while let Some(part) = parts.next() {
            if part.is_empty()
                || part.ends_with([' ', '.'])
                || part.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
                || part.chars().any(char::is_control)
            {
                return Err(LOCAL.into());
            }
            path.push(part);
            if parts.peek().is_some() && !self.locks.contains_key(&path) {
                self.locks.insert(path.clone(), ensure_dir(&path)?);
            }
        }
        create(&path)
    }
}
