use crate::compositor::{self, Session, Target};
use crate::config::{
    Config, GameProfile, WindowMode, atomic_write, cache_dir, parse_custom_template,
};
use crate::{clipboard, diagnostics, gamescope};
use serde::{Deserialize, Serialize};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const ACK_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchRequest {
    appid: u32,
    pub target: Option<Target>,
    created_at: u64,
    nonce: String,
    session: Session,
    state: LaunchState,
    #[serde(default)]
    helper: Option<ProcessIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchState {
    Pending,
    Confirmed,
    #[serde(rename = "Direct")]
    Passthrough,
    WrapperStarted,
    Finished,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProcessIdentity {
    pid: u32,
    start_ticks: u64,
}

impl ProcessIdentity {
    fn current() -> io::Result<Self> {
        let pid = std::process::id();
        let start_ticks = process_start_ticks(pid)
            .ok_or_else(|| io::Error::other("Cannot identify the launch helper process"))?;
        Ok(Self { pid, start_ticks })
    }

    fn alive(&self) -> bool {
        process_start_ticks(self.pid) == Some(self.start_ticks)
    }
}

pub(crate) fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(") ")?;
    let mut fields = fields.split_whitespace();
    if matches!(fields.next()?, "Z" | "X" | "x") {
        return None;
    }
    fields.nth(18)?.parse().ok()
}

static REQUEST_ID: AtomicU64 = AtomicU64::new(0);

fn request_dir() -> io::Result<PathBuf> {
    let base = match env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        Some(dir)
            if dir.is_absolute()
                && fs::metadata(&dir)
                    .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o077 == 0) =>
        {
            dir.join("tileferry")
        }
        _ => cache_dir()?,
    };
    let dir = base.join("launch");
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

fn lock_request(path: &Path) -> io::Result<fs::File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}

fn request_path(session: &Session, appid: u32) -> io::Result<PathBuf> {
    Ok(request_dir()?.join(format!("{}-{appid}.json", session.key())))
}

fn read_request(path: &Path) -> io::Result<Option<LaunchRequest>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn valid_request(request: &LaunchRequest, appid: u32, session: &Session) -> bool {
    let now = now_secs();
    request.appid == appid
        && request.session == *session
        && request.state == LaunchState::Pending
        && request.created_at <= now
        && now - request.created_at < ACK_TIMEOUT.as_secs()
}

