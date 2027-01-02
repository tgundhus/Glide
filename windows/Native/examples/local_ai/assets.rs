//! Pins for the optional Windows x64 local answer server and its two model shards.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufReader},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_SHARE_READ,
};

// Qwen/Qwen2.5-7B-Instruct-GGUF at bb5d59e06d9551d752d08b292a50eb208b07ab1f.
pub const MODEL: &str = "qwen2.5-7b-instruct-q4_k_m-00001-of-00002.gguf";
#[rustfmt::skip]
const SHARDS: &[(&str, &str)] = &[
    (MODEL, "dfce12e3862a5283ccfb88221b48480e58745165de856439950d0f22590580db"),
    ("qwen2.5-7b-instruct-q4_k_m-00002-of-00002.gguf", "539cf93f78e887edea1c04e2d7d8cdaca9d01dae9c9025bcb8accbe29df3d72a"),
];

#[rustfmt::skip]
const RUNTIME: &[(&str, &str)] = &[
    // llama-b11900-bin-win-cuda-13.4-x64.zip
    ("ggml-base.dll", "1c7ccf233919d77ab6d58ce8c34cb6d88e0e8ce4d57ad92c5e98af73ddd03c0f"),
    ("ggml-cpu-alderlake.dll", "8f189b354d1a9fced7ceaa4329da0aa6d77b63a1b6d2bab5db2010bf83ad0352"),
    ("ggml-cpu-cannonlake.dll", "0a9b8974b4c3b0f6fee142020481b07a6707ef1f5a72ae8b30e5f991e9af5c45"),
    ("ggml-cpu-cascadelake.dll", "7bbc8274b557e30ddd0106d26937120f784186241002a692c89b14bce50d930a"),
    ("ggml-cpu-cooperlake.dll", "847b8de5227b6badf91e4871220cadb0e80d42f939b4edaef128a315e5f139dc"),
    ("ggml-cpu-haswell.dll", "03dcc47e42f87df19172d0786a100ec570b857346cea1dc73cf09014154840de"),
    ("ggml-cpu-icelake.dll", "69b5a408c468336ea418f2d9b6e0b9b68f416bb4ce011fd1a3e21fd06055036e"),
    ("ggml-cpu-ivybridge.dll", "15aa6dc555f2bb57c916e1358dfef3c42be38a6eec9ef62256028e1972c48f9c"),
    ("ggml-cpu-piledriver.dll", "764924d62da2c432a7cd4d0c5275ff5a59543cb9fdfa875c6b48944a7cae7667"),
    ("ggml-cpu-sandybridge.dll", "303a5edef9a920a02776213e2a00d6e9ae145b519e16e612d6c9e10d53b51051"),
    ("ggml-cpu-sapphirerapids.dll", "270dd72a2436688b5cba4e5561de791d4c7d5f204bfa44b3e872c1834aacccf6"),
    ("ggml-cpu-skylakex.dll", "4d23f408665c97e38602e21e1be0137b6b9d6f35e869517815227dfa8b6b9d12"),
    ("ggml-cpu-sse42.dll", "cbdd9664818c43e899c2fda2a56ba3925b33f17bc3e86fc40c6e3b9260814a70"),
    ("ggml-cpu-x64.dll", "7d8365cd7637fdba47091ebc2eb799fb34bf1232d21206ee9b6c95788db964ee"),
    ("ggml-cpu-zen4.dll", "9c61527b7665150cd380cc0895e6a2a1ac8f6ffc9cc56a000427f299eaaf19a1"),
    ("ggml-cuda.dll", "0b45954af83f3542f5696a40579355e5e97e23de6e98a95b0b04309f3bd3685f"),
    ("ggml.dll", "054486d845c040b1957555f69a0acf2e0e9e3c09434e1717b22afa41ac77d7dd"),
    ("libomp.dll", "a12116ba72d1d6820407cf30be23da04ce79d6bb8a71a5ee71759c5a1faa6f1c"),
    ("llama-common.dll", "d338dc7346482885693bedfb194a1460050a486389fc16b95b6d6bf6ba1a3432"),
    ("llama-server-impl.dll", "85288251d65e9b0605075de1d4f33421342df826ac86c1ba8513899c46462658"),
    ("llama-server.exe", "f40ea5811fe422f4d7b15a1621eddfc258f962b61ba545c1f9fe80ef850de845"),
    ("llama.dll", "c413259a002cf5d8647d5ecadd611dba1651967beb12d67452e3dabbd8049c6a"),
    ("mtmd.dll", "1096c0a97ab16d60b7156b9bd7834c986648d3c05ed696495923e78a024fc8f6"),
    // nvidia_cublas-13.8.0.4-py3-none-win_amd64.whl
    ("cublas64_13.dll", "60bbba8868290311e9c1657b2193ddec667744eb555ff843f87acb7c039f9efa"),
    ("cublasLt64_13.dll", "cad63434448e7141629e240ea093ad596a7ef6a0f67b468ba9bc1df6e1eeee33"),
];

pub fn verify(root: &Path) -> Result<(), String> {
    verify_dir(&root.join("bin"), RUNTIME).map_err(|e| format!("Invalid server pack ({e})"))?;
    verify_dir(&root.join("model"), SHARDS).map_err(|e| format!("Invalid model pack ({e})"))
}

fn verify_dir(dir: &Path, pins: &[(&str, &str)]) -> io::Result<()> {
    if fs::symlink_metadata(dir)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("unexpected directory link"));
    }
    // The server discovers backends at runtime. Allow only the exact pinned set.
    for entry in fs::read_dir(dir)? {
        let file = entry?.file_name();
        if !pins.iter().any(|&(name, _)| file == name) {
            return Err(io::Error::other("unexpected entry"));
        }
    }
    for &(name, expected) in pins {
        let file = fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN)
            .open(dir.join(name))
            .map_err(|e| io::Error::new(e.kind(), format!("{name} ({e})")))?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(format!("expected regular file {name}")));
        }
        let mut digest = Sha256::new();
        io::copy(
            &mut BufReader::with_capacity(1024 * 1024, file),
            &mut digest,
        )?;
        if format!("{:x}", digest.finalize()) != expected {
            return Err(io::Error::other(format!("SHA-256 mismatch for {name}")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_complete_unmodified_packs() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("glide-assets-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let file = dir.join("model.gguf");
        let pins = &[(
            "model.gguf",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )];
        assert!(verify_dir(&dir, pins).is_err());
        fs::write(&file, b"abc")?;
        verify_dir(&dir, pins)?;
        for name in ["ggml-extra.dll", "unknown.exe"] {
            let extra = dir.join(name);
            fs::write(&extra, b"abc")?;
            assert!(verify_dir(&dir, pins).is_err());
            fs::remove_file(extra)?;
        }
        fs::write(&file, b"abd")?;
        assert!(verify_dir(&dir, pins).is_err());
        fs::remove_file(file)?;
        fs::remove_dir(dir)
    }
}
