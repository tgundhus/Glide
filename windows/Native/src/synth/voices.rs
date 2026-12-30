//! Check every file in the installed Piper/eSpeak tree before loading it.
use crate::{catalog::fixed_drive, executor::verified_file, veya};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAG_SEQUENTIAL_SCAN, FILE_LIST_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileInformationByHandle,
};

pub(crate) const TREE: &str = "65AB98CBF967AE30096A5522153869F398C51FF211E03DDC23DCAAFD3B28A7AF";

pub(super) struct Pack {
    pub(super) directory: PathBuf,
    pub(super) runtime: PathBuf,
    // Keep names and contents stable while the native libraries use them by path.
    _leases: Vec<File>,
}

impl Pack {
    pub(super) fn model(&self, no: bool) -> PathBuf {
        self.directory.join(if no {
            "no_NO-talesyntese-medium.onnx"
        } else {
            "en_GB-alba-medium.onnx"
        })
    }
}

pub(super) fn open(dir: &Path) -> Result<Pack, ()> {
    let mut leases = pin_directory(dir)?;
    // Check each bundled component without following links. Fall back to the
    // installed pack only when the bundled one is absent, never on a failed pin.
    let mut directory = dir.to_owned();
    for part in ["models", "replies", "v1"] {
        directory.push(part);
        if fs::symlink_metadata(&directory).is_err_and(|err| err.kind() == ErrorKind::NotFound) {
            directory = veya::local_app_data()
                .ok_or(())?
                .join(r"Clicky\models\replies\v1");
            leases.extend(pin_directory(&directory)?);
            break;
        }
        leases.push(lease(&directory, true)?.0);
    }
    let runtime = dir.join("onnxruntime.dll");
    let dll = verified_file(&runtime, veya::RUNTIME, Some(16_462_648)).map_err(|_| ())?;
    inspect(&dll, false)?;
    leases.push(dll);
    leases.extend(verify_tree(&directory, 401, 144_867_245, TREE)?);
    Ok(Pack {
        directory,
        runtime,
        _leases: leases,
    })
}

fn inspect(handle: &File, directory: bool) -> Result<u64, ()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The borrowed handle stays open and info is writable for the call.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0
        || info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && info.nNumberOfLinks != 1)
    {
        return Err(());
    }
    Ok((u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow))
}

pub(crate) fn lease(path: &Path, directory: bool) -> Result<(File, u64), ()> {
    let mut options = OpenOptions::new();
    if directory {
        options
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    } else {
        options
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN);
    }
    let handle = options.open(path).map_err(|_| ())?;
    let length = inspect(&handle, directory)?;
    Ok((handle, length))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.ends_with([' ', '.'])
        && !name.contains([':', '/', '\\'])
        && !name.chars().any(char::is_control)
}

// Pin every ancestor before descending. Never resolve a junction to "verify" its target.
pub(crate) fn pin_directory(path: &Path) -> Result<Vec<File>, ()> {
    let name = path.to_str().ok_or(())?;
    if !fixed_drive(name) {
        return Err(());
    }
    let mut current = PathBuf::from(&name[..3]);
    let mut handles = Vec::new();
    for part in name[3..].split('\\') {
        if !valid_name(part) {
            return Err(());
        }
        current.push(part);
        handles.push(lease(&current, true)?.0);
    }
    Ok(handles)
}

struct Tree {
    entries: Vec<(String, File, bool)>,
    limit: usize,
    remaining: u64,
}

