//! Device choice for this 7B Q4_K_M server only. Veya has its own CPU worker.
use std::{
    cmp::Reverse,
    ffi::OsString,
    os::windows::{ffi::OsStringExt, io::AsRawHandle, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    ptr::null_mut,
    thread,
};
use windows_sys::Win32::{
    Foundation::{MAX_PATH, WAIT_OBJECT_0},
    System::{
        SystemInformation::{GetSystemDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
    },
    UI::Shell::{CSIDL_PROGRAM_FILES, SHGetFolderPathW},
};

// Rounded up from ~4535 MiB with a 4096-token context and ~7.6 GiB CPU working set.
const MODEL_VRAM_MIB: u64 = 4608;
const CPU_RAM_MIB: u64 = 8192;

#[derive(Debug)]
pub struct Gpu {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub free_mib: u64,
}

#[derive(Debug)]
pub struct Plan {
    pub gpu: Option<Gpu>,
    pub threads: usize,
    pub cpu_fallback: bool,
}

pub fn detect(
    mode: &str,
    gpu_index: Option<u32>,
    reserve_mib: u32,
    threads: Option<usize>,
) -> Result<Plan, String> {
    let gpus = match mode {
        "auto" | "cuda" => query_gpus().unwrap_or_default(),
        _ => Vec::new(),
    };
    select(
        mode,
        gpu_index,
        reserve_mib,
        threads,
        thread::available_parallelism().map_or(1, usize::from),
        available_ram_mib(),
        gpus,
    )
}

fn select(
    mode: &str,
    gpu_index: Option<u32>,
    reserve_mib: u32,
    threads: Option<usize>,
    available_threads: usize,
    ram_mib: u64,
    gpus: Vec<Gpu>,
) -> Result<Plan, String> {
    if threads == Some(0) {
        return Err("Use at least one inference thread.".into());
    }
    let required = MODEL_VRAM_MIB + u64::from(reserve_mib);
    let gpu = match mode {
        "cpu" => None,
        "auto" | "cuda" => gpus
            .into_iter()
            .filter(|g| gpu_index.is_none_or(|index| g.index == index) && g.free_mib >= required)
            .max_by_key(|g| (g.free_mib, Reverse(g.index))),
        _ => return Err("Choose auto, cuda or cpu for the device.".into()),
    };
    if gpu.is_none() && mode == "cuda" {
        return Err(format!(
            "nvidia-smi could not verify an eligible NVIDIA GPU with {required} MiB free. Check the driver, GPU index and reserve."
        ));
    }
    if gpu.is_none() && ram_mib < CPU_RAM_MIB {
        return Err(format!(
            "No eligible GPU selected. CPU inference needs {CPU_RAM_MIB} MiB available RAM ({ram_mib} MiB available)."
        ));
    }
    Ok(Plan {
        cpu_fallback: mode == "auto" && gpu.is_some() && ram_mib >= CPU_RAM_MIB,
        threads: threads.unwrap_or(8).min(available_threads),
        gpu,
    })
}

fn available_ram_mib() -> u64 {
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: The writable structure has its required byte count initialized.
    if unsafe { GlobalMemoryStatusEx(&mut memory) } == 0 {
        return 0;
    }
    memory.ullAvailPhys / (1024 * 1024)
}

fn smi_path() -> Option<PathBuf> {
    // Resolve installed driver locations without searching PATH or the launch directory.
    let mut folder = [0_u16; MAX_PATH as usize];
    // SAFETY: The buffer has the specified capacity in UTF-16 units.
    let len = unsafe { GetSystemDirectoryW(folder.as_mut_ptr(), folder.len() as u32) } as usize;
    if len > 0 && len < folder.len() {
        let exe = PathBuf::from(OsString::from_wide(&folder[..len])).join("nvidia-smi.exe");
        if exe.is_file() {
            return Some(exe);
        }
    }
    // Older NVIDIA drivers install the utility under Program Files instead.
    // SAFETY: Both optional handles are null and folder holds MAX_PATH UTF-16 units.
    let hr = unsafe {
        SHGetFolderPathW(
            null_mut(),
            CSIDL_PROGRAM_FILES as i32,
            null_mut(),
            0,
            folder.as_mut_ptr(),
        )
    };
    if hr != 0 {
        return None;
    }
    let len = folder.iter().position(|&c| c == 0)?;
    let exe = PathBuf::from(OsString::from_wide(&folder[..len]))
        .join(r"NVIDIA Corporation\NVSMI\nvidia-smi.exe");
    (exe.is_absolute() && exe.is_file()).then_some(exe)
}

fn query_gpus() -> Option<Vec<Gpu>> {
    let mut child = Command::new(smi_path()?)
        .args([
            "--query-gpu=index,uuid,memory.free,name",
            "--format=csv,noheader,nounits",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // SAFETY: The owned process handle stays open throughout this bounded wait.
    if unsafe { WaitForSingleObject(child.as_raw_handle(), 3000) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        return None;
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let csv = String::from_utf8_lossy(&output.stdout);
    Some(csv.lines().filter_map(parse_gpu).collect())
}

fn parse_gpu(row: &str) -> Option<Gpu> {
    let mut fields = row.splitn(4, ',').map(str::trim);
    let index = fields.next()?.parse().ok()?;
    let uuid = fields.next()?;
    // CUDA_VISIBLE_DEVICES also accepts partial UUIDs. Only pass an exact device.
    let id = uuid.strip_prefix("GPU-")?;
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
    {
        return None;
    }
    let free_mib = fields.next()?.parse().ok()?;
    let name = fields.next()?.trim_matches('"');
    (!name.is_empty()).then(|| Gpu {
        index,
        uuid: uuid.to_owned(),
        name: name.to_owned(),
        free_mib,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(index: u32, free_mib: u64) -> Gpu {
        parse_gpu(&format!(
            "{index}, GPU-01234567-89ab-cdef-0123-{index:012x}, {free_mib}, NVIDIA Test"
        ))
        .unwrap()
    }

    #[test]
    fn inventory_skips_missing_memory_and_ambiguous_ids() {
        assert!(parse_gpu("0, GPU-123, 8000, Bad").is_none());
        assert!(parse_gpu("0, GPU-01234567-89ab-cdef-0123-000000000000, [N/A], Bad").is_none());
        let g = gpu(3, 6000);
        assert_eq!(g.uuid, "GPU-01234567-89ab-cdef-0123-000000000003");
        assert_eq!(g.name, "NVIDIA Test");
    }

    #[test]
    fn auto_respects_the_reserve_and_pinned_device() {
        let devices = || vec![gpu(2, 5631), gpu(1, 5632), gpu(0, 9000)];
        let auto = |index| select("auto", index, 1024, None, 16, 8192, devices()).unwrap();
        assert_eq!(auto(None).gpu.unwrap().index, 0);
        assert_eq!(auto(Some(1)).gpu.unwrap().index, 1);
        assert!(auto(Some(1)).cpu_fallback);
        assert!(auto(Some(2)).gpu.is_none());
        assert!(auto(Some(3)).gpu.is_none());
        assert!(select("auto", None, 1024, None, 2, 8191, vec![]).is_err());
        let low_ram = select("auto", None, 1024, None, 2, 8191, devices()).unwrap();
        assert!(!low_ram.cpu_fallback);
    }

    #[test]
    fn explicit_cuda_never_falls_back_or_overflows_the_reserve() {
        let cuda = |reserve, gpus| select("cuda", None, reserve, None, 8, 16384, gpus);
        assert!(cuda(1024, vec![]).is_err());
        assert!(cuda(u32::MAX, vec![gpu(0, 9000)]).is_err());
        assert!(!cuda(0, vec![gpu(0, 4608)]).unwrap().cpu_fallback);
    }

    #[test]
    fn cpu_ignores_gpu_and_limits_threads_to_this_machine() {
        let cpu = |threads| select("cpu", None, 1024, threads, 2, 8192, vec![gpu(0, 9000)]);
        assert!(cpu(None).unwrap().gpu.is_none());
        assert_eq!(cpu(None).unwrap().threads, 2);
        assert_eq!(cpu(Some(64)).unwrap().threads, 2);
        assert_eq!(cpu(Some(1)).unwrap().threads, 1);
        assert!(cpu(Some(0)).is_err());
        assert!(select("other", None, 0, None, 4, 16384, vec![]).is_err());
    }
}
