use crate::config::{GameProfile, ProfileMode, WindowMode, parse_extra_gamescope_args};
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::Command;

pub(crate) fn command(
    profile: &GameProfile,
    mut original: Vec<OsString>,
    (width, height): (u32, u32),
    (output_width, output_height): (u32, u32),
    ready_path: Option<&Path>,
) -> io::Result<Command> {
    for (binary, detail) in [
        ("gamescope", "Gamescope profiles require gamescope on PATH"),
        (
            "timeout",
            "Checking Gamescope options requires GNU timeout on PATH",
        ),
    ] {
        if !crate::diagnostics::available(binary) {
            return Err(io::Error::other(detail));
        }
    }
    let output = Command::new("timeout")
        .args(["--kill-after=1s", "3s", "gamescope", "--help"])
        .output()
        .map_err(|error| io::Error::other(format!("Cannot run gamescope --help: {error}")))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let detail: String = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(200)
            .collect();
        return Err(io::Error::other(if detail.is_empty() {
            format!("gamescope --help exited with {}", output.status)
        } else {
            format!("gamescope --help exited with {} ({detail})", output.status)
        }));
    }
    let help = format!("{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
    let advertises = |line: &str, flag: &str| {
        line.split_ascii_whitespace()
            .take_while(|word| word.starts_with('-'))
            .any(|word| word.trim_end_matches(',').split('=').next() == Some(flag))
    };
    let supports = |flag: &str| help.lines().any(|line| advertises(line, flag));
    let require = |flags: &[&'static str]| {
        flags
            .iter()
            .copied()
            .find(|flag| supports(flag))
            .ok_or_else(|| {
                io::Error::other(format!(
                    "Installed Gamescope does not advertise {}",
                    flags.join(" or ")
                ))
            })
    };

    let mut command = Command::new("gamescope");
    for (short, long, size) in [
        ("-w", "--nested-width", width),
        ("-h", "--nested-height", height),
        ("-W", "--output-width", output_width),
        ("-H", "--output-height", output_height),
    ] {
        command.arg(require(&[short, long])?).arg(size.to_string());
    }
    match profile.window_mode {
        WindowMode::Fullscreen => {
            command.arg(require(&["-f", "--fullscreen"])?);
        }
        WindowMode::Borderless | WindowMode::CompositorFullscreen => {
            command.arg(require(&["-b", "--borderless"])?);
        }
        WindowMode::Windowed => {}
    }
    let advertises_value = |flag: &str, value: &str| {
        help.lines().any(|line| {
            let line = line.trim_start();
            line.split_once(" =>")
                .is_some_and(|(name, _)| name == value)
                || (advertises(line, flag)
                    && line.rsplit_once('(').is_some_and(|(_, values)| {
                        values
                            .trim_end_matches(')')
                            .split(',')
                            .any(|name| name.trim() == value)
                    }))
        })
    };
    if let Some(scaler) = profile.scaling_mode.argument() {
        let flag = require(&["-S", "--scaler"])?;
        if !advertises_value("-S", scaler) && !advertises_value("--scaler", scaler) {
            return Err(io::Error::other(format!(
                "Gamescope does not advertise the {scaler} scaling mode"
            )));
        }
        command.args([flag, scaler]);
    }
    if let Some(backend) = profile.gamescope_backend.argument() {
        let flag = require(&["--backend"])?;
        if !advertises_value(flag, backend) {
            return Err(io::Error::other(format!(
                "Gamescope does not advertise the {backend} backend"
            )));
        }
        command.args([flag, backend]);
    }
    if !profile.vulkan_device.is_empty() {
        command.args([require(&["--prefer-vk-device"])?, &profile.vulkan_device]);
    }
    let filter_flag = ["-F", "--filter"];
    if let Some(filter) = profile.scaling_filter.argument() {
        let flag = require(&filter_flag)?;
        if !filter_flag
            .iter()
            .any(|flag| advertises_value(flag, filter))
        {
            return Err(io::Error::other(format!(
                "Gamescope does not advertise the {filter} scaling filter"
            )));
        }
        command.args([flag, filter]);
    }
    if profile.force_windows_fullscreen {
        command.arg(require(&["--force-windows-fullscreen"])?);
    }
    if profile.force_grab_cursor {
        command.arg(require(&["--force-grab-cursor"])?);
    }
    if profile.fsr {
        if filter_flag.iter().any(|flag| advertises_value(flag, "fsr"))
            && let Ok(flag) = require(&filter_flag)
        {
            command.args([flag, "fsr"]);
        } else {
            command.arg(require(&["-U", "--fsr-upscaling"]).map_err(|_| {
                io::Error::other("Installed Gamescope does not advertise FSR (--filter fsr or -U)")
            })?);
        }
    }
    if let Some(delay) = profile.cursor_hide_delay {
        command
            .arg(require(&["--hide-cursor-delay", "-C"])?)
            .arg(delay.to_string());
    }
    for (flag, value) in parse_extra_gamescope_args(&profile.extra_gamescope_args)? {
        let option = if flag == "--sharpness" {
            require(&["--sharpness", "--fsr-sharpness"])?
        } else {
            require(&[flag])?
        };
        command.arg(option);
        if let Some(value) = value {
            command.arg(value);
        }
    }
    if let Some(fps) = profile.fps_limit {
        command
            .arg(require(&["-r", "--nested-refresh"])?)
            .arg(fps.to_string());
    }
    if profile.mangoapp {
        command.arg(require(&["--mangoapp"])?);
        if !crate::diagnostics::available("mangoapp") {
            return Err(io::Error::other(
                "MangoHud requires the mangoapp executable on PATH",
            ));
        }
    }
    if profile.gamemode {
        if !crate::diagnostics::available("gamemoderun") {
            return Err(io::Error::other("GameMode requires gamemoderun on PATH"));
        }
        original.insert(0, "gamemoderun".into());
    }
    if profile.profile == ProfileMode::GamescopeUnity {
        original.extend([
            OsString::from("-screen-width"),
            OsString::from(width.to_string()),
            OsString::from("-screen-height"),
            OsString::from(height.to_string()),
            OsString::from("-screen-fullscreen"),
            OsString::from("1"),
        ]);
    }

    if let Some(path) = ready_path
        && let Ok(flag) = require(&["--ready-fd", "-R"])
    {
        command.arg(flag).arg(path);
    }
    command.arg("--").args(original);
    Ok(command)
}
