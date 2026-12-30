//! A trusted launch needs both the signer's identity and an unbroken lease on the
//! path. Never follow an unchecked link or use the search path at launch time.
use super::Client;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::Read,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND},
        Security::{
            Cryptography::{
                CERT_NAME_INFO, CertRDNValueToStrW, CryptDecodeObjectEx, X509_ASN_ENCODING,
                X509_NAME, szOID_COMMON_NAME,
            },
            WinTrust::{
                WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
                WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE,
                WTD_REVOCATION_CHECK_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
                WTD_UI_NONE, WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
                WTHelperProvDataFromStateData, WinVerifyTrust,
            },
        },
    },
    core::{HSTRING, PCWSTR},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
    GetDriveTypeW, GetFileInformationByHandleEx,
};

#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    path: PathBuf,
    volume: u64,
    id: [u8; 16],
    bytes: u64,
    modified: u64,
}

pub(crate) struct Lease {
    pub path: PathBuf,
    handles: Vec<File>,
}

impl Lease {
    pub(super) fn identity(&self) -> Option<Identity> {
        let image = self.handles.last()?;
        let metadata = image.metadata().ok()?;
        let mut info = FILE_ID_INFO::default();
        // SAFETY: The open image outlives this synchronous call and the output
        // buffer matches the FileIdInfo layout.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                image.as_raw_handle(),
                FileIdInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        };
        (ok != 0 && info.FileId.Identifier != [0; 16]).then(|| Identity {
            path: self.path.clone(),
            volume: info.VolumeSerialNumber,
            id: info.FileId.Identifier,
            bytes: metadata.len(),
            modified: metadata.last_write_time(),
        })
    }
}

fn candidates(client: Client, custom: &str) -> Vec<PathBuf> {
    if !custom.is_empty() {
        return vec![PathBuf::from(custom)];
    }
    let mut paths = Vec::new();
    let exe = format!("{}.exe", client.id());
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let home = env::var_os("USERPROFILE").map(PathBuf::from);
    let programs = env::var_os("ProgramFiles").map(PathBuf::from);
    let bin = home.as_ref().map(|root| root.join(r".local\bin"));
    if client == Client::Claude {
        paths.extend(bin.clone());
    }
    for root in [local.as_ref().map(|p| p.join("Programs")), programs.clone()]
        .into_iter()
        .flatten()
    {
        let dirs = match client {
            Client::Claude => [r"Anthropic\Claude Code", "Claude Code"],
            Client::Codex => [r"OpenAI\Codex\bin", "Codex"],
        };
        paths.extend(dirs.map(|dir| root.join(dir)));
    }
    if client == Client::Codex {
        paths.extend(home.map(|root| root.join(r".codex\packages\standalone\current\bin")));
        paths.extend(bin);
    }
    paths.extend(local.map(|root| root.join(r"Microsoft\WinGet\Links")));
    paths.extend(programs.map(|root| root.join(r"WinGet\Links")));
    paths.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    paths.into_iter().map(|root| root.join(&exe)).collect()
}

pub(super) fn verified(client: Client, custom: &str) -> Option<Lease> {
    let publisher = match client {
        Client::Codex => "OpenAI OpCo, LLC",
        Client::Claude => "Anthropic, PBC",
    };
    candidates(client, custom)
        .into_iter()
        .find_map(|path| pinned(&path, publisher))
}

pub(crate) fn pinned(path: &Path, publisher: &str) -> Option<Lease> {
    let lease = pin(path, Kind::Image, 8)?;
    let image = lease.handles.last()?;
    signed(&lease.path, image, publisher).then_some(lease)
}

pub(super) fn pin_folder(path: &Path) -> Option<Vec<File>> {
    Some(pin(path, Kind::Directory, 0)?.handles)
}

