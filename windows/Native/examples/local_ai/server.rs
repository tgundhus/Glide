use crate::{
    assets::MODEL,
    hardware::{Gpu, Plan},
};
use serde_json::Value;
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    ptr::null,
    sync::mpsc,
    thread,
    time::Duration,
};
use windows_sys::Win32::System::{JobObjects::*, Threading::CREATE_NO_WINDOW};

pub const ALIAS: &str = "glide-qwen-7b";
pub const ADDRESS: &str = "127.0.0.1:18084";

pub struct Server {
    pub child: Child,
    _job: OwnedHandle,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn job() -> io::Result<OwnedHandle> {
    // SAFETY: Both null arguments request a private, non-inheritable job.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW returned a new owned handle.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The job and the correctly sized limits structure remain live.
    if unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

fn command(root: &Path, gpu: Option<&Gpu>, threads: usize) -> io::Result<Command> {
    let bin = root.join("bin");
    let system =
        env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot unavailable"))?;
    let mut cmd = Command::new(bin.join("llama-server.exe"));
    let count = threads.to_string();
    cmd.current_dir(&bin)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env_clear()
        .env("SystemRoot", &system)
        .env(
            "PATH",
            env::join_paths([bin, Path::new(&system).join("System32")])
                .map_err(io::Error::other)?,
        )
        .arg("--model")
        .arg(root.join("model").join(MODEL))
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            "18084",
            "--offline",
            "--alias",
            ALIAS,
            "--no-webui",
            "--no-slots",
            "--no-cache-prompt",
            "--cache-ram",
            "0",
            "--no-cache-idle-slots",
            "--cors-origins",
            "localhost",
            "--no-cors-credentials",
            "--verbosity",
            "4",
            "--parallel",
            "1",
            "--ctx-size",
            "4096",
            "--threads",
            &count,
            "--threads-batch",
            &count,
            "--temp",
            "0",
            "--seed",
            "42",
            "--n-predict",
            "256",
        ]);
    for key in [
        "TEMP",
        "TMP",
        "LOCALAPPDATA",
        "USERPROFILE",
        "WINDIR",
        "APPDATA",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    if let Some(gpu) = gpu {
        cmd.env("CUDA_VISIBLE_DEVICES", &gpu.uuid).args([
            "--device",
            "CUDA0",
            "--gpu-layers",
            "999",
        ]);
    } else {
        cmd.env("CUDA_VISIBLE_DEVICES", "-1").args([
            "--device",
            "none",
            "--gpu-layers",
            "0",
            "--no-op-offload",
            "--no-kv-offload",
        ]);
    }
    Ok(cmd)
}

// Read the pinned build's startup evidence from our own child. A healthy
// service already on the same port must never count as a successful launch.
fn ready(reader: &mut impl BufRead, cuda: bool) -> bool {
    let (mut layers, mut kv, mut compute) = (!cuda, false, false);
    let device = if cuda { "CUDA0" } else { "CPU" };
    for line in reader.lines().map_while(Result::ok) {
        if line.contains("offloaded ") && line.contains("layers to GPU") {
            layers = line.contains(if cuda {
                "offloaded 29/29 layers to GPU"
            } else {
                "offloaded 0/29 layers to GPU"
            });
        }
        kv |= line.contains(&format!("{device} KV buffer size"));
        compute |= line.contains(&format!("{device} compute buffer size"));
        if line.ends_with(&format!("listening on http://{ADDRESS}")) {
            return layers && kv && compute;
        }
    }
    false
}

fn get(path: &str) -> io::Result<Value> {
    let timeout = Duration::from_secs(2);
    let address: SocketAddr = ADDRESS.parse().unwrap();
    let mut conn = TcpStream::connect_timeout(&address, timeout)?;
    conn.set_read_timeout(Some(timeout))?;
    conn.set_write_timeout(Some(timeout))?;
    write!(
        conn,
        "GET {path} HTTP/1.1\r\nHost: {ADDRESS}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    conn.take(65536).read_to_string(&mut response)?;
    let body = response
        .strip_prefix("HTTP/1.1 200 ")
        .and_then(|r| r.split_once("\r\n\r\n"))
        .ok_or_else(|| io::Error::other("Server unavailable"))?
        .1;
    Ok(serde_json::from_str(body)?)
}

fn start(root: &Path, gpu: Option<&Gpu>, threads: usize) -> io::Result<Server> {
    drop(TcpListener::bind(ADDRESS).map_err(|_| io::Error::other(format!("{ADDRESS} is in use")))?);
    let handle = job()?;
    let mut server = Server {
        child: command(root, gpu, threads)?.spawn()?,
        _job: handle,
    };
    // SAFETY: Both handles are valid and owned by server. Only this model
    // process joins the job. Glide and Veya keep their normal lifetime.
    if unsafe {
        AssignProcessToJobObject(server._job.as_raw_handle(), server.child.as_raw_handle())
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut reader = BufReader::new(server.child.stderr.take().unwrap());
    let (tx, rx) = mpsc::channel();
    let cuda = gpu.is_some();
    thread::spawn(move || {
        let _ = tx.send(ready(&mut reader, cuda));
        // Do not store prompts or let the server block on a full log pipe.
        let _ = io::copy(&mut reader, &mut io::sink());
    });
    if rx.recv_timeout(Duration::from_secs(90)) != Ok(true)
        || get("/health")?["status"] != "ok"
        || !get("/v1/models")?["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|v| v["id"] == ALIAS))
        || server.child.try_wait()?.is_some()
    {
        return Err(io::Error::other(
            "Unable to verify model, device and local server. Check hardware settings and driver.",
        ));
    }
    Ok(server)
}

pub fn launch(root: &Path, plan: &mut Plan) -> io::Result<Server> {
    match start(root, plan.gpu.as_ref(), plan.threads) {
        Err(_) if plan.cpu_fallback => {
            plan.gpu = None;
            start(root, None, plan.threads)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_partial_offload_or_other_listeners() {
        let log = "offloaded 29/29 layers to GPU\nCUDA0 KV buffer size\nCUDA0 compute buffer size\nlistening on http://127.0.0.1:18084\n";
        assert!(ready(&mut log.as_bytes(), true));
        assert!(!ready(&mut log.as_bytes(), false));
        assert!(!ready(&mut log.replace("29/29", "28/29").as_bytes(), true));
        assert!(!ready(&mut log.replace("18084", "18085").as_bytes(), true));
        assert!(!ready(&mut log.replace("CUDA0", "CPU").as_bytes(), false));
        assert!(ready(
            &mut log
                .replace("CUDA0", "CPU")
                .split_once('\n')
                .unwrap()
                .1
                .as_bytes(),
            false
        ));
    }
}
