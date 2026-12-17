use crate::config::state_dir;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn log(appid: u32, message: &str) {
    if let Err(error) = append(appid, message) {
        eprintln!("TileFerry: cannot write diagnostic log: {error}");
    }
}

fn append(appid: u32, message: &str) -> io::Result<()> {
    const LOG_SIZE: u64 = 32 * 1024;
    let dir = state_dir()?;
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("log.lock"))?;
    lock.lock()?;
    let path = dir.join("tileferry.log");
    if fs::metadata(&path).is_ok_and(|metadata| metadata.len() >= LOG_SIZE) {
        fs::rename(&path, dir.join("tileferry.log.1"))?;
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let message: String = message
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(512)
        .collect();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{timestamp} AppID {appid} {message}")
}

pub(crate) fn record_command(appid: u32, command: &std::process::Command) {
    let result = (|| {
        let dir = state_dir()?.join("last-launch");
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        let text =
            crate::runner::format_command(command, false).unwrap_or_else(|error| error.to_string());
        crate::config::atomic_write(&dir.join(appid.to_string()), text.as_bytes())
    })();
    if let Err(error) = result {
        log(appid, &format!("Cannot save last launch command: {error}"));
    }
}

pub fn last_command(appid: u32) -> io::Result<String> {
    match fs::read_to_string(state_dir()?.join("last-launch").join(appid.to_string())) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

const CAPTURE_LIMIT: u64 = 128 * 1024;

pub(crate) struct WrapperCapture {
    lock: fs::File,
    stdout: fs::File,
    stderr: fs::File,
}

pub(crate) fn prepare_wrapper_capture(
    appid: u32,
    command: &mut std::process::Command,
) -> io::Result<WrapperCapture> {
    let dir = state_dir()?.join("wrapper-output");
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(format!("{appid}.lock")))?;
    lock.try_lock()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let open = |stream: &str| -> io::Result<fs::File> {
        let path = dir.join(format!("{appid}.{stream}"));
        crate::config::atomic_write(&path, b"")?;
        OpenOptions::new().write(true).open(path)
    };
    let stdout = open("stdout")?;
    let stderr = open("stderr")?;
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    Ok(WrapperCapture {
        lock,
        stdout,
        stderr,
    })
}

impl WrapperCapture {
    pub(crate) fn start(self, child: &mut std::process::Child) -> Vec<std::thread::JoinHandle<()>> {
        let Self {
            lock,
            stdout,
            stderr,
        } = self;
        let lock = std::sync::Arc::new(lock);
        let mut threads = Vec::new();
        if let Some(stream) = child.stdout.take() {
            let lock = lock.clone();
            threads.push(std::thread::spawn(move || {
                let _lock = lock;
                capture_stream(stream, stdout, io::stdout());
            }));
        }
        if let Some(stream) = child.stderr.take() {
            threads.push(std::thread::spawn(move || {
                let _lock = lock;
                capture_stream(stream, stderr, io::stderr());
            }));
        }
        threads
    }
}

fn capture_stream(mut stream: impl io::Read, mut file: fs::File, mut forward: impl Write) {
    use std::io::{Seek, SeekFrom};
    let mut buffer = [0_u8; 8192];
    let mut size = 0_u64;
    let mut recording = true;
    loop {
        let count = match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if recording {
            if size + count as u64 > CAPTURE_LIMIT {
                recording = file
                    .set_len(0)
                    .and_then(|_| file.seek(SeekFrom::Start(0)))
                    .is_ok();
                size = 0;
            }
            if recording {
                recording = file.write_all(&buffer[..count]).is_ok();
                size += count as u64;
            }
        }
        let _ = forward.write_all(&buffer[..count]);
        let _ = forward.flush();
    }
}

pub fn wrapper_output(appid: u32) -> io::Result<String> {
    use std::io::Read;
    let dir = state_dir()?.join("wrapper-output");
    let mut output = String::new();
    for stream in ["stdout", "stderr"] {
        let file = match fs::File::open(dir.join(format!("{appid}.{stream}"))) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(CAPTURE_LIMIT).read_to_end(&mut bytes)?;
        output.push_str(&format!("--- {stream} (rolling capture) ---\n"));
        output.extend(
            String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t')),
        );
        output.push('\n');
    }
    Ok(output)
}