pub(crate) fn snapshot(path: &Path) -> Option<Vec<u8>> {
    let lease = pin(path, Kind::Catalog, 0)?;
    let file = lease.handles.last()?;
    let len = file.metadata().ok()?.len();
    if !(1..=4_194_304).contains(&len) {
        return None;
    }
    let mut data = Vec::with_capacity(len as usize);
    file.take(len).read_to_end(&mut data).ok()?;
    (data.len() == len as usize).then_some(data)
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Directory,
    Catalog,
    Image,
}

pub(super) fn valid_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && &b[1..3] == b":\\"
        && path.encode_utf16().count() <= 32767
        && path[3..].split('\\').all(|part| {
            !part.is_empty()
                && !part.ends_with([' ', '.'])
                && !part.contains(['<', '>', ':', '"', '/', '|', '?', '*'])
                && !part.chars().any(char::is_control)
                && !matches!(
                    part.split('.')
                        .next()
                        .unwrap()
                        .trim_end()
                        .to_ascii_uppercase()
                        .as_str(),
                    "CON"
                        | "PRN"
                        | "AUX"
                        | "NUL"
                        | "CONIN$"
                        | "CONOUT$"
                        | "COM1"
                        | "COM2"
                        | "COM3"
                        | "COM4"
                        | "COM5"
                        | "COM6"
                        | "COM7"
                        | "COM8"
                        | "COM9"
                        | "LPT1"
                        | "LPT2"
                        | "LPT3"
                        | "LPT4"
                        | "LPT5"
                        | "LPT6"
                        | "LPT7"
                        | "LPT8"
                        | "LPT9"
                )
        })
}

fn pin(path: &Path, kind: Kind, hops: usize) -> Option<Lease> {
    let name = path.to_str()?;
    if !valid_path(name) || (kind == Kind::Image && !path.extension()?.eq_ignore_ascii_case("exe"))
    {
        return None;
    }
    let root = HSTRING::from(&name[..3]);
    // SAFETY: The drive root is an absolute NUL-terminated UTF-16 string.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != 3 {
        return None;
    }
    let mut current = PathBuf::from(&name[..3]);
    let mut handles = Vec::new();
    for part in name[3..].split('\\') {
        current.push(part);
        let file = current == path && kind != Kind::Directory;
        let mut options = OpenOptions::new();
        if file {
            options
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        } else {
            options
                .access_mode(FILE_LIST_DIRECTORY)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        }
        let handle = options.open(&current).ok()?;
        let meta = handle.metadata().ok()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            if hops == 0 {
                return None;
            }
            // read_link accepts file symlinks and junctions. Start over with
            // the target, revalidating all of its ancestors before using it.
            let link = fs::read_link(&current).ok()?;
            let mut target = if link.is_absolute() {
                let link = link.to_str()?;
                PathBuf::from(link.strip_prefix(r"\\?\").unwrap_or(link))
            } else {
                if link.has_root() || link.to_str()?.contains(':') {
                    return None;
                }
                std::path::absolute(current.parent()?.join(link)).ok()?
            };
            if current != path {
                target.push(path.strip_prefix(&current).ok()?);
            }
            return pin(&target, kind, hops - 1);
        }
        if meta.is_dir() == file {
            return None;
        }
        handles.push(handle);
    }
    Some(Lease {
        path: current,
        handles,
    })
}

