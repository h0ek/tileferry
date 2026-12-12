use crate::{hyprland, sway};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Compositor {
    Hyprland,
    Sway,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    kind: Compositor,
    socket: PathBuf,
    device: u64,
    inode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Target {
    pub monitor: String,
    pub size: Option<(u32, u32)>,
    pub workspace: Option<Workspace>,
}

#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub name: String,
    pub physical: (u32, u32),
    pub logical: Option<(u32, u32)>,
    pub scale: Option<f64>,
    pub refresh: Option<f64>,
}

impl OutputInfo {
    pub fn description(&self) -> String {
        let mut text = format!(
            "{}: {}×{} physical",
            self.name, self.physical.0, self.physical.1
        );
        if let Some((width, height)) = self.logical {
            text.push_str(&format!(", {width}×{height} logical"));
        }
        if let Some(scale) = self.scale {
            text.push_str(&format!(", scale {scale:.3}"));
        }
        if let Some(refresh) = self.refresh {
            text.push_str(&format!(", {refresh:.2} Hz"));
        }
        text
    }
}

pub(crate) fn output_dimensions(value: &serde_json::Value) -> Option<(u32, u32)> {
    let width = u32::try_from(value.get("width")?.as_u64()?).ok()?;
    let height = u32::try_from(value.get("height")?.as_u64()?).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: Option<i64>,
    pub address: Option<String>,
    pub name: String,
}

fn detect(desktops: &[String], hyprland_socket: bool, sway_socket: bool) -> Option<Compositor> {
    for desktop in desktops {
        for part in desktop.split([':', ';', ',']) {
            match part.trim().to_ascii_lowercase().as_str() {
                "hyprland" => return hyprland_socket.then_some(Compositor::Hyprland),
                "sway" => return sway_socket.then_some(Compositor::Sway),
                _ => {}
            }
        }
    }
    if desktops.iter().any(|desktop| !desktop.trim().is_empty()) {
        return None;
    }
    match (hyprland_socket, sway_socket) {
        (true, false) => Some(Compositor::Hyprland),
        (false, true) => Some(Compositor::Sway),
        _ => None,
    }
}

fn hyprland_socket() -> Option<PathBuf> {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
    let signature = env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let mut parts = Path::new(&signature).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return None;
    }
    Some(runtime.join("hypr").join(signature).join(".socket.sock"))
}

pub fn active() -> Option<Session> {
    let desktops = [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .into_iter()
    .filter_map(|key| env::var(key).ok())
    .collect::<Vec<_>>();
    let hyprland = hyprland_socket()
        .and_then(|path| Session::new(Compositor::Hyprland, path))
        .filter(|session| hyprland::probe(session).is_ok());
    let sway = env::var_os("SWAYSOCK")
        .map(PathBuf::from)
        .and_then(|path| Session::new(Compositor::Sway, path))
        .filter(|session| sway::probe(session).is_ok());

    match detect(&desktops, hyprland.is_some(), sway.is_some())? {
        Compositor::Hyprland => hyprland,
        Compositor::Sway => sway,
    }
}

impl Session {
    fn new(kind: Compositor, path: PathBuf) -> Option<Self> {
        if !path.is_absolute() {
            return None;
        }
        let socket = fs::canonicalize(path).ok()?;
        let metadata = fs::metadata(&socket).ok()?;
        metadata.file_type().is_socket().then_some(Self {
            kind,
            socket,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    pub(crate) fn connect(&self) -> io::Result<UnixStream> {
        self.check_socket()?;
        let stream = UnixStream::connect(&self.socket)?;
        self.check_socket()?;
        let timeout = Some(Duration::from_millis(750));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        Ok(stream)
    }

    fn check_socket(&self) -> io::Result<()> {
        let metadata = fs::metadata(&self.socket)?;
        if metadata.file_type().is_socket()
            && (metadata.dev(), metadata.ino()) == (self.device, self.inode)
        {
            Ok(())
        } else {
            Err(io::Error::other("compositor IPC session changed"))
        }
    }

    pub(crate) fn key(&self) -> String {
        format!("{}-{}-{}", self.label(), self.device, self.inode)
    }

    pub fn label(&self) -> &'static str {
        match self.kind {
            Compositor::Hyprland => "Hyprland",
            Compositor::Sway => "Sway",
        }
    }

    pub fn focused_target(&self) -> io::Result<Target> {
        match self.kind {
            Compositor::Hyprland => hyprland::focused_target(self),
            Compositor::Sway => sway::focused_target(self),
        }
    }

    pub fn outputs(&self) -> io::Result<Vec<OutputInfo>> {
        match self.kind {
            Compositor::Hyprland => hyprland::outputs(self),
            Compositor::Sway => sway::outputs(self),
        }
    }

    pub(crate) fn window_for_pid(&self, pid: u32) -> io::Result<Option<String>> {
        match self.kind {
            Compositor::Hyprland => hyprland::window_for_pid(self, i64::from(pid)),
            Compositor::Sway => sway::window_for_pid(self, i64::from(pid)),
        }
    }

    pub(crate) fn fullscreen_window(&self, window: &str, pid: u32) -> io::Result<()> {
        match self.kind {
            Compositor::Hyprland => hyprland::fullscreen_window(self, window, i64::from(pid)),
            Compositor::Sway => sway::fullscreen_window(self, window, i64::from(pid)),
        }
    }

    pub(crate) fn move_window(
        &self,
        window: &str,
        pid: u32,
        target: &Target,
        workspace: &Workspace,
    ) -> io::Result<()> {
        match self.kind {
            Compositor::Hyprland => {
                hyprland::move_window(self, window, i64::from(pid), &target.monitor, workspace)
            }
            Compositor::Sway => {
                sway::move_window(self, window, i64::from(pid), &target.monitor, workspace)
            }
        }
    }
}

pub(crate) fn physical_size(width: u32, height: u32, rotated: bool) -> Option<(u32, u32)> {
    let dimensions = if rotated {
        (height, width)
    } else {
        (width, height)
    };
    (width > 0 && height > 0).then_some(dimensions)
}

pub(crate) fn unique_window(
    mut windows: impl Iterator<Item = String>,
) -> io::Result<Option<String>> {
    let window = windows.next();
    if windows.next().is_some() {
        return Err(io::Error::other("multiple windows match the wrapper PID"));
    }
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_compositor_without_matching_partial_names() {
        assert_eq!(
            detect(&["sway".into()], false, true),
            Some(Compositor::Sway)
        );
        assert_eq!(
            detect(&["Hyprland:GNOME".into()], true, false),
            Some(Compositor::Hyprland)
        );
        assert_eq!(detect(&["gnome".into()], false, true), None);
        assert_eq!(detect(&["swaylock".into()], false, true), None);
        assert_eq!(detect(&["sway".into()], false, false), None);
        assert_eq!(detect(&["KDE".into()], false, false), None);
        assert_eq!(detect(&[], true, true), None);
        assert_eq!(detect(&["sway".into()], true, true), Some(Compositor::Sway));
        assert_eq!(
            detect(&["sway".into(), "Hyprland".into()], true, false),
            None
        );
    }
}
