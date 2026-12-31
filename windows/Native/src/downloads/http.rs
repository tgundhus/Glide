//! HTTPS only, for the fixed release assets in assets.rs. No account, cookies,
//! prompt, proxy, or provider settings are involved in a download.
use super::{Asset, CANCELLED, INVALID, NETWORK, Result};
use std::{
    ffi::c_void,
    io::{self, Read},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use windows_sys::{
    Win32::{Foundation::GetLastError, Networking::WinHttp::*},
    core::w,
};

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: This worker owns each handle and closes it once.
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

// The worker owns the WinHTTP handles. A second reference keeps the channel
// and the native read buffer alive across cancellation until HANDLE_CLOSING.
// No callback borrows stack data, cancellation flags or staged files.
struct Pending {
    events: mpsc::Sender<(u32, u32)>,
    scratch: Mutex<Vec<u8>>,
}

unsafe extern "system" fn complete(
    _: *mut c_void,
    context: usize,
    status: u32,
    _: *mut c_void,
    bytes: u32,
) {
    let ptr = context as *const Pending;
    if ptr.is_null() {
        return;
    }
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        // SAFETY: This is WinHTTP's final notification for this request.
        // Release exactly the reference transferred by attach().
        unsafe { drop(Arc::from_raw(ptr)) };
    } else {
        // SAFETY: The request retains its reference until HANDLE_CLOSING.
        // Clone before notifying the worker, which may immediately close it.
        let events = unsafe { (*ptr).events.clone() };
        let _ = events.send((status, bytes));
    }
}

fn attach(request: &Handle, pending: &Arc<Pending>) -> Result<()> {
    let flags = WINHTTP_CALLBACK_FLAG_SENDREQUEST_COMPLETE
        | WINHTTP_CALLBACK_FLAG_HEADERS_AVAILABLE
        | WINHTTP_CALLBACK_FLAG_READ_COMPLETE
        | WINHTTP_CALLBACK_FLAG_REQUEST_ERROR
        | WINHTTP_CALLBACK_STATUS_HANDLE_CREATED
        | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING;
    // SAFETY: This fresh request has no previous or inherited callback. Its
    // callback ignores the default zero context until registration succeeds.
    if unsafe { WinHttpSetStatusCallback(request.0, Some(complete), flags, 0) }.is_some() {
        return Err(NETWORK.into());
    }
    let context = Arc::into_raw(Arc::clone(pending)) as usize;
    // SAFETY: The option copies this pointer-sized integer synchronously.
    // A nonzero context is needed for HANDLE_CLOSING even if Send fails.
    if unsafe {
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_CONTEXT_VALUE,
            (&raw const context).cast(),
            size_of::<usize>() as u32,
        )
    } == 0
    {
        // SAFETY: The failed option did not transfer the reference.
        unsafe { drop(Arc::from_raw(context as *const Pending)) };
        return Err(NETWORK.into());
    }
    Ok(())
}

// Rust drops fields in declaration order. Closing the asynchronous request
// cancels its outstanding operation before we release the parent handles.
struct Response<'a> {
    request: Handle,
    _connection: Handle,
    _session: Handle,
    pending: Arc<Pending>,
    events: mpsc::Receiver<(u32, u32)>,
    cancel: &'a AtomicBool,
    reading: bool,
}

impl Response<'_> {
    fn wait(&self, started: i32, expected: u32) -> Result<u32> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(CANCELLED.into());
            }
            if started == 0 {
                return Err(NETWORK.into());
            }
            match self.events.recv_timeout(Duration::from_millis(25)) {
                Ok((status, bytes)) if status == expected => return Ok(bytes),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => return Err(NETWORK.into()),
            }
        }
    }

    fn start(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        // SAFETY: The request keeps the same callback context for every
        // operation. There are no borrowed request headers or payloads.
        let sent = unsafe {
            WinHttpSendRequest(
                self.request.0,
                null(),
                0,
                null(),
                0,
                0,
                Arc::as_ptr(&self.pending) as usize,
            )
        };
        self.wait(sent, WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE)?;
        // SAFETY: The previous send completed. Reserved must be null.
        let received = unsafe { WinHttpReceiveResponse(self.request.0, null_mut()) };
        self.wait(received, WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE)?;
        Ok(())
    }
}

impl Read for Response<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // An aborted asynchronous read cannot be retried on the same handle.
        if self.reading || self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other(CANCELLED));
        }
        self.reading = true;
        let mut scratch = self
            .pending
            .scratch
            .lock()
            .map_err(|_| io::Error::other(NETWORK))?;
        let len = buffer.len().min(scratch.len());
        // SAFETY: The allocation is owned through HANDLE_CLOSING. This
        // thread cannot access it again until READ_COMPLETE. The byte-count
        // pointer must be null on an asynchronous WinHTTP request.
        let started = unsafe {
            WinHttpReadData(
                self.request.0,
                scratch.as_mut_ptr().cast(),
                len as u32,
                null_mut(),
            )
        };
        let n = self
            .wait(started, WINHTTP_CALLBACK_STATUS_READ_COMPLETE)
            .map_err(io::Error::other)? as usize;
        if n > len {
            return Err(io::Error::other(INVALID));
        }
        buffer[..n].copy_from_slice(&scratch[..n]);
        self.reading = false;
        Ok(n)
    }
}

enum Server<'a> {
    Https(&'a str),
    #[cfg(test)]
    Loopback(u16),
}

