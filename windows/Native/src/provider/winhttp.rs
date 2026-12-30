use super::{CHANGED, Gateway, INVALID, STOPPED, TIMEOUT, Target, UNAVAILABLE, wire};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    ffi::c_void,
    ptr::{null, null_mut, write_volatile},
};
use windows_sys::{
    Win32::{
        Foundation::{GetLastError, LocalFree},
        Networking::WinHttp::*,
        Security::Cryptography::*,
    },
    core::w,
};

const TOKEN: &str = "Enter the gateway token again in Settings.";

// This buffer alone holds the authorization header. Keep the token out of Strings,
// errors, request JSON and the local-model path.
struct Headers(Vec<u16>);

impl Drop for Headers {
    fn drop(&mut self) {
        for unit in &mut self.0 {
            // SAFETY: Each unit is uniquely borrowed and valid for a write.
            unsafe { write_volatile(unit, 0) };
        }
    }
}

impl Headers {
    fn new(gateway: Option<&Gateway>, visual: bool) -> Result<Self, &'static str> {
        let mut headers = Self(Vec::with_capacity(1536));
        headers.0.extend(
            "Content-Type: application/json\r\nAccept: text/event-stream, application/json\r\n"
                .encode_utf16(),
        );
        if visual {
            headers.0.extend("X-Clicky-Image: jpeg\r\n".encode_utf16());
        }
        if let Some(gateway) = gateway {
            if !gateway.provider.is_empty() {
                headers.0.extend("X-Clicky-Provider: ".encode_utf16());
                headers.0.extend(gateway.provider.encode_utf16());
                headers.0.extend("\r\n".encode_utf16());
            }
            headers.authorize(gateway)?;
        }
        Ok(headers)
    }

    fn authorize(&mut self, gateway: &Gateway) -> Result<(), &'static str> {
        let encrypted = STANDARD.decode(&gateway.encrypted).map_err(|_| TOKEN)?;
        // Matches Preferences.Protect: CurrentUser, exact UTF-8 endpoint as entropy.
        let blob = |data: &[u8]| CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr().cast_mut(),
        };
        let mut token = CRYPT_INTEGER_BLOB::default();
        // SAFETY: Both input slices outlive this call. DPAPI allocates the result via LocalAlloc.
        unsafe {
            if CryptUnprotectData(
                &blob(&encrypted),
                null_mut(),
                &blob(gateway.endpoint.as_bytes()),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut token,
            ) == 0
                || token.pbData.is_null()
            {
                return Err(TOKEN);
            }
            let bytes = std::slice::from_raw_parts_mut(token.pbData, token.cbData as usize);
            let valid =
                (32..=1024).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_graphic);
            if valid {
                self.0.extend("Authorization: Bearer ".encode_utf16());
                self.0.extend(bytes.iter().map(|b| u16::from(*b)));
                self.0.extend("\r\n".encode_utf16());
            }
            for byte in bytes {
                write_volatile(byte, 0);
            }
            LocalFree(token.pbData.cast());
            valid.then_some(()).ok_or(TOKEN)
        }
    }
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: Each non-null WinHTTP handle has a single owner, on the calling thread.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn check(ok: i32) -> Result<(), &'static str> {
    if ok != 0 {
        return Ok(());
    }
    // SAFETY: The failing synchronous WinHTTP call ran on this thread.
    Err(if unsafe { GetLastError() } == ERROR_WINHTTP_TIMEOUT {
        TIMEOUT
    } else {
        UNAVAILABLE
    })
}

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, &'static str> {
        check(i32::from(!raw.is_null()))?;
        Ok(Self(raw))
    }

    fn option(&self, option: u32, value: u32) -> Result<(), &'static str> {
        // SAFETY: The options used below take a DWORD copied during the call.
        unsafe {
            check(WinHttpSetOption(
                self.0,
                option,
                (&raw const value).cast(),
                size_of::<u32>() as u32,
            ))
        }
    }

    fn streaming(&self, visual: bool) -> Result<bool, String> {
        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        let mut content_type = [0u16; 128];
        // SAFETY: The request has received headers. Query sizes are in bytes and
        // match the initialized DWORD and UTF-16 output buffers respectively.
        unsafe {
            check(WinHttpQueryHeaders(
                self.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status).cast(),
                &mut size,
                null_mut(),
            ))?;
            if status != 200 {
                return Err(if visual {
                    format!(
                        "Image request failed (HTTP {status}). Check that the model accepts images."
                    )
                } else {
                    format!("The provider returned HTTP {status}.")
                });
            }
            size = size_of_val(&content_type) as u32;
            check(WinHttpQueryHeaders(
                self.0,
                WINHTTP_QUERY_CONTENT_TYPE,
                null(),
                content_type.as_mut_ptr().cast(),
                &mut size,
                null_mut(),
            ))?;
        }
        let mime = String::from_utf16_lossy(&content_type[..size as usize / 2]);
        match mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "text/event-stream" => Ok(true),
            "application/json" => Ok(false),
            _ => Err(INVALID.into()),
        }
    }
}

