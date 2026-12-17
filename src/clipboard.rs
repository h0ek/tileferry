use crate::{diagnostics, runner::process_start_ticks};
use std::env;
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_TEXT: u64 = 1024 * 1024;
const POLL: Duration = Duration::from_millis(100);

struct PrivatePipe {
    directory: PathBuf,
    path: PathBuf,
}

impl PrivatePipe {
    fn create(runtime: &Path) -> io::Result<(Self, File)> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = runtime.join(format!(
            "tileferry-clipboard-{}-{stamp}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let pipe = Self {
            path: directory.join("ready"),
            directory,
        };
        let name = CString::new(pipe.path.as_os_str().as_bytes())?;
        if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let reader = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&pipe.path)?;
        Ok((pipe, reader))
    }
}

impl Drop for PrivatePipe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.directory);
    }
}

pub(crate) struct Prepared {
    pipe: PrivatePipe,
    reader: File,
    host_wayland: PathBuf,
    host_x11: Option<OsString>,
}

impl Prepared {
    pub fn new() -> io::Result<Self> {
        for name in ["wl-paste", "xclip", "timeout"] {
            if !diagnostics::available(name) {
                return Err(io::Error::other(format!("{name} is missing")));
            }
        }
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is unavailable"))?;
        let metadata = fs::metadata(&runtime)?;
        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(io::Error::other("XDG_RUNTIME_DIR is not private"));
        }
        let host_wayland = runtime.join(
            env::var_os("WAYLAND_DISPLAY")
                .filter(|value| !value.is_empty())
                .ok_or_else(|| io::Error::other("Host WAYLAND_DISPLAY is unavailable"))?,
        );
        if !fs::metadata(&host_wayland)?.file_type().is_socket() {
            return Err(io::Error::other("Host Wayland socket is unavailable"));
        }
        let (pipe, reader) = PrivatePipe::create(&runtime)?;
        Ok(Self {
            pipe,
            reader,
            host_wayland,
            host_x11: env::var_os("DISPLAY"),
        })
    }

    pub fn path(&self) -> &Path {
        &self.pipe.path
    }

    pub fn start(&self, appid: u32, pid: u32) -> io::Result<Session> {
        let identity = Identity::new(pid)?;
        let helper = Identity::new(std::process::id())?;
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let mut monitor = Monitor {
            reader: self.reader.try_clone()?,
            host_wayland: self.host_wayland.clone(),
            host_x11: self.host_x11.clone(),
        };
        let worker = thread::Builder::new()
            .name("tileferry-clipboard".into())
            .spawn(move || {
                if let Err(error) = monitor.watch(appid, identity, helper, &cancelled) {
                    diagnostics::log(
                        appid,
                        &format!("Clipboard synchronization unavailable: {error}"),
                    );
                }
            })?;
        Ok(Session {
            stop,
            worker: Some(worker),
        })
    }
}

struct Monitor {
    reader: File,
    host_wayland: PathBuf,
    host_x11: Option<OsString>,
}

