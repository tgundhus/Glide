use crate::{Publisher, RELEASE, Result, sha256, temporary_name, verify};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn archive(bundle: &Path, names: &[String], target: &Path) -> Result<()> {
    let out = BufWriter::new(File::create_new(target)?);
    let mut writer = ZipWriter::new(out);
    for name in names {
        let file = File::open(bundle.join(name))?;
        let size = file.metadata()?.len();
        let model = name.ends_with(".zip");
        let max = if model {
            965_000_000
        } else {
            128 * 1024 * 1024
        };
        if size == 0 || size > max {
            return Err(format!("Unexpected size for {name}").into());
        }
        let method = if model {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        writer.start_file(
            format!("Glide/{name}"),
            SimpleFileOptions::default().compression_method(method),
        )?;
        if io::copy(&mut file.take(size + 1), &mut writer)? != size {
            return Err(format!("{name} changed during export").into());
        }
    }
    writer.finish()?.flush()?;
    Ok(())
}

fn publish(
    bundle: &Path,
    names: &[String],
    tmp: &Path,
    output: &Path,
    with_installer: bool,
    publisher: Option<&Publisher>,
) -> Result<()> {
    let file = tmp.join(RELEASE);
    let checksum = format!("{RELEASE}.sha256");
    let sidecar = tmp.join(&checksum);
    archive(bundle, names, &file)?;
    let hash = sha256(&file)?;
    let mut digest = File::create_new(&sidecar)?;
    writeln!(digest, "{hash}  {RELEASE}")?;
    drop(digest);
    verify::release(&file, with_installer, true, publisher)?;

    // Publish the already verified bytes, refusing to replace an earlier release.
    let public_sidecar = output.join(checksum);
    fs::hard_link(sidecar, &public_sidecar)?;
    if let Err(err) = fs::hard_link(&file, output.join(RELEASE)) {
        fs::remove_file(public_sidecar)?;
        return Err(err.into());
    }
    println!("{hash}  {}", output.join(RELEASE).display());
    Ok(())
}

pub(super) fn package(
    bundle: &Path,
    output: &Path,
    with_installer: bool,
    publisher: Option<&Publisher>,
) -> Result<()> {
    let names = verify::layout(bundle)?;
    fs::create_dir_all(output)?;
    let output = output.canonicalize()?;
    if output.starts_with(bundle.canonicalize()?) {
        return Err("Choose a release directory outside the bundle".into());
    }
    if output.join(RELEASE).try_exists()?
        || output.join(format!("{RELEASE}.sha256")).try_exists()?
    {
        return Err("Choose a new output folder to keep the existing release intact".into());
    }
    let tmp = output.join(temporary_name());
    fs::create_dir(&tmp)?;
    let result = publish(bundle, &names, &tmp, &output, with_installer, publisher);
    // The only disposable files in the staging directory are these two.
    let _ = fs::remove_file(tmp.join(RELEASE));
    let _ = fs::remove_file(tmp.join(format!("{RELEASE}.sha256")));
    let _ = fs::remove_dir(tmp);
    result
}