impl LaunchRequest {
    pub fn write(appid: u32, session: Session) -> io::Result<Self> {
        let target = match session.focused_target() {
            Ok(target) => Some(target),
            Err(error) => {
                diagnostics::log(appid, &format!("Cannot capture focused target: {error}"));
                None
            }
        };
        let request = Self {
            appid,
            target,
            session,
            created_at: now_secs(),
            nonce: format!(
                "{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos(),
                REQUEST_ID.fetch_add(1, Ordering::Relaxed)
            ),
            state: LaunchState::Pending,
            helper: None,
        };
        let path = request_path(&request.session, appid)?;
        let _lock = lock_request(&path)?;
        if read_request(&path)?.is_some_and(|last| {
            valid_request(&last, appid, &request.session)
                || (last.session == request.session
                    && last.appid == appid
                    && matches!(
                        last.state,
                        LaunchState::Confirmed
                            | LaunchState::WrapperStarted
                            | LaunchState::Passthrough
                    )
                    && last.helper.as_ref().is_some_and(ProcessIdentity::alive))
        }) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A Steam request for this game is already pending or running",
            ));
        }
        request.save(&path)?;
        Ok(request)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        atomic_write(path, &serde_json::to_vec(self)?)
    }

    pub fn status(&self) -> io::Result<Option<LaunchState>> {
        let path = request_path(&self.session, self.appid)?;
        let Some(request) = read_request(&path)?.filter(|request| request.nonce == self.nonce)
        else {
            return Ok(None);
        };
        if matches!(
            request.state,
            LaunchState::Confirmed | LaunchState::WrapperStarted | LaunchState::Passthrough
        ) && request
            .helper
            .as_ref()
            .is_some_and(|helper| !helper.alive())
        {
            return Ok(read_request(&path)?
                .filter(|request| request.nonce == self.nonce)
                .map(|request| match request.state {
                    state @ (LaunchState::Finished | LaunchState::Failed(_)) => state,
                    _ => LaunchState::Failed(
                        "Launch helper stopped without reporting completion".into(),
                    ),
                }));
        }
        Ok(Some(request.state))
    }

    fn claim(appid: u32, session: &Session) -> io::Result<Option<Self>> {
        let path = request_path(session, appid)?;
        let _lock = lock_request(&path)?;
        if let Some(mut request) = read_request(&path)?
            && valid_request(&request, appid, session)
        {
            request.helper = Some(ProcessIdentity::current()?);
            request.state = LaunchState::Confirmed;
            request.save(&path)?;
            Ok(Some(request))
        } else {
            Ok(None)
        }
    }

    pub fn cancel_if_pending(&self, reason: &str) -> io::Result<bool> {
        let path = request_path(&self.session, self.appid)?;
        let _lock = lock_request(&path)?;
        if let Some(mut current) = read_request(&path)?
            && current.nonce == self.nonce
            && current.state == LaunchState::Pending
        {
            current.state = LaunchState::Failed(reason.to_owned());
            current.save(&path)?;
            diagnostics::log(self.appid, reason);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn report(&self, state: LaunchState) {
        let result = (|| {
            let path = request_path(&self.session, self.appid)?;
            let _lock = lock_request(&path)?;
            if let Some(mut current) = read_request(&path)?
                && current.nonce == self.nonce
            {
                current.state = state;
                current.save(&path)?;
            }
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = result {
            diagnostics::log(self.appid, &format!("Cannot report helper status: {error}"));
        }
    }
}

pub fn steam_appid() -> Option<u32> {
    ["SteamAppId", "SteamGameId", "STEAMAPPID"]
        .into_iter()
        .filter_map(|key| env::var(key).ok())
        .find_map(|value| value.parse::<u32>().ok().filter(|appid| *appid > 0))
}

pub fn run_profile(appid: u32, original: Vec<OsString>) -> io::Result<i32> {
    let Some(session) = compositor::active() else {
        diagnostics::log(
            appid,
            "No supported IPC session; running the Steam command directly",
        );
        let mut command = original_command(&original)?;
        diagnostics::record_command(appid, &command);
        return exec_steam(&mut command)
            .inspect_err(|error| diagnostics::log(appid, &error.to_string()));
    };
    let request = match LaunchRequest::claim(appid, &session) {
        Ok(request) => request,
        Err(error) => {
            diagnostics::log(appid, &format!("Cannot claim launch target: {error}"));
            None
        }
    };
    diagnostics::log(
        appid,
        if request.is_some() {
            "Helper confirmed the Steam request"
        } else {
            "Helper started without a pending request for this IPC session"
        },
    );

    let result = launch(appid, &session, request.as_ref(), original);
    if let Err(error) = &result {
        diagnostics::log(appid, &error.to_string());
        if let Some(request) = &request {
            request.report(LaunchState::Failed(error.to_string()));
        }
    }
    result
}

fn launch(
    appid: u32,
    session: &Session,
    request: Option<&LaunchRequest>,
    original: Vec<OsString>,
) -> io::Result<i32> {
    let profile = match Config::load() {
        Ok(config) => config.profile_for(appid),
        Err(error) => {
            diagnostics::log(
                appid,
                &format!("Cannot load profile: {error}; using Steam command"),
            );
            GameProfile::default()
        }
    };
    if profile.passes_through() {
        diagnostics::log(
            appid,
            if profile.bypass_gamescope() {
                "Gamescope bypass enabled; using Steam command"
            } else {
                "Steam default profile; using Steam command"
            },
        );
        let mut command = original_command(&original)?;
        diagnostics::record_command(appid, &command);
        if let Some(request) = request {
            let mut child = command.spawn()?;
            request.report(LaunchState::WrapperStarted);
            let status = child.wait()?;
            request.report(if status.success() {
                LaunchState::Finished
            } else {
                LaunchState::Failed(format!("Steam game command exited with {status}"))
            });
            return Ok(status.code().unwrap_or(1));
        }
        return exec_steam(&mut command);
    }

    let mut target = request.and_then(|request| request.target.clone());
    if let Some(captured) = target.as_mut() {
        match session.outputs() {
            Ok(outputs) => {
                if let Some(output) = outputs
                    .iter()
                    .find(|output| output.name == captured.monitor)
                {
                    captured.size = Some(output.physical);
                    diagnostics::log(appid, &format!("Captured output: {}", output.description()));
                } else {
                    diagnostics::log(
                        appid,
                        "Captured output is no longer available; resolving the focused output instead",
                    );
                    target = None;
                }
            }
            Err(error) => {
                diagnostics::log(
                    appid,
                    &format!("Cannot revalidate captured output: {error}"),
                );
                target = None;
            }
        }
    }
    let clipboard = if profile.profile.uses_gamescope() && profile.clipboard_sync {
        match clipboard::Prepared::new() {
            Ok(clipboard) => Some(clipboard),
            Err(error) => {
                diagnostics::log(
                    appid,
                    &format!("Clipboard synchronization unavailable: {error}"),
                );
                None
            }
        }
    } else {
        None
    };
    let ready_path = clipboard.as_ref().map(clipboard::Prepared::path);
    let mut command = profile_command_with_ready(&profile, original, ready_path, || {
        if let Some(captured) = &target {
            return Ok(captured.size);
        }
        let focused = session.focused_target()?;
        diagnostics::log(
            appid,
            &format!(
                "Resolved focused output: {} {:?}",
                focused.monitor, focused.size
            ),
        );
        Ok(focused.size)
    })?;
    let clipboard = clipboard.filter(|bridge| {
        let supported = command
            .get_args()
            .any(|arg| arg == bridge.path().as_os_str());
        if !supported {
            diagnostics::log(
                appid,
                "Clipboard synchronization requires Gamescope --ready-fd support",
            );
        }
        supported
    });
    let wrapper = profile.profile.label();
    diagnostics::record_command(appid, &command);
    let capture = if profile.profile.uses_gamescope() && profile.capture_output {
        match diagnostics::prepare_wrapper_capture(appid, &mut command) {
            Ok(capture) => Some(capture),
            Err(error) => {
                diagnostics::log(
                    appid,
                    &format!("Wrapper output capture unavailable: {error}"),
                );
                None
            }
        }
    } else {
        None
    };
    let mut child = command
        .spawn()
        .map_err(|error| io::Error::other(format!("Cannot execute {wrapper}: {error}")))?;
    let clipboard_session =
        clipboard
            .as_ref()
            .and_then(|bridge| match bridge.start(appid, child.id()) {
                Ok(session) => Some(session),
                Err(error) => {
                    diagnostics::log(
                        appid,
                        &format!("Clipboard synchronization unavailable: {error}"),
                    );
                    None
                }
            });
    let capture_threads = capture
        .map(|capture| capture.start(&mut child))
        .unwrap_or_default();
    if let Some(request) = request {
        request.report(LaunchState::WrapperStarted);
    }
    diagnostics::log(appid, &format!("{wrapper} process started"));

    let placement = target.as_ref().and_then(|target| {
        target
            .workspace
            .as_ref()
            .map(|workspace| (target, workspace))
    });
    let fullscreen =
        profile.profile.uses_gamescope() && profile.window_mode == WindowMode::CompositorFullscreen;
    let status = if placement.is_some() || fullscreen {
        match configure_child_window(&mut child, session, placement, fullscreen, appid) {
            Ok(None) => child.wait()?,
            Ok(Some(status)) => {
                diagnostics::log(
                    appid,
                    "Window actions skipped: wrapper exited before a window could be matched",
                );
                status
            }
            Err(error) => {
                diagnostics::log(appid, &format!("Window actions skipped: {error}"));
                child.wait()?
            }
        }
    } else {
        diagnostics::log(
            appid,
            "Window move skipped: no workspace was captured for this launch",
        );
        child.wait()?
    };

    drop(clipboard_session);
    drop(clipboard);
    let deadline = Instant::now() + Duration::from_millis(250);
    for worker in capture_threads {
        while !worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
    }
    if status.success() {
        if let Some(request) = request {
            request.report(LaunchState::Finished);
        }
    } else {
        let reason =
            format!("{wrapper} exited with {status}. Check Gamescope or Steam output for details.");
        diagnostics::log(appid, &reason);
        if let Some(request) = request {
            request.report(LaunchState::Failed(reason));
        }
    }
    Ok(status.code().unwrap_or(1))
}

fn preview_placeholder() -> &'static OsStr {
    // Custom templates are UTF-8, so literal arguments cannot match this preview marker.
    OsStr::from_bytes(b"\xff")
}

pub fn command_preview(profile: &GameProfile) -> io::Result<String> {
    if profile.passes_through() {
        return Ok("%command%".into());
    }
    let session = compositor::active().ok_or_else(|| {
        io::Error::other(
            "Sway or Hyprland IPC is unavailable. The helper will pass through Steam’s command.",
        )
    })?;
    let command = profile_command(profile, vec![preview_placeholder().into()], || {
        Ok(session.focused_target()?.size)
    })?;
    format_command(&command, true)
}

pub(crate) fn format_command(command: &Command, preview: bool) -> io::Result<String> {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|arg| {
            if preview && arg == preview_placeholder() {
                return Ok("%command%".into());
            }
            let arg = arg.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Command contains non-UTF-8 arguments",
                )
            })?;
            if preview && arg.contains("%command%") {
                return Err(io::Error::other(
                    "A literal %command% cannot be copied to Steam Launch Options. Use the TileFerry helper.",
                ));
            }
            Ok(shlex::try_quote(arg)
                .map_err(io::Error::other)?
                .into_owned())
        })
        .collect::<io::Result<Vec<String>>>()
        .map(|words| words.join(" "))
}