pub(crate) fn signed(path: &Path, image: &File, publisher: &str) -> bool {
    let path = HSTRING::from(path.as_os_str());
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        hFile: HANDLE(image.as_raw_handle()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &raw mut file,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let no_ui = HWND(-1isize as *mut _);
    // SAFETY: The open file, path and trust structures live through VERIFY and
    // CLOSE. Windows owns the provider's pointers until the matching CLOSE.
    unsafe {
        let status = WinVerifyTrust(no_ui, &raw mut action, (&raw mut data).cast());
        let accepted = status == 0
            && !data.hWVTStateData.is_invalid()
            && signer(data.hWVTStateData, publisher).is_some();
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(no_ui, &raw mut action, (&raw mut data).cast());
        accepted
    }
}

// Check exactly one CN on the leaf of the verified chain. Looking up the first
// display name alone would accept ambiguous subjects and fallback attributes.
unsafe fn signer(state: HANDLE, publisher: &str) -> Option<()> {
    // SAFETY: Caller keeps the verified provider open. Each chain pointer is
    // checked before use, and CryptoAPI writes decoded RDNs to aligned storage
    // whose lifetime covers all field and string accesses.
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        provider.as_ref()?;
        let primary = WTHelperGetProvSignerFromChain(provider, 0, false, 0);
        primary.as_ref()?;
        let leaf = WTHelperGetProvCertFromChain(primary, 0).as_ref()?;
        if leaf.fSelfSigned.as_bool() || leaf.fTestCert.as_bool() {
            return None;
        }
        let subject = &leaf.pCert.as_ref()?.pCertInfo.as_ref()?.Subject;
        if subject.pbData.is_null() || subject.cbData == 0 {
            return None;
        }
        let encoded = std::slice::from_raw_parts(subject.pbData, subject.cbData as usize);
        subject_matches(encoded, publisher)
    }
}

fn subject_matches(encoded: &[u8], publisher: &str) -> Option<()> {
    // SAFETY: A successful CryptoAPI decode initializes the aligned buffer
    // and its RDN pointers. They are only used during the buffer's lifetime.
    unsafe {
        let mut buffer = [0usize; 1024];
        let mut size = size_of_val(&buffer) as u32;
        CryptDecodeObjectEx(
            X509_ASN_ENCODING,
            X509_NAME,
            encoded,
            0,
            None,
            Some(buffer.as_mut_ptr().cast()),
            &mut size,
        )
        .ok()?;
        let name = &*buffer.as_ptr().cast::<CERT_NAME_INFO>();
        if name.rgRDN.is_null() {
            return None;
        }
        let mut matched = false;
        for rdn in std::slice::from_raw_parts(name.rgRDN, name.cRDN as usize) {
            if rdn.cRDNAttr != 1 {
                return None;
            }
            let attr = rdn.rgRDNAttr.as_ref()?;
            if attr.pszObjId.is_null() {
                return None;
            }
            if attr.pszObjId.as_bytes() == szOID_COMMON_NAME.as_bytes() {
                let mut cn = [0u16; 128];
                let n = CertRDNValueToStrW(attr.dwValueType, &attr.Value, Some(&mut cn)) as usize;
                if matched
                    || n <= 1
                    || n >= cn.len()
                    || !cn[..n - 1].iter().copied().eq(publisher.encode_utf16())
                {
                    return None;
                }
                matched = true;
            }
        }
        matched.then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_exactly_one_matching_signer_common_name() {
        let issuer = "OpenAI OpCo, LLC";
        let n = issuer.len() as u8;
        // Synthetic X.509 Name with a UTF8String common name, OID 2.5.4.3.
        let mut rdn = vec![0x31, n + 9, 0x30, n + 7, 0x06, 3, 0x55, 4, 3, 0x0c, n];
        rdn.extend(issuer.as_bytes());
        let mut subject = vec![0x30, rdn.len() as u8];
        subject.extend(&rdn);
        assert!(subject_matches(&subject, issuer).is_some());
        assert!(subject_matches(&subject, "Anthropic, PBC").is_none());
        subject[1] *= 2;
        subject.extend(&rdn);
        assert!(subject_matches(&subject, issuer).is_none());
    }
    #[test]
    fn only_unambiguous_local_paths() {
        assert!(valid_path(r"C:\Program Files\Example\helper.exe"));
        for path in [
            r"\\host\share\tool.exe",
            r"\\?\C:\tool.exe",
            r"C:\Foo\..\tool.exe",
            r"C:tool.exe",
            r"C:\tool.exe:other",
            r"C:\NUL.exe",
            r"C:\bad.\tool.exe",
            r"C:/tool.exe",
        ] {
            assert!(!valid_path(path));
        }
        assert_eq!(
            candidates(Client::Claude, "relative"),
            vec![PathBuf::from("relative")]
        );
    }
}
