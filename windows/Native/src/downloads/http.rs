//! HTTPS only, for the fixed release assets in assets.rs. No account, cookies,
//! prompt, proxy, or provider settings are involved in a download.
use super::{Asset, INVALID, NETWORK, Result};
use std::{
    ffi::c_void,
    io::{self, Read},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{Foundation::GetLastError, Networking::WinHttp::*},
    core::w,
};

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: Each successful synchronous WinHTTP handle is owned once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

impl Handle {
    fn checked(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            Err(NETWORK.into())
        } else {
            Ok(Self(raw))
        }
    }

    fn set(&self, key: u32, value: u32) -> Result<()> {
        // SAFETY: Each selected option takes one DWORD, copied synchronously.
        if unsafe { WinHttpSetOption(self.0, key, (&raw const value).cast(), 4) } == 0 {
            return Err(NETWORK.into());
        }
        Ok(())
    }

    fn number(&self, key: u32) -> Result<Option<u32>> {
        let mut size = 4;
        let mut value = 0u32;
        // SAFETY: Query a DWORD into a four-byte output variable on a live request.
        unsafe {
            if WinHttpQueryHeaders(
                self.0,
                key | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut value).cast(),
                &mut size,
                null_mut(),
            ) != 0
            {
                Ok(Some(value))
            } else if GetLastError() == ERROR_WINHTTP_HEADER_NOT_FOUND {
                Ok(None)
            } else {
                Err(NETWORK.into())
            }
        }
    }
}

// Rust drops fields in declaration order, closing the request before its parents.
struct Response {
    request: Handle,
    _connection: Handle,
    _session: Handle,
}

impl Read for Response {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut count = 0u32;
        // SAFETY: WinHTTP borrows the output slice and length only during this call.
        let ok = unsafe {
            WinHttpReadData(
                self.request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len().min(u32::MAX as usize) as u32,
                &mut count,
            )
        };
        if ok == 0 {
            return Err(io::Error::other(NETWORK));
        }
        Ok(count as usize)
    }
}

fn open(domain: &str, path: &str, follow_https: bool) -> Result<Response> {
    let host: Vec<_> = domain.encode_utf16().chain([0]).collect();
    let resource: Vec<_> = format!("/{path}").encode_utf16().chain([0]).collect();
    // SAFETY: Inputs are fixed, NUL-terminated release strings. Handles are
    // checked on creation. No callbacks, authentication, or TLS overrides.
    unsafe {
        let session = Handle::checked(WinHttpOpen(
            w!("Glide"),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            null(),
            null(),
            0,
        ))?;
        if WinHttpSetTimeouts(session.0, 6000, 10000, 10000, 45000) == 0 {
            return Err(NETWORK.into());
        }
        let connection = Handle::checked(WinHttpConnect(session.0, host.as_ptr(), 443, 0))?;
        let request = Handle::checked(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            resource.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        request.set(
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES,
        )?;
        if !follow_https {
            request.set(
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
            )?;
        } else {
            request.set(
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
            )?;
            request.set(WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, 5)?;
        }
        Ok(Response {
            request,
            _connection: connection,
            _session: session,
        })
    }
}

pub(super) fn get(asset: &Asset) -> Result<impl Read> {
    let (domain, path) = asset
        .url
        .strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
        .ok_or(INVALID)?;
    let response = open(domain, path, asset.url != super::assets::VOSK.url)?;
    // SAFETY: Live synchronous request, no headers, authentication or body.
    unsafe {
        if WinHttpSendRequest(response.request.0, null(), 0, null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(response.request.0, null_mut()) == 0
        {
            return Err(NETWORK.into());
        }
    }
    if response.request.number(WINHTTP_QUERY_STATUS_CODE)? != Some(200) {
        return Err(NETWORK.into());
    }
    if let Some(length) = response.request.number(WINHTTP_QUERY_CONTENT_LENGTH)?
        && (length == 0
            || u64::from(length) > asset.size
            || (!asset.variable_size() && u64::from(length) != asset.size))
    {
        return Err(INVALID.into());
    }
    Ok(response)
}

#[test]
fn windows_accepts_both_download_policies_without_sending_a_request() {
    for redirects in [false, true] {
        let _request = open("127.0.0.1", "test", redirects).unwrap();
    }
}
