use super::{
    INVALID, Job, Pack, Pin, Progress, Result, VOSK,
    stage::{Folder, Stage},
    voice,
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};
use zip::ZipArchive;

// A Veya checkpoint has four ordinary ZIP entries with no archive comment.
// Bound the central directory before asking the ZIP reader to allocate entries
// from the untrusted offline archive. Its compression and timestamps may differ.
fn check_directory(file: &mut File, count: usize) -> Result<()> {
    let end = file.seek(SeekFrom::End(-22)).map_err(|_| INVALID)?;
    let mut record = [0u8; 22];
    file.read_exact(&mut record).map_err(|_| INVALID)?;
    let bytes = u32::from_le_bytes(record[12..16].try_into().unwrap());
    let start = u32::from_le_bytes(record[16..20].try_into().unwrap());
    if record[..8] != *b"PK\x05\x06\0\0\0\0"
        || record[8..10] != (count as u16).to_le_bytes()
        || record[10..12] != (count as u16).to_le_bytes()
        || record[20..] != [0, 0]
        || bytes > 16_384
        || u64::from(start) + u64::from(bytes) != end
    {
        return Err(INVALID.into());
    }
    file.rewind().map_err(|_| INVALID)?;
    Ok(())
}

pub(super) fn checkpoint(
    job: &mut Job<'_>,
    mut input: File,
    stage: &Stage,
    files: &[Pin],
) -> Result<()> {
    check_directory(&mut input, files.len())?;
    let mut zip = ZipArchive::new(input).map_err(|_| INVALID)?;
    if zip.len() != files.len() {
        return Err(INVALID.into());
    }
    for &(name, size, _) in files {
        let entry = zip.by_name(name).map_err(|_| INVALID)?;
        if !entry.is_file() || entry.size() != size || entry.name_raw() != name.as_bytes() {
            return Err(INVALID.into());
        }
    }
    let mut folder = stage.folder()?;
    let mut progress = Progress::new(
        "Installing Veya",
        files.iter().map(|(_, size, _)| size).sum(),
    );
    for &(name, size, hash) in files {
        job.check()?;
        // Only pinned destination names, never an archive-supplied path.
        let entry = zip.by_name(name).map_err(|_| INVALID)?;
        let written = job.copy(
            entry,
            folder.file(name)?,
            size,
            Some(hash),
            Some(&mut progress),
            INVALID,
        )?;
        if written != size {
            return Err(INVALID.into());
        }
    }
    Ok(())
}

fn runtime_name(pack: Pack, path: &str) -> Option<String> {
    match pack {
        Pack::Vosk => path
            .strip_prefix(VOSK)?
            .strip_prefix('/')
            .map(str::to_owned),
        Pack::ReplyVoices => path
            .strip_prefix("piper/")
            .filter(|p| *p == "espeak-ng.dll" || p.starts_with("espeak-ng-data/"))
            .map(str::to_owned),
        Pack::Meeting => {
            let name = path.strip_prefix("nemo-speech-0.3.1-windows-x86_64-cpu/")?;
            if let Some(binary) = name.strip_prefix("bin/") {
                return binary.rsplit('/').next().map(str::to_owned);
            }
            name.strip_prefix("share/licenses/")
                .map(|s| s.replace('/', "-"))
        }
        _ => None,
    }
}

// The archive was downloaded and SHA-256 checked through this same exclusive
// handle. A complete installed tree is checked again before it can be used.
pub(super) fn runtime(job: &mut Job<'_>, input: File, stage: &Stage, pack: Pack) -> Result<Folder> {
    let mut zip = ZipArchive::new(input).map_err(|_| INVALID)?;
    let mut folder = stage.folder()?;
    let mut remaining = match pack {
        Pack::Vosk => 80_000_000u64,
        Pack::ReplyVoices => 144_867_245,
        Pack::Meeting => 173_967_299,
        _ => return Err(INVALID.into()),
    };
    let mut seen = 0;
    for i in 0..zip.len() {
        job.check()?;
        let entry = zip.by_index(i).map_err(|_| INVALID)?;
        if entry.is_dir() {
            continue;
        }
        let path = entry.name().map_err(|_| INVALID)?;
        let Some(name) = runtime_name(pack, &path) else {
            continue;
        };
        let size = entry.size();
        if !entry.is_file() || size > remaining {
            return Err(INVALID.into());
        }
        remaining -= size;
        let digest = if pack == Pack::Vosk {
            voice::VOSK_FILES
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, hex)| *hex)
        } else {
            None
        };
        if digest.is_some() {
            seen += 1;
        }
        if job.copy(entry, folder.file(&name)?, size, digest, None, INVALID)? != size {
            return Err(INVALID.into());
        }
    }
    if pack == Pack::Vosk && seen != voice::VOSK_FILES.len() {
        return Err(INVALID.into());
    }
    Ok(folder)
}