fn profile_command(
    profile: &GameProfile,
    original: Vec<OsString>,
    monitor: impl FnOnce() -> io::Result<Option<(u32, u32)>>,
) -> io::Result<Command> {
    profile_command_with_ready(profile, original, None, monitor)
}

fn profile_command_with_ready(
    profile: &GameProfile,
    original: Vec<OsString>,
    ready_path: Option<&Path>,
    monitor: impl FnOnce() -> io::Result<Option<(u32, u32)>>,
) -> io::Result<Command> {
    profile.validate()?;

    let monitor_size = if profile.requires_monitor() {
        monitor()?
    } else {
        None
    };
    let sizes = profile.resolve_sizes(monitor_size)?;
    if profile.profile.uses_gamescope() && !profile.bypass_gamescope() {
        gamescope::command(
            profile,
            original,
            sizes.game.unwrap(),
            sizes.output.unwrap(),
            ready_path,
        )
    } else if profile.passes_through() {
        original_command(&original)
    } else {
        custom_command(profile, original, sizes.game)
    }
}

fn original_command(original: &[OsString]) -> io::Result<Command> {
    let (binary, args) = original
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing game command"))?;
    let mut command = Command::new(binary);
    command.args(args);
    Ok(command)
}

pub fn run_original(original: Vec<OsString>) -> io::Result<i32> {
    exec_steam(&mut original_command(&original)?)
}