impl Monitor {
    fn watch(
        &mut self,
        appid: u32,
        gamescope: Identity,
        helper: Identity,
        stop: &AtomicBool,
    ) -> io::Result<()> {
        let mut data = Vec::new();
        let display = loop {
            if stop.load(Ordering::Acquire) || !gamescope.alive() {
                diagnostics::log(
                    appid,
                    "Gamescope exited before confirming a clipboard display",
                );
                return Ok(());
            }
            let mut chunk = [0; 128];
            match self.reader.read(&mut chunk) {
                Ok(count) => {
                    data.extend_from_slice(&chunk[..count]);
                    if data.len() > 256 {
                        return Err(io::Error::other("Invalid Gamescope readiness notification"));
                    }
                    if data.contains(&b'\n') {
                        let display =
                            parse_ready(&data, self.host_x11.as_deref()).ok_or_else(|| {
                                io::Error::other(
                                    "Invalid or host X11 display in readiness notification",
                                )
                            })?;
                        break display;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            thread::sleep(POLL);
        };
        let target = Target::new(display, gamescope, helper)?;
        if !target.alive() || stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut watcher = Watcher::start(&self.host_wayland, &target)?;
        diagnostics::log(
            appid,
            "Clipboard synchronization started (host text to Gamescope)",
        );
        while !stop.load(Ordering::Acquire)
            && target.alive()
            && process_start_ticks(watcher.child.id()).is_some()
        {
            thread::sleep(POLL);
        }
        if !stop.load(Ordering::Acquire) && target.alive() {
            diagnostics::log(
                appid,
                "Clipboard watcher stopped; check wl-paste and compositor data-control support",
            );
        }
        watcher.stop();
        diagnostics::log(appid, "Clipboard synchronization stopped");
        Ok(())
    }
}

pub(crate) struct Session {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Copy)]
struct Identity {
    pid: u32,
    ticks: u64,
}

impl Identity {
    fn new(pid: u32) -> io::Result<Self> {
        let ticks = process_start_ticks(pid)
            .ok_or_else(|| io::Error::other("Launch process is no longer available"))?;
        Ok(Self { pid, ticks })
    }

    fn alive(self) -> bool {
        process_start_ticks(self.pid) == Some(self.ticks)
    }
}

fn display_number(value: &str) -> Option<u32> {
    let value = value.strip_prefix("unix/").unwrap_or(value);
    let value = value.strip_prefix(':')?;
    let (number, screen) = value.split_once('.').unwrap_or((value, "0"));
    if number.is_empty()
        || !number.bytes().all(|byte| byte.is_ascii_digit())
        || screen.is_empty()
        || !screen.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    number.parse().ok()
}

fn parse_ready(data: &[u8], host: Option<&OsStr>) -> Option<String> {
    let message = std::str::from_utf8(data).ok()?.strip_suffix('\n')?;
    let mut fields = message.split_ascii_whitespace();
    let display = fields.next()?;
    let wayland = fields.next()?;
    if fields.next().is_some() || wayland.contains('/') {
        return None;
    }
    let number = display_number(display)?;
    if display != format!(":{number}")
        || host.and_then(OsStr::to_str).and_then(display_number) == Some(number)
    {
        return None;
    }
    Some(display.to_owned())
}

struct Target {
    display: String,
    gamescope: Identity,
    helper: Identity,
    device: u64,
    inode: u64,
}

impl Target {
    fn new(display: String, gamescope: Identity, helper: Identity) -> io::Result<Self> {
        let metadata = Self::socket(&display)
            .ok_or_else(|| io::Error::other("Gamescope Xwayland socket unavailable"))?;
        Ok(Self {
            display,
            gamescope,
            helper,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn socket(display: &str) -> Option<fs::Metadata> {
        let number = display_number(display)?;
        if display != format!(":{number}") {
            return None;
        }
        let metadata = fs::symlink_metadata(format!("/tmp/.X11-unix/X{number}")).ok()?;
        metadata.file_type().is_socket().then_some(metadata)
    }

    fn alive(&self) -> bool {
        self.gamescope.alive()
            && self.helper.alive()
            && Self::socket(&self.display).is_some_and(|metadata| {
                metadata.dev() == self.device && metadata.ino() == self.inode
            })
    }

    fn arguments(&self) -> [String; 7] {
        [
            self.display.clone(),
            self.gamescope.pid.to_string(),
            self.gamescope.ticks.to_string(),
            self.helper.pid.to_string(),
            self.helper.ticks.to_string(),
            self.device.to_string(),
            self.inode.to_string(),
        ]
    }

    fn from_arguments(args: &[OsString]) -> Option<Self> {
        let [display, pid, ticks, helper_pid, helper_ticks, device, inode] = args else {
            return None;
        };
        let display = display.to_str()?.to_owned();
        if display != format!(":{}", display_number(&display)?) {
            return None;
        }
        Some(Self {
            display,
            gamescope: Identity {
                pid: pid.to_str()?.parse().ok()?,
                ticks: ticks.to_str()?.parse().ok()?,
            },
            helper: Identity {
                pid: helper_pid.to_str()?.parse().ok()?,
                ticks: helper_ticks.to_str()?.parse().ok()?,
            },
            device: device.to_str()?.parse().ok()?,
            inode: inode.to_str()?.parse().ok()?,
        })
    }
}

struct Watcher {
    child: Child,
    stopped: bool,
}

impl Watcher {
    fn start(host_wayland: &Path, target: &Target) -> io::Result<Self> {
        let mut command = Command::new("wl-paste");
        command
            .args([
                "--type",
                "text",
                "--watch",
                "timeout",
                "--foreground",
                "--kill-after=1s",
                "5s",
            ])
            .arg(env::current_exe()?)
            .arg("--clipboard-event")
            .args(target.arguments())
            .env("WAYLAND_DISPLAY", host_wayland)
            .env("DISPLAY", &target.display)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("WAYLAND_DEBUG")
            .env_remove("CLIPBOARD_STATE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let parent = std::process::id() as libc::pid_t;
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                let limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self {
            child: command.spawn()?,
            stopped: false,
        })
    }

    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn text_state(state: Option<&OsStr>) -> bool {
    state.is_none_or(|value| value == "data")
}

fn read_text(reader: impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader.take(MAX_TEXT + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= MAX_TEXT
        && std::str::from_utf8(&bytes).is_ok()
        && !bytes.contains(&0))
    .then_some(bytes))
}

fn xclip(target: &Target, mode: &str) -> Command {
    let mut command = Command::new("timeout");
    command
        .args([
            "--foreground",
            "--kill-after=1s",
            "1s",
            "xclip",
            "-selection",
            "clipboard",
            mode,
        ])
        .env("DISPLAY", &target.display)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn nested_text(target: &Target) -> Option<Vec<u8>> {
    let mut child = xclip(target, "-out").stdout(Stdio::piped()).spawn().ok()?;
    let bytes = child
        .stdout
        .take()
        .and_then(|stdout| read_text(stdout).ok().flatten());
    let exit = child.wait().ok()?;
    if exit.success() { bytes } else { None }
}

pub fn handle_event(args: &[OsString]) {
    let Some(target) = Target::from_arguments(args) else {
        return;
    };
    if !text_state(env::var_os("CLIPBOARD_STATE").as_deref()) || !target.alive() {
        return;
    }
    let Ok(Some(bytes)) = read_text(io::stdin().lock()) else {
        return;
    };
    if !target.alive() {
        return;
    }
    let previous = nested_text(&target);
    if previous.as_ref() == Some(&bytes) || !target.alive() {
        return;
    }
    let Ok(mut child) = xclip(&target, "-in").stdin(Stdio::piped()).spawn() else {
        return;
    };
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(&bytes);
    }
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_pipe_is_private_nonblocking_and_cleaned_up() {
        let (pipe, mut reader) = PrivatePipe::create(&env::temp_dir()).unwrap();
        let directory = pipe.directory.clone();
        let path = pipe.path.clone();
        assert_eq!(fs::metadata(&directory).unwrap().mode() & 0o777, 0o700);
        assert!(fs::metadata(&path).unwrap().file_type().is_fifo());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o077, 0);
        let mut output = [0; 128];
        assert_eq!(
            reader.read(&mut output).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let notification = b":12 gamescope-0\n";
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .write_all(notification)
            .unwrap();
        let count = reader.read(&mut output).unwrap();
        assert_eq!(&output[..count], notification);
        drop(reader);
        drop(pipe);
        assert!(!directory.exists());
    }

    #[test]
    fn readiness_accepts_only_a_distinct_local_display() {
        assert_eq!(
            parse_ready(b":12 gamescope-0\n", Some(OsStr::new(":0"))).as_deref(),
            Some(":12")
        );
        assert!(parse_ready(b":1 gamescope-0\n", Some(OsStr::new("unix/:1.0"))).is_none());
        for invalid in [
            b"host:1 gamescope-0\n".as_slice(),
            b":1.0 gamescope-0\n",
            b":1\n",
            b":1 gamescope-0 extra\n",
            b":1 gamescope-0",
        ] {
            assert!(parse_ready(invalid, None).is_none());
        }
    }

    #[test]
    fn only_text_data_events_are_forwarded() {
        assert!(text_state(None));
        assert!(text_state(Some(OsStr::new("data"))));
        for state in ["sensitive", "nil", "clear", "unknown"] {
            assert!(!text_state(Some(OsStr::new(state))));
        }
    }

    #[test]
    fn accepts_utf8_without_adding_newlines_and_limits_size() {
        let text = "Zażółć\n123, 456".as_bytes();
        assert_eq!(read_text(text).unwrap().as_deref(), Some(text));
        assert!(read_text(&[0xff][..]).unwrap().is_none());
        assert!(read_text(&[b'a', 0][..]).unwrap().is_none());
        assert!(
            read_text(vec![b'x'; MAX_TEXT as usize + 1].as_slice())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn event_target_rejects_noncanonical_displays() {
        let identity = Identity::new(std::process::id()).unwrap();
        let target = Target {
            display: ":12".into(),
            gamescope: identity,
            helper: identity,
            device: 42,
            inode: 99,
        };
        let mut args = target.arguments().map(OsString::from);
        let parsed = Target::from_arguments(&args).unwrap();
        assert_eq!(parsed.display, target.display);
        assert_eq!(parsed.inode, target.inode);
        args[0] = "remote:12".into();
        assert!(Target::from_arguments(&args).is_none());
    }
}
