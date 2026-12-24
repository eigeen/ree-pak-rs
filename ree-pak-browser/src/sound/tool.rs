//! Download into an isolated directory and publish only a runnable CLI and its libraries.
use super::*;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    sync::atomic::Ordering::Relaxed,
    time::Duration,
};
const EXE: &str = if cfg!(windows) {
    "vgmstream-cli.exe"
} else {
    "vgmstream-cli"
};
pub fn executable(root: &Path) -> PathBuf {
    root.join("vgmstream").join(EXE)
}
pub(super) fn run(cmd: &mut Command, p: &ExportProgress) -> io::Result<std::process::ExitStatus> {
    check(p)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.stderr(Stdio::null()).stdin(Stdio::null()).spawn()?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if !p.is_cancelled() => thread::sleep(Duration::from_millis(25)),
            result => {
                let _ = child.kill();
                child.wait()?;
                result?;
                return Err(io::Error::other("Cancelled"));
            }
        }
    }
}
pub(super) fn decode(cli: &Path, wem: &Path, dir: &Path, p: &ExportProgress) -> io::Result<NamedTempFile> {
    let mut wav = tempfile::Builder::new().suffix(".wav").tempfile_in(dir)?;
    let status = run(
        Command::new(cli)
            .stdout(Stdio::null())
            .current_dir(cli.parent().unwrap_or(dir))
            .args(["-i", "-o"])
            .arg(wav.path())
            .arg(wem),
        p,
    )?;
    if !status.success() {
        return Err(io::Error::other(format!("vgmstream-cli: {status}")));
    }
    let mut header = [0; 12];
    wav.read_exact(&mut header)?;
    if &header[8..] != b"WAVE" {
        return Err(io::Error::other("Expected WAV output"));
    }
    Ok(wav)
}
async fn release(client: &reqwest::Client) -> io::Result<String> {
    let response = client
        .get("https://api.github.com/repos/vgmstream/vgmstream/releases/latest")
        .send()
        .await
        .map_err(io::Error::other)?
        .error_for_status()
        .map_err(io::Error::other)?;
    let data: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.map_err(io::Error::other)?).map_err(io::Error::other)?;
    data["tag_name"]
        .as_str()
        .filter(|s| s.starts_with('r') && s.len() > 1 && s[1..].bytes().all(|c| c.is_ascii_digit()))
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("Missing release tag"))
}
pub async fn install(root: &Path, p: &ExportProgress) -> io::Result<()> {
    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "vgmstream-win64.zip",
        ("macos", _) => "vgmstream-mac-cli.zip",
        ("linux", _) => "vgmstream-linux-cli.zip",
        _ => return Err(io::Error::other("No vgmstream archive for this platform")),
    };
    let client = reqwest::Client::builder()
        .user_agent("REE-Pak-Tool")
        .connect_timeout(Duration::from_secs(8))
        .read_timeout(Duration::from_secs(20))
        .build()
        .map_err(io::Error::other)?;
    fs::create_dir_all(root)?;
    let mut zip = tempfile::tempfile_in(root)?;
    let download = async {
        const FALLBACK: &str = "r2083";
        let mut tag = release(&client).await.unwrap_or_else(|_| FALLBACK.into());
        let fetch = |tag: &str| {
            client
                .get(format!(
                    "https://github.com/vgmstream/vgmstream/releases/download/{tag}/{asset}"
                ))
                .send()
        };
        let mut response = fetch(&tag).await.map_err(io::Error::other)?;
        if response.status() == reqwest::StatusCode::NOT_FOUND && tag != FALLBACK {
            tag = FALLBACK.into();
            response = fetch(&tag).await.map_err(io::Error::other)?;
        }
        let mut response = response.error_for_status().map_err(io::Error::other)?;
        p.bytes_total.store(response.content_length().unwrap_or(0), Relaxed);
        while let Some(bytes) = response.chunk().await.map_err(io::Error::other)? {
            check(p)?;
            zip.write_all(&bytes)?;
            p.bytes_done.fetch_add(bytes.len() as u64, Relaxed);
        }
        Ok::<_, io::Error>(tag)
    };
    let tag = tokio::select! {
        result=download=>result?,
        _=async {while !p.is_cancelled(){tokio::time::sleep(Duration::from_millis(50)).await}}=>return check(p)
    };
    unpack(root, zip, &tag, p)
}

pub fn install_local(root: &Path, file: &Path, p: &ExportProgress) -> io::Result<()> {
    fs::create_dir_all(root)?;
    unpack(root, File::open(file)?, "local", p)
}

fn unpack(root: &Path, zip: File, version: &str, p: &ExportProgress) -> io::Result<()> {
    let stage = tempfile::tempdir_in(root)?;
    let mut archive = zip::ZipArchive::new(zip)?;
    for i in 0..archive.len() {
        check(p)?;
        let mut item = archive.by_index(i)?;
        if item.is_dir() {
            continue;
        }
        let Some(path) = item.enclosed_name() else {
            return Err(io::Error::other("Invalid tool archive path"));
        };
        let Some(name) = path.file_name() else { continue };
        if name != EXE && !matches!(path.extension().and_then(|s| s.to_str()), Some("dll" | "so" | "dylib")) {
            continue;
        }
        let dest = stage.path().join(name);
        io::copy(&mut item, &mut File::create_new(&dest)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
        }
    }
    // r2168 returns 1 even with a valid -V response. Validate the advertised format.
    let mut info = tempfile::tempfile_in(root)?;
    let status = run(
        Command::new(stage.path().join(EXE))
            .stdout(info.try_clone()?)
            .current_dir(stage.path())
            .arg("-V"),
        p,
    )?;
    info.rewind()?;
    let manifest: serde_json::Value = serde_json::from_reader(info).map_err(io::Error::other)?;
    if !matches!(status.code(), Some(0 | 1))
        || manifest["version"].as_str().is_none_or(str::is_empty)
        || !manifest["extensions"]["vgm"]
            .as_array()
            .is_some_and(|ext| ext.iter().any(|e| e == "wem"))
    {
        return Err(io::Error::other("Decoder does not advertise WEM support"));
    }
    check(p)?;
    fs::write(stage.path().join("version"), version)?;
    publish(root, stage.path())
}

pub(super) fn publish(root: &Path, stage: &Path) -> io::Result<()> {
    // Serialize the directory swap across application instances.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("vgmstream.lock"))?;
    lock.lock()?;
    let target = root.join("vgmstream");
    let backup = tempfile::tempdir_in(root)?;
    let old = backup.path().join("incomplete");
    if target.try_exists()? {
        fs::rename(&target, &old)?;
    }
    match fs::rename(stage, &target) {
        Ok(()) => Ok(()),
        Err(e) => {
            if old.exists() {
                if let Err(restore) = fs::rename(old, target) {
                    let path = backup.keep();
                    return Err(io::Error::other(format!("{restore} (backup: {})", path.display())));
                }
            }
            Err(e)
        }
    }
}