impl Tree {
    fn collect(&mut self, path: &Path, prefix: &str, depth: usize) -> Result<(), ()> {
        if depth > 3 {
            return Err(());
        }
        for item in fs::read_dir(path).map_err(|_| ())? {
            let item = item.map_err(|_| ())?;
            let name = item.file_name().into_string().map_err(|_| ())?;
            if self.entries.len() >= self.limit || !valid_name(&name) {
                return Err(());
            }
            let directory = item.file_type().map_err(|_| ())?.is_dir();
            let path = item.path();
            let (handle, length) = lease(&path, directory)?;
            if !directory {
                if length == 0 {
                    return Err(());
                }
                self.remaining = self.remaining.checked_sub(length).ok_or(())?;
            }
            self.entries
                .push((format!("{prefix}{name}"), handle, directory));
            if directory {
                self.collect(&path, &format!("{prefix}{name}/"), depth + 1)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn verify_tree(
    path: &Path,
    limit: usize,
    bytes: u64,
    expected: &str,
) -> Result<Vec<File>, ()> {
    let mut tree = Tree {
        entries: Vec::with_capacity(limit),
        limit,
        remaining: bytes,
    };
    tree.collect(path, "", 0)?;
    if tree.entries.len() != limit || tree.remaining != 0 {
        return Err(());
    }
    // .NET StringComparer.Ordinal orders UTF-16 code units. Hash UTF-8 relative
    // path + NUL + uppercase file digest (or "/" for a directory) + LF.
    tree.entries
        .sort_unstable_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut buffer = vec![0u8; 128 * 1024];
    let mut digest = Sha256::new();
    let mut handles = Vec::with_capacity(limit);
    for (name, mut file, directory) in tree.entries {
        digest.update(name.as_bytes());
        digest.update([0]);
        if directory {
            digest.update(b"/");
        } else {
            let mut contents = Sha256::new();
            loop {
                let n = file.read(&mut buffer).map_err(|_| ())?;
                if n == 0 {
                    break;
                }
                contents.update(&buffer[..n]);
            }
            digest.update(format!("{:X}", contents.finalize()));
        }
        digest.update(b"\n");
        handles.push(file);
    }
    if format!("{:X}", digest.finalize()) != expected {
        return Err(());
    }
    Ok(handles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_unambiguous_paths_are_accepted() {
        for path in [
            r"models\replies",
            r"\\server\voices",
            r"C:\..\models",
            r"C:\bad:stream",
        ] {
            assert!(pin_directory(Path::new(path)).is_err());
        }
        for name in ["", ".", "..", "trailing ", "dot.", "other:stream", "x\ny"] {
            assert!(!valid_name(name));
        }
    }

    #[test]
    fn verified_tree_keeps_files_locked_and_rejects_changes() {
        const PIN: &str = "237B49155A42B42E8E79DBF22912E8B3B1D01BDA2440F8E62F3F12390F33EAEE";
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(r".tmp\native-voice-tests");
        fs::create_dir_all(&parent).unwrap();
        let root = parent.join(std::process::id().to_string());
        fs::create_dir(&root).unwrap();
        let model = root.join("voice.onnx");
        let data = root.join("data");
        let sound = data.join("phondata");
        fs::write(&model, b"abc").unwrap();
        fs::create_dir(&data).unwrap();
        fs::write(&sound, b"sound").unwrap();
        let ancestors = pin_directory(&root).unwrap();
        let handles = verify_tree(&root, 3, 8, PIN).unwrap();
        assert_eq!(fs::read(&model).unwrap(), b"abc");
        assert!(OpenOptions::new().write(true).open(&model).is_err());
        assert!(fs::rename(&data, root.join("moved")).is_err());
        drop(handles);
        assert!(verify_tree(&root, 3, 7, PIN).is_err());
        assert!(verify_tree(&root, 3, 9, PIN).is_err());
        fs::write(&model, b"xyz").unwrap();
        assert!(verify_tree(&root, 3, 8, PIN).is_err());
        fs::write(&model, b"abc").unwrap();
        let extra = root.join("extra.dll");
        fs::write(&extra, b"extra").unwrap();
        assert!(verify_tree(&root, 3, 8, PIN).is_err());
        fs::remove_file(&extra).unwrap();
        let alias = parent.join(format!("{}.alias", std::process::id()));
        fs::hard_link(&model, &alias).unwrap();
        assert!(verify_tree(&root, 3, 8, PIN).is_err());
        fs::remove_file(alias).unwrap();
        drop(ancestors);
        fs::remove_file(model).unwrap();
        fs::remove_file(sound).unwrap();
        fs::remove_dir(data).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
