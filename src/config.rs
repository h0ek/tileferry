use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProfileMode {
    #[default]
    Default,
    Gamescope,
    GamescopeUnity,
    Custom,
}

impl ProfileMode {
    pub fn uses_gamescope(self) -> bool {
        matches!(self, Self::Gamescope | Self::GamescopeUnity)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Gamescope => "Gamescope",
            Self::GamescopeUnity => "Gamescope + Unity",
            Self::Custom => "Custom",
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Gamescope,
            2 => Self::GamescopeUnity,
            3 => Self::Custom,
            _ => Self::Default,
        }
    }

    pub fn index(self) -> u32 {
        match self {
            Self::Default => 0,
            Self::Gamescope => 1,
            Self::GamescopeUnity => 2,
            Self::Custom => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionMode {
    #[default]
    ActiveMonitor,
    Custom,
    Adaptive,
}

impl ResolutionMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ActiveMonitor => "Active monitor",
            Self::Custom => "Custom",
            Self::Adaptive => "Adaptive",
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Custom,
            2 => Self::Adaptive,
            _ => Self::ActiveMonitor,
        }
    }

    pub fn index(self) -> u32 {
        match self {
            Self::ActiveMonitor => 0,
            Self::Custom => 1,
            Self::Adaptive => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputResolution {
    #[default]
    MatchGame,
    ActiveMonitor,
    Custom,
}

impl OutputResolution {
    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::ActiveMonitor,
            2 => Self::Custom,
            _ => Self::MatchGame,
        }
    }

    pub fn index(self) -> u32 {
        match self {
            Self::MatchGame => 0,
            Self::ActiveMonitor => 1,
            Self::Custom => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GamescopeBackend {
    #[default]
    Auto,
    Wayland,
    Sdl,
}

impl GamescopeBackend {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Wayland, Self::Sdl];

    pub fn argument(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Wayland => Some("wayland"),
            Self::Sdl => Some("sdl"),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScalingFilter {
    #[default]
    Auto,
    Linear,
    Nearest,
    Nis,
    Pixel,
}

impl ScalingFilter {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Linear,
        Self::Nearest,
        Self::Nis,
        Self::Pixel,
    ];

    pub fn argument(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Linear => Some("linear"),
            Self::Nearest => Some("nearest"),
            Self::Nis => Some("nis"),
            Self::Pixel => Some("pixel"),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    #[default]
    Fullscreen,
    Borderless,
    Windowed,
    CompositorFullscreen,
}

impl WindowMode {
    pub const ALL: [Self; 4] = [
        Self::Fullscreen,
        Self::Borderless,
        Self::Windowed,
        Self::CompositorFullscreen,
    ];
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScalingMode {
    #[default]
    Auto,
    Fit,
    Fill,
    Stretch,
    Integer,
}

impl ScalingMode {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Fit,
        Self::Fill,
        Self::Stretch,
        Self::Integer,
    ];

    pub fn argument(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Fit => Some("fit"),
            Self::Fill => Some("fill"),
            Self::Stretch => Some("stretch"),
            Self::Integer => Some("integer"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GameProfile {
    pub profile: ProfileMode,
    pub resolution: ResolutionMode,
    pub adaptive_percent: u32,
    pub adaptive_max_width: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub output_resolution: OutputResolution,
    pub output_width: Option<u32>,
    pub output_height: Option<u32>,
    pub force_windows_fullscreen: bool,
    pub force_grab_cursor: bool,
    pub clipboard_sync: bool,
    pub cursor_hide_delay: Option<u32>,
    pub window_mode: WindowMode,
    pub scaling_mode: ScalingMode,
    pub extra_gamescope_args: String,
    pub capture_output: bool,
    pub fsr: bool,
    pub fps_limit: Option<u32>,
    pub mangoapp: bool,
    pub skip_gamescope: bool,
    pub gamemode: bool,
    pub gamescope_backend: GamescopeBackend,
    pub scaling_filter: ScalingFilter,
    pub vulkan_device: String,
    pub custom_template: String,
}

impl Default for GameProfile {
    fn default() -> Self {
        Self {
            profile: ProfileMode::Default,
            resolution: ResolutionMode::ActiveMonitor,
            adaptive_percent: 75,
            adaptive_max_width: None,
            width: None,
            height: None,
            output_resolution: OutputResolution::MatchGame,
            output_width: None,
            output_height: None,
            force_windows_fullscreen: true,
            force_grab_cursor: false,
            clipboard_sync: false,
            cursor_hide_delay: None,
            window_mode: WindowMode::Fullscreen,
            scaling_mode: ScalingMode::Auto,
            extra_gamescope_args: String::new(),
            capture_output: false,
            fsr: false,
            fps_limit: None,
            mangoapp: false,
            skip_gamescope: false,
            gamemode: false,
            gamescope_backend: GamescopeBackend::Auto,
            scaling_filter: ScalingFilter::Auto,
            vulkan_device: String::new(),
            custom_template: "{command}".to_string(),
        }
    }
}

impl GameProfile {
    pub fn setup_summary(&self) -> String {
        let defaults = Self::default();
        let mut lines = vec![format!(
            "Launch mode: {}",
            match self.profile {
                ProfileMode::Default => "Steam default",
                ProfileMode::Gamescope => "Gamescope",
                ProfileMode::GamescopeUnity => "Gamescope + legacy Unity",
                ProfileMode::Custom => "Custom command",
            }
        )];
        if self.profile == ProfileMode::Default {
            if self != &defaults {
                lines.push("Other settings are retained but inactive.".into());
            }
            return lines.join("\n");
        }
        if self.uses_game_resolution() && self.resolution != defaults.resolution {
            let description = match self.resolution {
                ResolutionMode::ActiveMonitor => "Active monitor".into(),
                ResolutionMode::Custom => format!(
                    "{} × {}",
                    self.width.unwrap_or_default(),
                    self.height.unwrap_or_default()
                ),
                ResolutionMode::Adaptive => {
                    let mut text = format!("Adaptive {}%", self.adaptive_percent);
                    if let Some(width) = self.adaptive_max_width {
                        text.push_str(&format!(", max width {width}"));
                    }
                    text
                }
            };
            lines.push(format!("Game resolution: {description}"));
        }
        if self.profile == ProfileMode::Custom {
            if self.custom_template != defaults.custom_template {
                lines.push("Custom command configured".into());
            }
        } else if self.profile.uses_gamescope() {
            if self.output_resolution != defaults.output_resolution {
                let description = match self.output_resolution {
                    OutputResolution::MatchGame => "Match internal resolution".into(),
                    OutputResolution::ActiveMonitor => "Active monitor".into(),
                    OutputResolution::Custom => format!(
                        "{} × {}",
                        self.output_width.unwrap_or_default(),
                        self.output_height.unwrap_or_default()
                    ),
                };
                lines.push(format!("Output resolution: {description}"));
            }
            if self.fsr {
                lines.push("Scaling filter: FSR".into());
            } else if let Some(filter) = self.scaling_filter.argument() {
                lines.push(format!("Scaling filter: {}", filter.to_uppercase()));
            }
            if let Some(mode) = self.scaling_mode.argument() {
                lines.push(format!("Scaling mode: {mode}"));
            }
            if self.window_mode != defaults.window_mode {
                let mode = match self.window_mode {
                    WindowMode::Fullscreen => "Fullscreen",
                    WindowMode::Borderless => "Borderless",
                    WindowMode::Windowed => "Windowed",
                    WindowMode::CompositorFullscreen => "Compositor fullscreen",
                };
                lines.push(format!("Gamescope window: {mode}"));
            }
            if let Some(backend) = self.gamescope_backend.argument() {
                lines.push(format!(
                    "Backend: {}",
                    if backend == "sdl" { "SDL" } else { "Wayland" }
                ));
            }
            for (name, value, default) in [
                (
                    "Force game windows fullscreen",
                    self.force_windows_fullscreen,
                    defaults.force_windows_fullscreen,
                ),
                (
                    "Force cursor grab",
                    self.force_grab_cursor,
                    defaults.force_grab_cursor,
                ),
                (
                    "Clipboard synchronization",
                    self.clipboard_sync,
                    defaults.clipboard_sync,
                ),
                ("GameMode", self.gamemode, defaults.gamemode),
                ("MangoHud overlay", self.mangoapp, defaults.mangoapp),
                (
                    "Capture wrapper output",
                    self.capture_output,
                    defaults.capture_output,
                ),
            ] {
                if value != default {
                    lines.push(format!("{name}: {}", if value { "On" } else { "Off" }));
                }
            }
            if let Some(delay) = self.cursor_hide_delay {
                lines.push(format!("Cursor hide delay: {delay} ms"));
            }
            if let Some(refresh) = self.fps_limit {
                lines.push(format!("Nested refresh: {refresh} Hz"));
            }
            if !self.vulkan_device.is_empty() {
                lines.push(format!("Vulkan device: {}", self.vulkan_device));
            }
            if !self.extra_gamescope_args.is_empty() {
                lines.push("Additional Gamescope arguments configured".into());
            }
            if self.skip_gamescope {
                lines.push("Gamescope bypass enabled (settings retained)".into());
            }
        }
        if lines.len() == 1 {
            lines.push("All other applicable settings use defaults.".into());
        }
        lines.join("\n")
    }

    pub fn bypass_gamescope(&self) -> bool {
        self.profile.uses_gamescope() && self.skip_gamescope
    }

    pub fn passes_through(&self) -> bool {
        self.profile == ProfileMode::Default || self.bypass_gamescope()
    }

    pub fn uses_game_resolution(&self) -> bool {
        self.profile.uses_gamescope()
            || self.profile == ProfileMode::Custom
                && (self.custom_template.contains("{width}")
                    || self.custom_template.contains("{height}"))
    }

    pub fn requires_monitor(&self) -> bool {
        !self.passes_through()
            && (self.uses_game_resolution()
                && matches!(
                    self.resolution,
                    ResolutionMode::ActiveMonitor | ResolutionMode::Adaptive
                )
                || self.profile.uses_gamescope()
                    && self.output_resolution == OutputResolution::ActiveMonitor)
    }

    pub fn resolve_sizes(&self, monitor: Option<(u32, u32)>) -> io::Result<ResolvedSizes> {
        self.validate()?;
        if self.passes_through() {
            return Ok(ResolvedSizes {
                game: None,
                output: None,
            });
        }
        let monitor_size = || {
            monitor.ok_or_else(|| io::Error::other(
            "Physical monitor resolution unavailable. Select a custom resolution or Steam default."
        ))
        };
        let game = if self.uses_game_resolution() {
            Some(match self.resolution {
                ResolutionMode::ActiveMonitor => monitor_size()?,
                ResolutionMode::Custom => (self.width.unwrap(), self.height.unwrap()),
                ResolutionMode::Adaptive => adaptive_size(
                    monitor_size()?,
                    self.adaptive_percent,
                    self.adaptive_max_width,
                )?,
            })
        } else {
            None
        };
        let output = if self.profile.uses_gamescope() {
            Some(match self.output_resolution {
                OutputResolution::MatchGame => game.unwrap(),
                OutputResolution::ActiveMonitor => monitor_size()?,
                OutputResolution::Custom => {
                    (self.output_width.unwrap(), self.output_height.unwrap())
                }
            })
        } else {
            None
        };
        Ok(ResolvedSizes { game, output })
    }

    pub fn validate(&self) -> io::Result<()> {
        if self.profile == ProfileMode::Default {
            return Ok(());
        }
        if self.uses_game_resolution() {
            match self.resolution {
                ResolutionMode::Custom => validate_size("game", self.width, self.height)?,
                ResolutionMode::Adaptive => {
                    validate_adaptive(self.adaptive_percent, self.adaptive_max_width)?;
                }
                ResolutionMode::ActiveMonitor => {}
            }
        }
        if self.profile.uses_gamescope() {
            if self.cursor_hide_delay.is_some_and(|delay| delay > 600_000) {
                return Err(io::Error::other(
                    "Cursor hide delay must be between 0 and 600000 ms",
                ));
            }
            parse_extra_gamescope_args(&self.extra_gamescope_args)?;
            if self.output_resolution == OutputResolution::Custom {
                validate_size("output", self.output_width, self.output_height)?;
            }
            if self.fsr && self.scaling_filter != ScalingFilter::Auto {
                return Err(io::Error::other("Choose FSR or another scaling filter"));
            }
            if !self.vulkan_device.is_empty()
                && !self
                    .vulkan_device
                    .split_once(':')
                    .is_some_and(|(vendor, device)| {
                        [vendor, device].iter().all(|id| {
                            id.len() == 4 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                    })
            {
                return Err(io::Error::other(
                    "Vulkan device must use the format VVVV:DDDD",
                ));
            }
            if self.fps_limit.is_some_and(|fps| !(1..=1000).contains(&fps)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Nested refresh rate must be between 1 and 1000",
                ));
            }
        }
        if self.profile == ProfileMode::Custom {
            parse_custom_template(&self.custom_template)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedSizes {
    pub game: Option<(u32, u32)>,
    pub output: Option<(u32, u32)>,
}

fn validate_adaptive(percent: u32, max_width: Option<u32>) -> io::Result<()> {
    if !(50..=100).contains(&percent) {
        return Err(io::Error::other(
            "Adaptive resolution scale must be between 50 and 100 percent",
        ));
    }
    if max_width.is_some_and(|width| !(640..=16384).contains(&width)) {
        return Err(io::Error::other(
            "Adaptive maximum width must be between 640 and 16384",
        ));
    }
    Ok(())
}

pub fn adaptive_size(
    (width, height): (u32, u32),
    percent: u32,
    max_width: Option<u32>,
) -> io::Result<(u32, u32)> {
    validate_adaptive(percent, max_width)?;
    if width == 0 || height == 0 {
        return Err(io::Error::other("Physical monitor resolution unavailable"));
    }
    let (width, height) = (u64::from(width), u64::from(height));
    let mut numerator = u64::from(percent);
    let mut denominator = 100_u64;
    if let Some(cap) = max_width
        && width * numerator > u64::from(cap) * denominator
    {
        numerator = u64::from(cap);
        denominator = width;
    }
    let even = |axis: u64| -> io::Result<u32> {
        let scaled = axis * numerator / denominator / 2 * 2;
        u32::try_from(scaled).map_err(io::Error::other)
    };
    let size = (even(width)?, even(height)?);
    validate_size("adaptive game", Some(size.0), Some(size.1))?;
    Ok(size)
}

pub(crate) fn parse_extra_gamescope_args(
    text: &str,
) -> io::Result<Vec<(&'static str, Option<String>)>> {
    if text.len() > 4096 || text.chars().any(|ch| ch.is_control()) {
        return Err(io::Error::other(
            "Additional Gamescope arguments must be a single line of at most 4096 bytes",
        ));
    }
    let words = shlex::split(text)
        .ok_or_else(|| io::Error::other("Invalid additional Gamescope argument quoting"))?;
    let mut args = Vec::new();
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        let (flag, inline) = word
            .split_once('=')
            .map_or((word.as_str(), None), |(key, value)| {
                (key, Some(value.to_owned()))
            });
        let (canonical, bounds) = match flag {
            "--sharpness" | "--fsr-sharpness" => ("--sharpness", Some((0, 20))),
            "--nested-unfocused-refresh" => ("--nested-unfocused-refresh", Some((1, 1000))),
            "--framerate-limit" => ("--framerate-limit", Some((1, 1000))),
            "--mouse-sensitivity" => ("--mouse-sensitivity", None),
            "--force-composition" => ("--force-composition", None),
            "--adaptive-sync" => ("--adaptive-sync", None),
            "--expose-wayland" => ("--expose-wayland", None),
            _ => {
                return Err(io::Error::other(format!(
                    "Additional option {flag} is not allowed; use the corresponding setting or Custom command"
                )));
            }
        };
        if args.iter().any(|(existing, _)| *existing == canonical) {
            return Err(io::Error::other(format!(
                "Duplicate Gamescope option {canonical}"
            )));
        }
        let value = if let Some((min, max)) = bounds {
            let value = inline
                .or_else(|| words.next())
                .ok_or_else(|| io::Error::other(format!("Missing value for {canonical}")))?;
            let number = value
                .parse::<u32>()
                .ok()
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| {
                    io::Error::other(format!("{canonical} must be between {min} and {max}"))
                })?;
            Some(number.to_string())
        } else if canonical == "--mouse-sensitivity" {
            let value = inline
                .or_else(|| words.next())
                .ok_or_else(|| io::Error::other("Missing mouse sensitivity"))?;
            let number = value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && (0.01..=100.0).contains(n))
                .ok_or_else(|| {
                    io::Error::other("Mouse sensitivity must be between 0.01 and 100")
                })?;
            Some(number.to_string())
        } else {
            if inline.is_some() {
                return Err(io::Error::other(format!(
                    "{canonical} does not accept a value"
                )));
            }
            None
        };
        args.push((canonical, value));
    }
    Ok(args)
}

fn validate_size(label: &str, width: Option<u32>, height: Option<u32>) -> io::Result<()> {
    for (axis, value) in [("width", width), ("height", height)] {
        if !value.is_some_and(|n| (320..=16384).contains(&n)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{label} {axis} must be between 320 and 16384"),
            ));
        }
    }
    Ok(())
}

pub fn parse_custom_template(text: &str) -> io::Result<(Vec<String>, usize)> {
    let tokens = shlex::split(text).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid custom template quoting",
        )
    })?;
    let positions: Vec<usize> = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| (token == "{command}").then_some(index))
        .collect();
    if positions.len() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "custom template requires exactly one standalone {command}",
        ));
    }
    if tokens.first().is_none_or(|token| token.is_empty()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty custom template",
        ));
    }
    Ok((tokens, positions[0]))
}