fn open<'a>(
    server: Server<'_>,
    path: &str,
    follow_https: bool,
    cancel: &'a AtomicBool,
) -> Result<Response<'a>> {
    let (domain, port, flags) = match server {
        Server::Https(domain) => (domain, 443, WINHTTP_FLAG_SECURE),
        #[cfg(test)]
        Server::Loopback(port) => ("127.0.0.1", port, 0),
    };
    let host: Vec<_> = domain.encode_utf16().chain([0]).collect();
    let resource: Vec<_> = format!("/{path}").encode_utf16().chain([0]).collect();
    // SAFETY: Inputs are fixed, NUL-terminated release strings. Handles are
    // checked on creation. No authentication or TLS overrides.
    unsafe {
        let session = Handle::checked(WinHttpOpen(
            w!("Glide"),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            null(),
            null(),
            WINHTTP_FLAG_ASYNC,
        ))?;
        if WinHttpSetTimeouts(session.0, 6000, 10000, 10000, 45000) == 0 {
            return Err(NETWORK.into());
        }
        let connection = Handle::checked(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
        let request = Handle::checked(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            resource.as_ptr(),
            null(),
            null(),
            null(),
            flags,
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
        let (tx, events) = mpsc::channel();
        let pending = Arc::new(Pending {
            events: tx,
            scratch: Mutex::new(vec![0; 128 * 1024]),
        });
        attach(&request, &pending)?;
        Ok(Response {
            pending,
            events,
            cancel,
            reading: false,
            request,
            _connection: connection,
            _session: session,
        })
    }
}

pub(super) fn get<'a>(asset: &Asset, cancel: &'a AtomicBool) -> Result<impl Read + use<'a>> {
    let (domain, path) = asset
        .url
        .strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
        .ok_or(INVALID)?;
    let response = open(
        Server::Https(domain),
        path,
        asset.url != super::assets::VOSK.url,
        cancel,
    )?;
    response.start()?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::{Job, stage};
    use std::{
        fs,
        io::Write,
        net::{Ipv4Addr, TcpListener},
        thread,
        time::Instant,
    };

    #[test]
    fn windows_accepts_both_download_policies_without_sending_a_request() {
        for redirects in [false, true] {
            let stop = AtomicBool::new(false);
            let _request = open(Server::Https("127.0.0.1"), "test", redirects, &stop).unwrap();
        }
    }

    enum Scenario {
        StallHeaders,
        StallBody,
        Complete,
    }

    // Use the real WinHTTP callbacks with no external connection or model.
    // Retain the server socket throughout cancellation, so EOF cannot unblock it.
    fn transfer(scenario: Scenario) {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        let port = server.local_addr().unwrap().port();
        let root = crate::downloads::tests::fixture();
        let path = root.join("example.bin");
        let stage = stage::Stage::new(&path, 3).unwrap();
        fs::write(&path, b"previous").unwrap();

        let stop = AtomicBool::new(false);
        let (sent, results) = mpsc::channel();
        let (log, pending) = mpsc::channel();
        let (read, reading) = mpsc::channel();
        let wait = Duration::from_secs(5);
        thread::scope(|scope| {
            let cancel = &stop;
            scope.spawn(move || {
                let run = || -> Result<()> {
                    let response = open(Server::Loopback(port), "fixture", false, cancel)?;
                    log.send(Arc::downgrade(&response.pending)).unwrap();
                    response.start()?;
                    let mut job = Job {
                        cancel,
                        progress: &mut |_, _| {},
                        deadline: Instant::now() + wait,
                    };
                    let file = stage::create(&stage.payload())?;
                    read.send(()).unwrap();
                    job.copy(
                        response,
                        file,
                        3,
                        Some("BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"),
                        None,
                        NETWORK,
                    )?;
                    job.check()?;
                    stage.publish_file()
                };
                sent.send(run()).unwrap();
            });

            let active = pending.recv_timeout(wait).unwrap();
            let deadline = Instant::now() + wait;
            let mut peer = loop {
                match server.accept() {
                    Ok((peer, addr)) => {
                        assert!(addr.ip().is_loopback());
                        break peer;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline);
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            peer.set_nonblocking(false).unwrap();
            peer.set_read_timeout(Some(wait)).unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let n = peer.read(&mut buf).unwrap();
                assert!(n > 0 && request.len() < 16_384);
                request.extend_from_slice(&buf[..n]);
            }
            if !matches!(scenario, Scenario::StallHeaders) {
                peer.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\na",
                )
                .unwrap();
                reading.recv_timeout(wait).unwrap();
            }
            if matches!(scenario, Scenario::Complete) {
                peer.write_all(b"bc").unwrap();
                results.recv_timeout(wait).unwrap().unwrap();
                assert_eq!(fs::read(&path).unwrap(), b"abc");
            } else {
                assert_eq!(
                    results.recv_timeout(Duration::from_millis(75)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                );
                stop.store(true, Ordering::Release);
                assert_eq!(
                    results
                        .recv_timeout(Duration::from_secs(1))
                        .unwrap()
                        .unwrap_err(),
                    CANCELLED
                );
                assert_eq!(fs::read(&path).unwrap(), b"previous");
            }
            drop(peer);
            let deadline = Instant::now() + wait;
            while active.upgrade().is_some() {
                assert!(
                    Instant::now() < deadline,
                    "request retained its buffer after close"
                );
                thread::sleep(Duration::from_millis(5));
            }
        });
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellation_interrupts_pending_headers_and_reads() {
        transfer(Scenario::StallHeaders);
        transfer(Scenario::StallBody);
    }

    #[test]
    fn a_complete_verified_download_can_still_publish() {
        transfer(Scenario::Complete);
    }
}
