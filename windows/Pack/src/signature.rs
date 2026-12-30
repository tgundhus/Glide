//! Offline Authenticode policy for first-party release binaries.
use crate::{Result, runtime, verify};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Cursor, Read, Seek, Write},
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Security::{
        Cryptography::{CERT_SHA256_HASH_PROP_ID, CertGetCertificateContextProperty},
        WinTrust::{
            WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
            WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
            WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
            WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
            WTHelperProvDataFromStateData, WinVerifyTrust,
        },
    },
};

pub(super) struct Publisher([u8; 32]);

impl Publisher {
    pub(super) fn parse(value: &str) -> Result<Self> {
        if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Expected a certificate SHA-256 fingerprint of 64 hex digits".into());
        }
        let mut pin = [0; 32];
        for (index, byte) in pin.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&value[2 * index..2 * index + 2], 16)?;
        }
        Ok(Self(pin))
    }

    pub(super) fn verify(&self, path: &Path, image: &File) -> Result<()> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut file = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: wide.as_ptr(),
            hFile: image.as_raw_handle(),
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
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
            ..Default::default()
        };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let no_ui = -1isize as *mut _;
        // SAFETY: The path, locked file and trust data outlive VERIFY and CLOSE.
        // Only inspect the provider's primary signer while its state is open.
        let (status, signer) = unsafe {
            let status = WinVerifyTrust(no_ui, &raw mut action, (&raw mut data).cast());
            let signer = if status == 0 && !data.hWVTStateData.is_null() {
                primary_certificate(data.hWVTStateData)
            } else {
                None
            };
            data.dwStateAction = WTD_STATEACTION_CLOSE;
            WinVerifyTrust(no_ui, &raw mut action, (&raw mut data).cast());
            (status, signer)
        };
        if status != 0 {
            return Err(format!(
                "Offline Authenticode check failed for {} (0x{status:08X})",
                path.display()
            )
            .into());
        }
        if signer != Some(self.0) {
            return Err(format!("Unexpected signing certificate for {}", path.display()).into());
        }
        Ok(())
    }

    pub(super) fn stage_helper(
        &self,
        built: &Path,
        signed: &Path,
        staged: &Path,
    ) -> Result<String> {
        let name = built
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Invalid helper name")?;
        let read = |mut file: File| -> Result<Vec<u8>> {
            let len = file.metadata()?.len();
            verify::check_size(name, len)?;
            file.rewind()?;
            let mut bytes = vec![0; len as usize];
            file.read_exact(&mut bytes)?;
            verify::native(Cursor::new(&bytes), name)?;
            Ok(bytes)
        };
        let current = read(runtime::read_locked(built)?)?;
        let image = runtime::read_locked(signed)?;
        self.verify(signed, &image)?;
        let bytes = read(image)?;
        if !same_helper(&current, &bytes) {
            return Err(
                format!("Signed {name} differs from the current build. Sign a fresh copy").into(),
            );
        }
        File::create_new(staged)?.write_all(&bytes)?;
        Ok(format!("{:X}", Sha256::digest(&bytes)))
    }
}

// SAFETY: The caller supplies a live state from a successful WinVerifyTrust.
unsafe fn primary_certificate(state: HANDLE) -> Option<[u8; 32]> {
    // SAFETY: All returned pointers remain owned by the provider until CLOSE.
    // Use signer zero, never the timestamp countersigner or another bundled cert.
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return None;
        }
        let leaf = WTHelperGetProvCertFromChain(signer, 0).as_ref()?;
        if leaf.pCert.is_null() || leaf.fSelfSigned != 0 || leaf.fTestCert != 0 {
            return None;
        }
        let mut digest = [0u8; 32];
        let mut size = digest.len() as u32;
        let ok = CertGetCertificateContextProperty(
            leaf.pCert,
            CERT_SHA256_HASH_PROP_ID,
            digest.as_mut_ptr().cast(),
            &raw mut size,
        );
        (ok != 0 && size == digest.len() as u32).then_some(digest)
    }
}

// Both images already passed the native x64 PE check. Signing may change the
// checksum, the certificate directory and the aligned certificate table at EOF.
fn same_helper(current: &[u8], signed: &[u8]) -> bool {
    let word = |bytes: &[u8], offset: usize| {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
    };
    if current.len() < 64 || signed.len() <= current.len() {
        return false;
    }
    let optional = word(current, 60) + 24;
    let checksum = optional + 64;
    let cert = optional + 112 + 4 * 8;
    if cert + 8 > current.len() || current[cert..cert + 8] != [0; 8] {
        return false;
    }
    let table = word(signed, cert);
    let size = word(signed, cert + 4);
    table == current.len().next_multiple_of(8)
        && size >= 8
        && table + size == signed.len()
        && signed[current.len()..table].iter().all(|&b| b == 0)
        && current[..checksum] == signed[..checksum]
        && current[checksum + 4..cert] == signed[checksum + 4..cert]
        && current[cert + 8..] == signed[cert + 8..current.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsigned_tool_cannot_pass_the_production_gate() {
        let exe = std::env::current_exe().unwrap();
        let file = runtime::read_locked(&exe).unwrap();
        let publisher = Publisher::parse(&"aB".repeat(32)).unwrap();
        assert_eq!(publisher.0, [0xab; 32]);
        assert!(publisher.verify(&exe, &file).is_err());
    }

    #[test]
    fn signing_preserves_the_current_helper_image() {
        let mut current = vec![0; 333];
        current[60] = 64;
        let mut signed = current.clone();
        signed.resize(352, 0);
        signed[88 + 64] = 42;
        signed[232..236].copy_from_slice(&336_u32.to_le_bytes());
        signed[236..240].copy_from_slice(&16_u32.to_le_bytes());
        signed[336] = 1;
        assert!(same_helper(&current, &signed));
        for offset in [0, 60, 151, 156, 231, 232, 236, 240, 332, 333] {
            signed[offset] ^= 1;
            assert!(!same_helper(&current, &signed));
            signed[offset] ^= 1;
        }
        signed.push(0);
        assert!(!same_helper(&current, &signed));
    }
}