const CONFIG_SCHEMA: u32 = 1;

pub type NamedSetups = BTreeMap<String, GameProfile>;
pub const MAX_SETUPS: usize = 64;

pub fn validate_setup_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.trim() != name
        || name.chars().count() > 80
        || name.chars().any(char::is_control)
    {
        return Err(io::Error::other(
            "Setup name must contain 1–80 printable characters",
        ));
    }
    Ok(())
}

fn validate_setups(setups: &NamedSetups) -> io::Result<()> {
    if setups.len() > MAX_SETUPS {
        return Err(io::Error::other("A game can have up to 64 saved setups"));
    }
    for (name, profile) in setups {
        validate_setup_name(name)?;
        profile.validate()?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApplicationSettings {
    pub hide_on_launch: bool,
    pub restore_on_exit: bool,
    pub close_to_tray: bool,
    pub silent_steam: bool,
    pub start_in_tray: bool,
}

impl Default for ApplicationSettings {
    fn default() -> Self {
        Self {
            hide_on_launch: false,
            restore_on_exit: true,
            close_to_tray: false,
            silent_steam: true,
            start_in_tray: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    schema_version: u32,
    pub application: ApplicationSettings,
    pub games: BTreeMap<String, GameProfile>,
    setups: BTreeMap<String, NamedSetups>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA,
            application: ApplicationSettings::default(),
            games: BTreeMap::new(),
            setups: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn load() -> io::Result<Self> {
        Self::load_from(&config_path()?)
    }

    fn load_from(path: &Path) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(raw) => Self::parse(path, &raw),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    fn parse(path: &Path, raw: &str) -> io::Result<Self> {
        let config: Self = toml::from_str(raw).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {error}", path.display()),
            )
        })?;
        if config.schema_version != CONFIG_SCHEMA {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Unsupported profile schema version {}",
                    config.schema_version
                ),
            ));
        }
        Ok(config)
    }

    pub fn update_profile(appid: u32, profile: GameProfile) -> io::Result<Self> {
        Self::update_profile_at(&config_path()?, appid, profile)
    }

    fn update_profile_at(path: &Path, appid: u32, profile: GameProfile) -> io::Result<Self> {
        Self::update_game_at(path, appid, profile, None)
    }

    pub fn setups_for(&self, appid: u32) -> NamedSetups {
        self.setups
            .get(&appid.to_string())
            .cloned()
            .unwrap_or_default()
    }

    pub fn update_game(
        appid: u32,
        profile: GameProfile,
        previous_profile: &GameProfile,
        previous_setups: &NamedSetups,
        setups: &NamedSetups,
    ) -> io::Result<Self> {
        Self::update_game_at(
            &config_path()?,
            appid,
            profile,
            Some((previous_profile, previous_setups, setups)),
        )
    }

    fn update_game_at(
        path: &Path,
        appid: u32,
        profile: GameProfile,
        snapshot: Option<(&GameProfile, &NamedSetups, &NamedSetups)>,
    ) -> io::Result<Self> {
        profile.validate()?;
        if let Some((_, _, setups)) = snapshot {
            validate_setups(setups)?;
        }
        Self::mutate_at(path, |config| {
            if let Some((previous_profile, previous_setups, setups)) = snapshot {
                if &config.profile_for(appid) != previous_profile
                    || &config.setups_for(appid) != previous_setups
                {
                    return Err(io::Error::other(
                        "This game's configuration changed elsewhere. Reopen TileFerry before saving.",
                    ));
                }
                if setups.is_empty() {
                    config.setups.remove(&appid.to_string());
                } else {
                    config.setups.insert(appid.to_string(), setups.clone());
                }
            }
            config.set_profile(appid, profile);
            Ok(())
        })
    }

    pub fn update_application(
        previous: ApplicationSettings,
        settings: ApplicationSettings,
    ) -> io::Result<Self> {
        Self::update_application_at(&config_path()?, previous, settings)
    }

    fn update_application_at(
        path: &Path,
        previous: ApplicationSettings,
        settings: ApplicationSettings,
    ) -> io::Result<Self> {
        Self::mutate_at(path, |config| {
            if config.application != previous {
                return Err(io::Error::other(
                    "Application settings changed elsewhere. Reopen Settings.",
                ));
            }
            config.application = settings;
            Ok(())
        })
    }

    fn mutate_at(
        path: &Path,
        change: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid config path"))?;
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        let lock_path = parent.join("config.lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(lock_path)?;
        lock.lock()?;
        let previous = match fs::read_to_string(path) {
            Ok(raw) => Some(raw),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut config = match &previous {
            Some(raw) => Self::parse(path, raw)?,
            None => Self::default(),
        };
        change(&mut config)?;
        let data = toml::to_string_pretty(&config)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if let Some(previous) = previous {
            atomic_write(&path.with_extension("toml.bak"), previous.as_bytes())?;
        }
        atomic_write(path, data.as_bytes())?;
        Ok(config)
    }

    pub fn profile_for(&self, appid: u32) -> GameProfile {
        self.games
            .get(&appid.to_string())
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_profile(&mut self, appid: u32, profile: GameProfile) {
        if profile == GameProfile::default() {
            self.games.remove(&appid.to_string());
        } else {
            self.games.insert(appid.to_string(), profile);
        }
    }
}

pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file path"))?;
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".tileferry-{}-{id}.tmp", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn xdg_dir(value: Option<OsString>, home: Option<OsString>, fallback: &str) -> io::Result<PathBuf> {
    if let Some(path) = value.map(PathBuf::from).filter(|path| path.is_absolute()) {
        return Ok(path);
    }
    let home = home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "absolute HOME is not set"))?;
    Ok(home.join(fallback))
}