pub(super) fn post(
    target: Target,
    request: wire::Request,
    current: impl Fn() -> bool,
    stopped: impl Fn() -> bool,
) -> Result<String, String> {
    let host: Vec<u16> = target.host.encode_utf16().chain([0]).collect();
    let flags = if target.secure {
        WINHTTP_FLAG_SECURE
    } else {
        0
    };
    // SAFETY: All input strings are NUL-terminated and all handles are checked
    // before use. Parent handles stay alive until request teardown. No callbacks.
    let (_session, _connection, handle) = unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("Glide"),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            null(),
            null(),
            0,
        ))?;
        check(WinHttpSetTimeouts(session.0, 6000, 6000, 10000, 40000))?;
        let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), target.port, 0))?;
        let handle = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("POST"),
            w!("/v1/chat/completions"),
            null(),
            null(),
            null(),
            flags,
        ))?;
        (session, connection, handle)
    };
    handle.option(
        WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
    )?;
    handle.option(WINHTTP_OPTION_MAX_RESPONSE_HEADER_SIZE, 16384)?;
    let headers = Headers::new(target.gateway.as_ref(), request.visual)?;
    let authorize_send = || {
        if stopped() {
            return Err(STOPPED);
        }
        if !current() {
            return Err(CHANGED);
        }
        (!stopped()).then_some(()).ok_or(STOPPED)
    };
    authorize_send()?;
    // Connect before supplying any conversation bytes so a cancellation during
    // name lookup or TLS setup can't result in a late question being submitted.
    // SAFETY: WinHTTP copies the headers synchronously. Header and body lengths
    // are bounded by Headers::new and wire::encode.
    unsafe {
        check(WinHttpSendRequest(
            handle.0,
            headers.0.as_ptr(),
            headers.0.len() as u32,
            null(),
            0,
            request.body.len() as u32,
            0,
        ))?;
    }
    drop(headers);
    // Recheck the pinned window and sharing policy after DNS, connect and TLS.
    authorize_send()?;
    // SAFETY: Each synchronous call borrows exactly the specified body range.
    unsafe {
        let mut body = request.body.as_slice();
        while !body.is_empty() {
            if stopped() {
                return Err(STOPPED.into());
            }
            let mut written = 0;
            check(WinHttpWriteData(
                handle.0,
                body.as_ptr().cast(),
                body.len().min(65536) as u32,
                &mut written,
            ))?;
            if written == 0 {
                return Err(UNAVAILABLE.into());
            }
            body = &body[written as usize..];
        }
        check(WinHttpReceiveResponse(handle.0, null_mut()))?;
    }
    let streaming = handle.streaming(request.visual)?;
    let mut stream = wire::Stream::default();
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        if stopped() {
            return Err(STOPPED.into());
        }
        let mut read = 0;
        // A synchronous read can wait for more chunks to fill the buffer.
        // Request only the bytes WinHTTP already has when parsing events.
        // SAFETY: The request is synchronous and the buffer holds at least
        // the requested number of bytes for both response formats.
        unsafe {
            let mut available = buffer.len() as u32;
            if streaming {
                check(WinHttpQueryDataAvailable(handle.0, &mut available))?;
                if available == 0 {
                    return Err(INVALID.into());
                }
            }
            check(WinHttpReadData(
                handle.0,
                buffer.as_mut_ptr().cast(),
                available.min(buffer.len() as u32),
                &mut read,
            ))?;
        }
        if read == 0 {
            break;
        }
        let chunk = &buffer[..read as usize];
        if streaming {
            if stream.feed(chunk)? {
                return stream.finish().map_err(Into::into);
            }
        } else {
            if bytes.len() + chunk.len() > 65536 {
                return Err(INVALID.into());
            }
            bytes.extend_from_slice(chunk);
        }
    }
    if streaming {
        return Err(INVALID.into());
    }
    wire::json_answer(&bytes).map_err(Into::into)
}