pub fn launch_log(appid: u32) -> io::Result<String> {
    let dir = state_dir()?;
    let mut entries = Vec::new();
    for name in ["tileferry.log.1", "tileferry.log"] {
        let raw = match fs::read_to_string(dir.join(name)) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let prefix = format!("AppID {appid} ");
        entries.extend(raw.lines().filter_map(|line| {
            let (_, entry) = line.split_once(' ')?;
            entry.starts_with(&prefix).then(|| line.to_owned())
        }));
    }
    Ok(entries.join("\n"))
}

pub fn environment_report() -> String {
    use std::process::Command;

    let mut lines = vec![format!("TileFerry {}", env!("CARGO_PKG_VERSION"))];
    for (name, path) in [
        ("Kernel", "/proc/sys/kernel/osrelease"),
        ("NVIDIA driver", "/sys/module/nvidia/version"),
    ] {
        if let Ok(value) = fs::read_to_string(path) {
            lines.push(format!("{name}: {}", value.trim()));
        }
    }
    if let Some(session) = crate::compositor::active() {
        lines.push(format!("Compositor IPC: {}", session.label()));
        match session.outputs() {
            Ok(outputs) => {
                let mut scales = outputs.iter().filter_map(|output| output.scale);
                if let Some(first) = scales.next()
                    && scales.any(|scale| (scale - first).abs() > 0.001)
                {
                    lines.push("Mixed output scaling detected".into());
                }
                lines.extend(outputs.iter().map(|output| output.description()));
            }
            Err(error) => lines.push(format!("Output enumeration unavailable: {error}")),
        }
        if let Ok(target) = session.focused_target()
            && let Some((width, height)) = target.size
        {
            lines.push(format!("Focused output: {width} × {height}"));
        }
    } else {
        lines.push("Compositor IPC: unavailable".into());
    }
    if let Ok(devices) = fs::read_dir("/sys/class/drm") {
        for entry in devices.flatten() {
            let name = entry.file_name();
            if !name
                .to_str()
                .and_then(|name| name.strip_prefix("card"))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
            {
                continue;
            }
            let device = entry.path().join("device");
            if let (Ok(vendor), Ok(id)) = (
                fs::read_to_string(device.join("vendor")),
                fs::read_to_string(device.join("device")),
            ) {
                let driver = fs::read_link(device.join("driver")).ok();
                let driver = driver
                    .as_deref()
                    .and_then(|path| path.file_name())
                    .and_then(|name| name.to_str())
                    .unwrap_or("unknown");
                lines.push(format!(
                    "GPU: {}:{} ({driver})",
                    vendor.trim().trim_start_matches("0x"),
                    id.trim().trim_start_matches("0x")
                ));
            }
        }
    }
    for name in [
        "steam",
        "gamescope",
        "timeout",
        "gamemoderun",
        "mangohud",
        "mangoapp",
        "wl-paste",
        "xclip",
    ] {
        lines.push(format!(
            "{name}: {}",
            if available(name) {
                "available"
            } else {
                "missing"
            }
        ));
    }
    if let Ok(output) = Command::new("timeout")
        .args(["--kill-after=1s", "3s", "gamescope", "--version"])
        .env("NO_COLOR", "1")
        .output()
        && output.status.success()
    {
        let version = [&output.stdout, &output.stderr]
            .into_iter()
            .find_map(|data| {
                let text = String::from_utf8_lossy(data);
                text.lines().find_map(|line| {
                    let version = line
                        .split_once("gamescope version ")
                        .map_or(line, |(_, version)| version)
                        .split_whitespace()
                        .next()?;
                    let base = version.split(['-', '+']).next()?;
                    let components = base.split('.').collect::<Vec<_>>();
                    (components.len() >= 3
                        && components.iter().all(|part| {
                            !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                        }))
                    .then(|| version.to_owned())
                })
            });
        if let Some(version) = version {
            lines.push(format!("Gamescope version: {version}"));
        }
    }
    lines.join("\n")
}

pub(crate) fn available(name: &str) -> bool {
    let executable = |path: &Path| {
        fs::metadata(path)
            .is_ok_and(|entry| entry.is_file() && entry.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        return executable(Path::new(name));
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(name))))
}