pub fn config_path() -> io::Result<PathBuf> {
    Ok(xdg_dir(
        env::var_os("XDG_CONFIG_HOME"),
        env::var_os("HOME"),
        ".config",
    )?
    .join("tileferry/config.toml"))
}

pub fn cache_dir() -> io::Result<PathBuf> {
    Ok(xdg_dir(env::var_os("XDG_CACHE_HOME"), env::var_os("HOME"), ".cache")?.join("tileferry"))
}

pub fn state_dir() -> io::Result<PathBuf> {
    Ok(xdg_dir(
        env::var_os("XDG_STATE_HOME"),
        env::var_os("HOME"),
        ".local/state",
    )?
    .join("tileferry"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn test_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "tileferry-test-{}-{}",
            std::process::id(),
            TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn application_settings_preserve_profiles_and_reject_stale_writes() {
        let dir = test_dir();
        let path = dir.join("config.toml");
        let original = GameProfile::default();
        let profile = GameProfile {
            profile: ProfileMode::Gamescope,
            ..original.clone()
        };
        let empty = NamedSetups::new();
        let setups = NamedSetups::from([("Working".into(), profile.clone())]);
        Config::update_game_at(
            &path,
            100,
            profile.clone(),
            Some((&original, &empty, &setups)),
        )
        .unwrap();
        let defaults = ApplicationSettings::default();
        let settings = ApplicationSettings {
            hide_on_launch: true,
            close_to_tray: true,
            ..defaults
        };
        let updated = Config::update_application_at(&path, defaults, settings).unwrap();
        assert_eq!(updated.application, settings);
        assert_eq!(updated.profile_for(100), profile);
        assert_eq!(updated.setups_for(100), setups);
        assert!(Config::update_application_at(&path, defaults, defaults).is_err());
        Config::update_profile_at(&path, 200, profile).unwrap();
        assert_eq!(Config::load_from(&path).unwrap().application, settings);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_config_has_safe_application_defaults() {
        let raw = format!("schema_version = {CONFIG_SCHEMA}\n");
        let config = Config::parse(Path::new("config.toml"), &raw).unwrap();
        assert_eq!(config.application, ApplicationSettings::default());
        assert!(!config.application.hide_on_launch);
        assert!(!config.application.close_to_tray);
        assert!(!config.application.start_in_tray);
        assert!(config.application.silent_steam);
        assert!(config.application.restore_on_exit);
    }

    #[test]
    fn named_setups_survive_active_profile_changes_and_are_isolated() {
        let dir = test_dir();
        let path = dir.join("config.toml");
        let original = GameProfile::default();
        let known_good = GameProfile {
            profile: ProfileMode::Gamescope,
            window_mode: WindowMode::CompositorFullscreen,
            force_grab_cursor: true,
            clipboard_sync: true,
            ..GameProfile::default()
        };
        let empty = NamedSetups::new();
        let setups = NamedSetups::from([("Working".into(), known_good.clone())]);
        Config::update_game_at(
            &path,
            100,
            known_good.clone(),
            Some((&original, &empty, &setups)),
        )
        .unwrap();
        let mut disabled = known_good.clone();
        disabled.profile = ProfileMode::Default;
        Config::update_game_at(
            &path,
            100,
            disabled.clone(),
            Some((&known_good, &setups, &setups)),
        )
        .unwrap();
        let loaded = Config::load_from(&path).unwrap();
        assert_eq!(loaded.profile_for(100), disabled);
        assert_eq!(loaded.setups_for(100), setups);
        assert!(loaded.setups_for(200).is_empty());
        assert!(
            Config::update_game_at(
                &path,
                100,
                original.clone(),
                Some((&known_good, &setups, &empty))
            )
            .is_err()
        );
        Config::update_game_at(
            &path,
            100,
            disabled.clone(),
            Some((&disabled, &setups, &empty)),
        )
        .unwrap();
        let loaded = Config::load_from(&path).unwrap();
        assert_eq!(loaded.profile_for(100), disabled);
        assert!(loaded.setups_for(100).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn setup_summary_reports_only_applicable_changes() {
        let mut profile = GameProfile {
            profile: ProfileMode::Gamescope,
            resolution: ResolutionMode::Adaptive,
            adaptive_percent: 75,
            adaptive_max_width: Some(1920),
            window_mode: WindowMode::CompositorFullscreen,
            force_grab_cursor: true,
            force_windows_fullscreen: false,
            fsr: true,
            ..GameProfile::default()
        };
        let summary = profile.setup_summary();
        assert!(summary.contains("Adaptive 75%, max width 1920"));
        assert!(summary.contains("Compositor fullscreen"));
        assert!(summary.contains("Force game windows fullscreen: Off"));
        assert!(summary.contains("Force cursor grab: On"));
        assert!(summary.contains("Scaling filter: FSR"));
        assert!(!summary.contains("GameMode"));
        profile.profile = ProfileMode::Default;
        let summary = profile.setup_summary();
        assert!(summary.contains("retained but inactive"));
        assert!(!summary.contains("Adaptive"));
    }

    #[test]
    fn legacy_config_has_no_named_setups() {
        let loaded = Config::parse(
            Path::new("config.toml"),
            "schema_version = 1\n[games.100]\nprofile = \"gamescope\"\n",
        )
        .unwrap();
        assert_eq!(loaded.profile_for(100).profile, ProfileMode::Gamescope);
        assert!(loaded.setups_for(100).is_empty());
        assert!(validate_setup_name(" good ").is_err());
        assert!(validate_setup_name("bad\nname").is_err());
        assert!(validate_setup_name("Dock / FSR").is_ok());
    }

    #[test]
    fn invalid_file_survives_failed_update() {
        let dir = test_dir();
        let path = dir.join("config.toml");
        fs::write(&path, "broken = [").unwrap();
        let original = fs::read(&path).unwrap();
        assert!(Config::update_profile_at(&path, 100, GameProfile::default()).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_updates_preserve_different_games() {
        let dir = test_dir();
        let path = dir.join("config.toml");
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                thread::spawn(move || {
                    let profile = GameProfile {
                        profile: ProfileMode::Gamescope,
                        ..GameProfile::default()
                    };
                    Config::update_profile_at(&path, i, profile).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(Config::load_from(&path).unwrap().games.len(), 8);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn xdg_rejects_relative_paths() {
        let home = Some(OsString::from("/home/test"));
        assert_eq!(
            xdg_dir(Some(OsString::from("relative")), home.clone(), ".config").unwrap(),
            PathBuf::from("/home/test/.config")
        );
        assert_eq!(
            xdg_dir(Some(OsString::from("/absolute")), home, ".config").unwrap(),
            PathBuf::from("/absolute")
        );
    }

    #[test]
    fn custom_requires_single_placeholder() {
        assert!(parse_custom_template("gamescope -- {command}").is_ok());
        assert!(parse_custom_template("gamescope -- {command} {command}").is_err());
        assert!(parse_custom_template("gamescope -- '{command}").is_err());
        assert!(parse_custom_template("echo prefix{command}").is_err());
    }
}

#[cfg(test)]
mod adaptive_tests {
    use super::*;

    #[test]
    fn scales_monitors_and_preserves_aspect() {
        assert_eq!(adaptive_size((2560, 1440), 75, None).unwrap(), (1920, 1080));
        assert_eq!(adaptive_size((2880, 1800), 75, None).unwrap(), (2160, 1350));
        assert_eq!(
            adaptive_size((2880, 1800), 75, Some(1920)).unwrap(),
            (1920, 1200)
        );
        assert_eq!(
            adaptive_size((1920, 1080), 100, Some(2560)).unwrap(),
            (1920, 1080)
        );
        assert_eq!(adaptive_size((1440, 2560), 75, None).unwrap(), (1080, 1920));
    }

    #[test]
    fn resolves_input_and_output_for_both_monitors() {
        let profile = GameProfile {
            profile: ProfileMode::Gamescope,
            resolution: ResolutionMode::Adaptive,
            adaptive_percent: 75,
            adaptive_max_width: Some(1920),
            output_resolution: OutputResolution::ActiveMonitor,
            ..GameProfile::default()
        };
        assert_eq!(
            profile.resolve_sizes(Some((2560, 1440))).unwrap(),
            ResolvedSizes {
                game: Some((1920, 1080)),
                output: Some((2560, 1440))
            }
        );
        assert_eq!(
            profile.resolve_sizes(Some((2880, 1800))).unwrap(),
            ResolvedSizes {
                game: Some((1920, 1200)),
                output: Some((2880, 1800))
            }
        );
        assert!(profile.resolve_sizes(None).is_err());
        let profile = GameProfile {
            skip_gamescope: true,
            ..profile
        };
        assert!(!profile.requires_monitor());
        assert_eq!(
            profile.resolve_sizes(None).unwrap(),
            ResolvedSizes {
                game: None,
                output: None
            }
        );
    }

    #[test]
    fn rejects_invalid_adaptive_dimensions() {
        assert!(adaptive_size((0, 1440), 75, None).is_err());
        assert!(adaptive_size((2560, 1440), 0, None).is_err());
        assert!(adaptive_size((2560, 1440), 101, None).is_err());
        assert!(adaptive_size((2560, 1440), 75, Some(319)).is_err());
        assert!(adaptive_size((320, 320), 50, None).is_err());
        let (w, h) = adaptive_size((3440, 1440), 67, None).unwrap();
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn extra_arguments_are_typed_and_cannot_override_managed_options() {
        assert_eq!(
            parse_extra_gamescope_args("--sharpness=8 --force-composition --mouse-sensitivity 0.8")
                .unwrap(),
            vec![
                ("--sharpness", Some("8".into())),
                ("--force-composition", None),
                ("--mouse-sensitivity", Some("0.8".into()))
            ]
        );
        for invalid in [
            "--",
            "-w 1920",
            "--backend drm",
            "--sharpness 21",
            "--sharpness",
            "--sharpness 2 --fsr-sharpness 3",
            "--force-composition=1",
            "--mouse-sensitivity NaN",
            "--hide-cursor-delay 99999",
            "--force-composition;id",
            "--cursor /tmp/a",
        ] {
            assert!(parse_extra_gamescope_args(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn legacy_profiles_keep_their_defaults() {
        let profile: GameProfile = toml::from_str(
            r#"profile = "gamescope"
resolution = "custom"
width = 1920
height = 1080
"#,
        )
        .unwrap();
        assert_eq!(profile.resolution, ResolutionMode::Custom);
        assert_eq!(profile.window_mode, WindowMode::Fullscreen);
        assert_eq!(profile.adaptive_percent, 75);
        assert!(!profile.capture_output);
        assert!(!profile.clipboard_sync);
        assert!(profile.extra_gamescope_args.is_empty());
    }
}