fn exec_steam(command: &mut Command) -> io::Result<i32> {
    Err(io::Error::other(format!(
        "Cannot execute the Steam command: {}",
        command.exec()
    )))
}

fn custom_command(
    profile: &GameProfile,
    original: Vec<OsString>,
    size: Option<(u32, u32)>,
) -> io::Result<Command> {
    let (mut tokens, index) = parse_custom_template(&profile.custom_template)?;
    if let Some((width, height)) = size {
        let width = width.to_string();
        let height = height.to_string();
        for token in &mut tokens {
            *token = token
                .replace("{width}", &width)
                .replace("{height}", &height);
        }
    }
    if index > 0 && !diagnostics::available(&tokens[0]) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Custom executable is missing or not executable: {}",
                tokens[0]
            ),
        ));
    }
    let mut argv: Vec<OsString> = tokens[..index].iter().map(OsString::from).collect();
    argv.extend(original);
    argv.extend(tokens[index + 1..].iter().map(OsString::from));
    original_command(&argv)
}

fn configure_child_window(
    child: &mut Child,
    session: &Session,
    placement: Option<(&Target, &compositor::Workspace)>,
    fullscreen: bool,
    appid: u32,
) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut candidate = None;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let current = session.window_for_pid(child.id())?;
        if let Some(window) = &current
            && candidate == current
        {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if let Some((target, workspace)) = placement {
                session.move_window(window, child.id(), target, workspace)?;
                diagnostics::log(appid, "Wrapper window placed on the captured workspace");
            }
            if fullscreen {
                if let Some(status) = child.try_wait()? {
                    return Ok(Some(status));
                }
                session.fullscreen_window(window, child.id())?;
                diagnostics::log(
                    appid,
                    "Compositor fullscreen enabled for the wrapper window",
                );
            }
            return Ok(None);
        }
        candidate = current;
        thread::sleep(Duration::from_millis(150));
    }
    Err(io::Error::other(
        "no unique window matched the running wrapper PID",
    ))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn strip_separator(mut args: Vec<OsString>) -> Vec<OsString> {
    if args
        .first()
        .is_some_and(|arg| arg.as_os_str() == OsStr::new("--"))
    {
        args.remove(0);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(path: &str, inode: u64) -> Session {
        serde_json::from_value(serde_json::json!({
            "kind": "Sway", "socket": path, "device": 1, "inode": inode,
        }))
        .unwrap()
    }

    #[test]
    fn helper_identity_detects_process_reuse() {
        let mut identity = ProcessIdentity::current().unwrap();
        assert!(identity.alive());
        identity.start_ticks = identity.start_ticks.wrapping_add(1);
        assert!(!identity.alive());
    }

    #[test]
    fn request_rejects_future_and_foreign_sessions() {
        let request = LaunchRequest {
            appid: 1,
            target: None,
            created_at: now_secs(),
            nonce: "nonce".to_string(),
            session: session("/sway.sock", 1),
            state: LaunchState::Pending,
            helper: None,
        };
        assert!(valid_request(&request, 1, &session("/sway.sock", 1)));
        assert!(!valid_request(
            &LaunchRequest {
                created_at: now_secs().saturating_sub(ACK_TIMEOUT.as_secs()),
                ..request.clone()
            },
            1,
            &session("/sway.sock", 1)
        ));
        assert!(!valid_request(&request, 1, &session("/sway-other.sock", 2)));
        assert!(!valid_request(&request, 2, &session("/sway.sock", 1)));
        assert!(!valid_request(
            &LaunchRequest {
                created_at: now_secs() + 60,
                ..request
            },
            1,
            &session("/sway.sock", 1)
        ));
    }

    #[test]
    fn request_serialization_roundtrip() {
        let request = LaunchRequest {
            appid: 42,
            target: Some(Target {
                monitor: "eDP-1".to_string(),
                size: Some((2880, 1800)),
                workspace: Some(compositor::Workspace {
                    id: Some(1),
                    address: None,
                    name: "Gaming".to_string(),
                }),
            }),
            created_at: now_secs(),
            nonce: "unique".to_string(),
            session: session("/sway.sock", 1),
            state: LaunchState::Pending,
            helper: None,
        };
        let restored: LaunchRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        assert!(valid_request(&restored, 42, &session("/sway.sock", 1)));
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    use crate::config::{ProfileMode, ResolutionMode};

    #[test]
    fn resolves_custom_arguments_without_requiring_a_session() {
        let profile = GameProfile {
            profile: ProfileMode::Custom,
            resolution: ResolutionMode::Custom,
            width: Some(1920),
            height: Some(1080),
            custom_template: "/bin/sh 'two words' {width} {command}".into(),
            ..GameProfile::default()
        };
        let command = profile_command(&profile, vec![preview_placeholder().into()], || {
            panic!("custom sizes must not query compositor IPC");
        })
        .unwrap();
        assert_eq!(
            format_command(&command, true).unwrap(),
            "/bin/sh 'two words' 1920 %command%"
        );
    }

    #[test]
    fn custom_templates_without_size_placeholders_forward_steam_argv() {
        let profile = GameProfile {
            profile: ProfileMode::Custom,
            custom_template: "{command} 'two words'".into(),
            ..GameProfile::default()
        };
        let command = profile_command(&profile, vec!["/path with spaces/game".into()], || {
            panic!("templates without size placeholders must not query compositor IPC");
        })
        .unwrap();
        assert_eq!(command.get_program(), "/path with spaces/game");
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["two words"]);
    }

    #[test]
    fn bypass_ignores_gamescope_and_monitor() {
        let profile = GameProfile {
            profile: ProfileMode::Gamescope,
            skip_gamescope: true,
            ..GameProfile::default()
        };
        assert_eq!(command_preview(&profile).unwrap(), "%command%");
    }
}
