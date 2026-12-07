mod about;

use adw::prelude::*;
use gtk::gdk;
use std::cell::{Cell, RefCell};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use tileferry::config::{
    Config, GameProfile, GamescopeBackend, OutputResolution, ProfileMode, ResolutionMode,
    ScalingFilter,
};
use tileferry::runner::{LaunchRequest, LaunchState};
use tileferry::{compositor, diagnostics, runner, steam};

const APP_ID: &str = "io.github.h0ek.TileFerry";

fn steam_integration_command() -> Result<String, &'static str> {
    let adjacent = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("tileferry-run")));
    let installed = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".local/bin/tileferry-run"));
    let candidates = if about::managed_executable() {
        [installed, None]
    } else {
        [adjacent, installed]
    };
    let helper = candidates
        .into_iter()
        .flatten()
        .find(|path| {
            path.metadata()
                .is_ok_and(|entry| entry.is_file() && entry.permissions().mode() & 0o111 != 0)
        })
        .ok_or("Install tileferry-run next to the GUI or in ~/.local/bin to copy its path.")?;
    shell_quote_path(&helper).map(|path| format!("{path} -- %command%"))
}

fn shell_quote_path(path: &Path) -> Result<String, &'static str> {
    let text = path.to_str().ok_or("The helper path is not valid UTF-8")?;
    if text.contains(['\n', '\r']) {
        return Err("The helper path contains a line break");
    }
    Ok(format!("'{}'", text.replace("'", "'\\''")))
}

struct AppState {
    games: Vec<steam::SteamGame>,
    config: Config,
    config_error: Option<String>,
    latest_launch: Rc<Cell<u64>>,
}

fn main() -> gtk::glib::ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("tileferry {}", env!("CARGO_PKG_VERSION"));
        return gtk::glib::ExitCode::SUCCESS;
    }
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
        } else {
            build_ui(app);
        }
    });
    app.run()
}

fn build_ui(app: &adw::Application) {
    let (config, config_error) = match Config::load() {
        Ok(config) => (config, None),
        Err(error) => (Config::default(), Some(error.to_string())),
    };
    let state = Rc::new(RefCell::new(AppState {
        games: Vec::new(),
        config,
        config_error,
        latest_launch: Rc::new(Cell::new(0)),
    }));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("TileFerry")
        .icon_name(APP_ID)
        .default_width(980)
        .default_height(720)
        .build();

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = adw::HeaderBar::new();
    let title = gtk::Label::new(Some("TileFerry"));
    title.add_css_class("title");
    header.set_title_widget(Some(&title));
    let info = gtk::Button::from_icon_name("help-about-symbolic");
    info.set_tooltip_text(Some("About TileFerry"));
    let parent = window.downgrade();
    info.connect_clicked(move |_| {
        if let Some(parent) = parent.upgrade() {
            about::show(&parent);
        }
    });
    header.pack_end(&info);
    root.append(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);

    let target_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let target_icon = gtk::Image::from_icon_name("video-display-symbolic");
    target_icon.set_pixel_size(18);
    let monitor_label = gtk::Label::builder().xalign(0.0).hexpand(true).build();
    monitor_label.add_css_class("dim-label");
    monitor_label.set_text("Detecting the current launch target…");
    target_box.append(&target_icon);
    target_box.append(&monitor_label);
    content.append(&target_box);

    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Search installed Steam games"));
    search.set_hexpand(true);
    let refresh_button = gtk::Button::with_label("Refresh");
    toolbar.append(&search);
    toolbar.append(&refresh_button);
    content.append(&toolbar);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    content.append(&scrolled);

    let status = gtk::Label::builder().xalign(0.0).wrap(true).build();
    status.add_css_class("dim-label");
    if let Some(error) = &state.borrow().config_error {
        status.set_text(&format!(
            "Configuration cannot be loaded; saving disabled: {error}"
        ));
    }
    if let Ok(dir) = tileferry::config::state_dir() {
        status.set_tooltip_text(dir.join("tileferry.log").to_str());
    }
    content.append(&status);

    root.append(&content);
    window.set_content(Some(&root));

    render_games(&list, &search, &window, &status, state.clone());

    {
        let list = list.clone();
        let window = window.clone();
        let status = status.clone();
        let state = state.clone();
        search.connect_search_changed(move |search| {
            render_games(&list, search, &window, &status, state.clone());
        });
    }

    {
        let list = list.clone();
        let search = search.clone();
        let window = window.clone();
        let status = status.clone();
        let monitor_label = monitor_label.clone();
        let state = state.clone();
        let refresh = move |button: &gtk::Button| {
            button.set_sensitive(false);
            status.set_text("Scanning Steam libraries…");
            let button = button.downgrade();
            let list = list.downgrade();
            let search = search.downgrade();
            let window = window.downgrade();
            let status = status.downgrade();
            let monitor_label = monitor_label.downgrade();
            let state = state.clone();
            run_background(
                || {
                    let games = steam::scan_games()?;
                    Ok((games, launch_target_text()))
                },
                move |result| {
                    let (
                        Some(button),
                        Some(list),
                        Some(search),
                        Some(window),
                        Some(status),
                        Some(monitor_label),
                    ) = (
                        button.upgrade(),
                        list.upgrade(),
                        search.upgrade(),
                        window.upgrade(),
                        status.upgrade(),
                        monitor_label.upgrade(),
                    )
                    else {
                        return;
                    };
                    button.set_sensitive(true);
                    match result {
                        Ok((games, target)) => {
                            {
                                let mut state = state.borrow_mut();
                                state.games = games;
                                (state.config, state.config_error) = match Config::load() {
                                    Ok(config) => (config, None),
                                    Err(error) => (Config::default(), Some(error.to_string())),
                                };
                            }
                            monitor_label.set_text(&target);
                            if let Some(error) = &state.borrow().config_error {
                                status.set_text(&format!(
                                    "Configuration cannot be loaded; saving disabled: {error}"
                                ));
                            } else {
                                status.set_text("");
                            }
                            render_games(&list, &search, &window, &status, state);
                        }
                        Err(error) => status.set_text(&format!("Steam scan failed: {error}")),
                    }
                },
            );
        };
        refresh(&refresh_button);
        refresh_button.connect_clicked(refresh);
    }

    window.present();
}

fn render_games(
    list: &gtk::ListBox,
    search: &gtk::SearchEntry,
    parent: &adw::ApplicationWindow,
    status: &gtk::Label,
    state: Rc<RefCell<AppState>>,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    let query = search.text().to_string().to_lowercase();
    let games = state.borrow().games.clone();
    let mut shown = 0usize;

    for game in games {
        if !query.is_empty() && !game.name.to_lowercase().contains(&query) {
            continue;
        }
        shown += 1;
        let profile = state.borrow().config.profile_for(game.appid);
        let row = gtk::ListBoxRow::new();
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        line.set_margin_top(10);
        line.set_margin_bottom(10);
        line.set_margin_start(12);
        line.set_margin_end(12);

        let icon = game_icon(&game);
        line.append(&icon);

        let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text.set_hexpand(true);
        let name = gtk::Label::new(Some(&game.name));
        name.set_xalign(0.0);
        name.add_css_class("heading");
        let details = gtk::Label::new(Some(&format!(
            "{} · {} · {}",
            profile.profile.label(),
            resolution_summary(&profile),
            game.appid
        )));
        details.set_xalign(0.0);
        details.add_css_class("dim-label");
        text.append(&name);
        text.append(&details);

        let configure = gtk::Button::with_label("Configure");
        let play = gtk::Button::with_label("Play");
        play.add_css_class("suggested-action");

        {
            let parent = parent.clone();
            let list = list.clone();
            let search = search.clone();
            let status = status.clone();
            let state = state.clone();
            let game = game.clone();
            configure.connect_clicked(move |_| {
                open_config_window(&parent, &game, &list, &search, &status, state.clone());
            });
        }

        {
            let status = status.clone();
            let state = state.clone();
            let appid = game.appid;
            let game_name = game.name.clone();
            play.connect_clicked(move |_| {
                let state = state.borrow();
                let expect_helper = state.config.profile_for(appid).profile != ProfileMode::Default;
                start_launch(
                    appid,
                    &game_name,
                    &status,
                    &state.latest_launch,
                    expect_helper,
                );
            });
        }

        line.append(&text);
        line.append(&configure);
        line.append(&play);
        row.set_child(Some(&line));
        list.append(&row);
    }

    if shown == 0 {
        let empty = gtk::Label::new(Some("No installed Steam games found"));
        empty.set_margin_top(24);
        empty.set_margin_bottom(24);
        empty.add_css_class("dim-label");
        list.append(&empty);
    }
}

fn start_launch(
    appid: u32,
    name: &str,
    status: &gtk::Label,
    latest: &Rc<Cell<u64>>,
    expect_helper: bool,
) {
    let serial = latest.get().wrapping_add(1);
    latest.set(serial);
    status.set_text(&format!("{name} · Preparing Steam launch…"));
    let status = status.downgrade();
    let latest = latest.clone();
    let name = name.to_owned();
    run_background(
        move || {
            let request = expect_helper
                .then(compositor::active)
                .flatten()
                .map(|session| LaunchRequest::write(appid, session))
                .transpose()
                .map_err(|error| {
                    let reason = format!("Cannot prepare Steam request: {error}");
                    diagnostics::log(appid, &reason);
                    std::io::Error::other(reason)
                })?;
            let steam_result = steam::launch(appid).map_err(|error| {
                let reason = format!("Cannot run native Steam ({error})");
                if let Some(request) = &request {
                    let _ = request.cancel_if_pending(&reason);
                } else {
                    diagnostics::log(appid, &reason);
                }
                std::io::Error::other(reason)
            })?;
            diagnostics::log(appid, "Request sent to native Steam");
            Ok((request, steam_result))
        },
        move |result| {
            let Some(status) = status.upgrade().filter(|_| latest.get() == serial) else {
                return;
            };
            match result {
                Ok((request, steam_result)) => {
                    let detail = match &request {
                        Some(request) => request
                            .target
                            .as_ref()
                            .map(|target| format!(" · {}", describe_target(target)))
                            .unwrap_or_default(),
                        None if expect_helper =>
                            " · No Sway or Hyprland IPC. The helper will pass through Steam’s command.".into(),
                        None => String::new(),
                    };
                    status.set_text(&format!("{name} · Request sent to Steam{detail}"));
                    watch_launch(appid, &name, &status, &latest, request, steam_result);
                }
                Err(error) => status.set_text(&format!("{name} · {error}")),
            }
        },
    );
}

fn watch_launch(
    appid: u32,
    name: &str,
    status: &gtk::Label,
    latest: &Rc<Cell<u64>>,
    request: Option<LaunchRequest>,
    steam_result: Receiver<std::io::Result<std::process::ExitStatus>>,
) {
    use gtk::glib::{self, ControlFlow};
    let serial = latest.get();
    let status = status.downgrade();
    let name = name.to_owned();
    let latest = latest.clone();
    let started = Instant::now();
    let mut previous = LaunchState::Pending;
    let mut direct_at = None;
    glib::timeout_add_local(Duration::from_millis(300), move || {
        let Some(status) = status.upgrade().filter(|_| latest.get() == serial) else {
            return ControlFlow::Break;
        };
        let report = |message: &str| status.set_text(&format!("{name} · {message}"));
        let current = match request.as_ref().map(LaunchRequest::status).transpose() {
            Ok(Some(Some(state))) => state,
            Ok(None) => LaunchState::Pending,
            Ok(Some(None)) => return ControlFlow::Break,
            Err(error) => {
                report(&format!("Cannot read helper status ({error})"));
                return ControlFlow::Break;
            }
        };

        if let Ok(result) = steam_result.try_recv() {
            let failure = match result {
                Ok(exit) if !exit.success() => {
                    Some(format!("Steam launch request exited with {exit}"))
                }
                Err(error) => Some(format!("Cannot wait for Steam launch request ({error})")),
                _ => None,
            };
            if let Some(reason) = failure
                && current == LaunchState::Pending
            {
                if let Some(request) = &request {
                    if request.cancel_if_pending(&reason).unwrap_or(false) {
                        report(&reason);
                        return ControlFlow::Break;
                    }
                } else {
                    diagnostics::log(appid, &reason);
                    report(&reason);
                    return ControlFlow::Break;
                }
            }
            if request.is_none() {
                return ControlFlow::Break;
            }
        }

        if current != previous {
            match &current {
                LaunchState::Pending => {}
                LaunchState::Confirmed => report("Helper confirmed the request"),
                LaunchState::Passthrough => {
                    report(
                        "Helper confirmed the request and is passing it to Steam’s game command",
                    );
                    direct_at = Some(Instant::now());
                }
                LaunchState::WrapperStarted => report("Helper confirmed and started the wrapper"),
                LaunchState::Finished => {
                    report("Helper confirmed the request and the wrapper exited successfully");
                    return ControlFlow::Break;
                }
                LaunchState::Failed(reason) => {
                    report(&format!("Helper reported an error. {reason}"));
                    return ControlFlow::Break;
                }
            }
            previous = current;
        }

        if started.elapsed() >= runner::ACK_TIMEOUT {
            match (&request, &previous) {
                (Some(request), LaunchState::Pending) => {
                    let reason = "No helper confirmation. For TileFerry profiles, check the tileferry-run path in Steam Launch Options.";
                    match request.cancel_if_pending(reason) {
                        Ok(true) => {
                            report(reason);
                            return ControlFlow::Break;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            report(&format!("{reason} ({error})"));
                            return ControlFlow::Break;
                        }
                    }
                }
                (_, LaunchState::Confirmed) => {
                    report(
                        "Helper confirmed the request. Still waiting for the wrapper. See tileferry.log for details.",
                    );
                }
                (None, _) => return ControlFlow::Break,
                _ => {}
            }
        }
        if direct_at.is_some_and(|time| time.elapsed() >= Duration::from_secs(2)) {
            return ControlFlow::Break;
        }
        ControlFlow::Continue
    });
}

fn open_config_window(
    parent: &adw::ApplicationWindow,
    game: &steam::SteamGame,
    list: &gtk::ListBox,
    search: &gtk::SearchEntry,
    status: &gtk::Label,
    state: Rc<RefCell<AppState>>,
) {
    let current = state.borrow().config.profile_for(game.appid);
    let window = gtk::Window::builder()
        .title(format!("Configure {}", game.name))
        .transient_for(parent)
        .modal(true)
        .default_width(560)
        .default_height(600)
        .build();

    let header = gtk::HeaderBar::new();
    header.set_show_title_buttons(false);
    header.set_title_widget(Some(&adw::WindowTitle::new(&game.name, "")));
    window.set_titlebar(Some(&header));

    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);

    root.append(&section_heading("Launch settings"));
    let profile = gtk::DropDown::from_strings(&[
        "Steam default",
        "Gamescope",
        "Gamescope + legacy Unity",
        "Custom command",
    ]);
    profile.set_selected(current.profile.index());
    root.append(&labelled("Launch mode", &profile));

    let resolution = gtk::DropDown::from_strings(&["Active monitor", "Custom"]);
    resolution.set_selected(current.resolution.index());
    let resolution_row = labelled("Game resolution", &resolution);
    root.append(&resolution_row);
    let (dimensions, width, height) = dimension_entries(current.width, current.height);
    root.append(&dimensions);

    let gamescope = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let filters = [
        ("Gamescope default", false, ScalingFilter::Auto),
        ("FSR", true, ScalingFilter::Auto),
        ("Linear", false, ScalingFilter::Linear),
        ("Nearest", false, ScalingFilter::Nearest),
        ("NIS", false, ScalingFilter::Nis),
        ("Pixel", false, ScalingFilter::Pixel),
    ];
    let filter = gtk::DropDown::from_strings(&filters.map(|(label, _, _)| label));
    let selected_filter = filters.iter().position(|(_, fsr, filter)| {
        *fsr == current.fsr && (*fsr || *filter == current.scaling_filter)
    });
    filter.set_selected(selected_filter.unwrap_or_default() as u32);
    gamescope.append(&labelled("Scaling filter", &filter));
    let mangoapp = check("Show MangoHud overlay", current.mangoapp);
    let gamemode = check("Enable GameMode", current.gamemode);
    gamescope.append(&mangoapp);
    gamescope.append(&gamemode);

    let skip_gamescope = check("Launch without Gamescope", current.skip_gamescope);
    skip_gamescope.set_visible(current.profile.uses_gamescope());
    let advanced = gtk::Expander::new(Some("Advanced Gamescope settings"));
    let advanced_options = gtk::Box::new(gtk::Orientation::Vertical, 8);
    advanced_options.set_margin_top(8);
    let output_resolution =
        gtk::DropDown::from_strings(&["Match game", "Active monitor", "Custom"]);
    output_resolution.set_selected(current.output_resolution.index());
    advanced_options.append(&labelled("Output resolution", &output_resolution));
    let (output_dims, output_width, output_height) =
        dimension_entries(current.output_width, current.output_height);
    output_dims.set_visible(current.output_resolution == OutputResolution::Custom);
    output_resolution.connect_selected_notify({
        let output_dims = output_dims.clone();
        move |selection| {
            output_dims.set_visible(selection.selected() == OutputResolution::Custom.index())
        }
    });
    advanced_options.append(&output_dims);

    let fullscreen = check(
        "Force game windows fullscreen",
        current.force_windows_fullscreen,
    );
    let grab = check("Force cursor grab", current.force_grab_cursor);
    let fps = number_entry("Gamescope default", current.fps_limit);
    advanced_options.append(&labelled("Nested refresh (Hz)", &fps));
    let backend = gtk::DropDown::from_strings(&["Automatic", "Wayland", "SDL"]);
    backend.set_selected(
        GamescopeBackend::ALL
            .iter()
            .position(|item| *item == current.gamescope_backend)
            .unwrap() as u32,
    );
    let gpu = gtk::Entry::builder()
        .text(&current.vulkan_device)
        .placeholder_text("Automatic · vendor:device")
        .build();
    advanced_options.append(&labelled("Backend", &backend));
    advanced_options.append(&labelled("Gamescope Vulkan device", &gpu));
    advanced_options.append(&hint(
        "The Vulkan device setting selects Gamescope’s compositor GPU.",
    ));
    for toggle in [&fullscreen, &grab] {
        advanced_options.append(toggle);
    }
    advanced.set_child(Some(&advanced_options));
    advanced.set_visible(current.profile.uses_gamescope());
    gamescope.set_visible(current.profile.uses_gamescope());
    root.append(&gamescope);

    let custom = gtk::Entry::new();
    custom.set_text(&current.custom_template);
    custom.set_placeholder_text(Some("gamescope -f -- {command}"));
    let custom_box = labelled("Custom template", &custom);
    custom_box.append(&hint(
        "Use one standalone {command}. {width} and {height} are optional.",
    ));
    custom_box.set_visible(current.profile == ProfileMode::Custom);
    root.append(&custom_box);

    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    root.append(&section_heading("Steam Launch Options"));
    let steam_default = hint("Steam default uses the game’s current Steam Launch Options.");
    root.append(&steam_default);
    let steam_setup = gtk::Box::new(gtk::Orientation::Vertical, 8);
    steam_setup.append(&hint(
        "In Steam, open the game’s Properties and paste this into Launch Options.",
    ));
    match steam_integration_command() {
        Ok(command) => {
            let setup_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let field = gtk::Entry::builder()
                .text(&command)
                .editable(false)
                .hexpand(true)
                .build();
            let copy = gtk::Button::with_label("Copy Steam command");
            copy.connect_clicked(move |button| {
                button.clipboard().set_text(&command);
                button.set_label("Copied");
            });
            setup_row.append(&field);
            setup_row.append(&copy);
            steam_setup.append(&setup_row);
        }
        Err(error) => steam_setup.append(&hint(error)),
    }
    root.append(&steam_setup);
    root.append(&advanced);

    let standalone = gtk::Expander::new(Some("Standalone Steam command"));
    let standalone_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    standalone_box.set_margin_top(8);
    standalone_box.append(&hint(
        "Preview the current settings as a fixed Steam Launch Options line. To use it, replace the helper line and launch from Steam. TileFerry’s automatic workspace placement and launch diagnostics require the helper.",
    ));
    let preview_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let preview = gtk::Button::with_label("Preview resolved command");
    let copy_preview = gtk::Button::with_label("Copy command");
    preview_actions.append(&preview);
    preview_actions.append(&copy_preview);
    standalone_box.append(&preview_actions);
    let preview_output = gtk::Label::builder()
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .build();
    preview_output.add_css_class("monospace");
    standalone_box.append(&preview_output);
    standalone.set_child(Some(&standalone_box));
    root.append(&standalone);

    let non_default = current.profile != ProfileMode::Default;
    resolution_row.set_visible(non_default);
    steam_setup.set_visible(non_default);
    steam_default.set_visible(!non_default);
    dimensions.set_visible(non_default && current.resolution == ResolutionMode::Custom);
    {
        let dimensions = dimensions.clone();
        resolution.connect_selected_notify(move |resolution| {
            dimensions.set_visible(resolution.selected() == ResolutionMode::Custom.index());
        });
    }
    {
        let resolution = resolution.clone();
        let gamescope = gamescope.clone();
        let skip_gamescope = skip_gamescope.clone();
        profile.connect_selected_notify(move |profile| {
            let mode = ProfileMode::from_index(profile.selected());
            let non_default = mode != ProfileMode::Default;
            resolution_row.set_visible(non_default);
            dimensions.set_visible(
                non_default && resolution.selected() == ResolutionMode::Custom.index(),
            );
            steam_setup.set_visible(non_default);
            steam_default.set_visible(!non_default);
            gamescope.set_visible(mode.uses_gamescope());
            advanced.set_visible(mode.uses_gamescope());
            skip_gamescope.set_visible(mode.uses_gamescope());
            custom_box.set_visible(mode == ProfileMode::Custom);
        });
    }

    let tools = gtk::Expander::new(Some("Troubleshooting"));
    tools.set_expanded(current.profile.uses_gamescope() && current.skip_gamescope);
    let tool_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let actions = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(2)
        .column_spacing(6)
        .row_spacing(6)
        .build();
    let last = gtk::Button::with_label("Last launch command");
    let log = gtk::Button::with_label("Launch log");
    let report = gtk::Button::with_label("Environment report");
    for button in [&last, &log, &report] {
        actions.insert(button, -1);
    }
    let output = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::Char)
        .build();
    let output_scroll = gtk::ScrolledWindow::builder()
        .min_content_height(110)
        .max_content_height(150)
        .propagate_natural_height(true)
        .child(&output)
        .build();
    let copy = gtk::Button::with_label("Copy output");
    copy.set_halign(gtk::Align::Start);
    copy.set_sensitive(false);
    let buffer = output.buffer();
    copy.connect_clicked({
        let buffer = buffer.clone();
        move |button| {
            button.clipboard().set_text(&buffer.text(
                &buffer.start_iter(),
                &buffer.end_iter(),
                false,
            ));
        }
    });
    tool_box.set_margin_top(8);
    tool_box.append(&hint(
        "Review launch logs and arguments before sharing them.",
    ));
    tool_box.append(&actions);
    tool_box.append(&output_scroll);
    tool_box.append(&copy);
    tool_box.prepend(&skip_gamescope);
    tools.set_child(Some(&tool_box));
    root.append(&tools);

    let read_profile = Rc::new(move || -> Result<GameProfile, String> {
        let mode = ProfileMode::from_index(profile.selected());
        let mut new_profile = GameProfile {
            profile: mode,
            ..GameProfile::default()
        };
        if mode != ProfileMode::Default {
            new_profile.resolution = ResolutionMode::from_index(resolution.selected());
            if new_profile.resolution == ResolutionMode::Custom {
                new_profile.width = width.text().trim().parse().ok();
                new_profile.height = height.text().trim().parse().ok();
            }
        }
        if mode.uses_gamescope() {
            new_profile.output_resolution =
                OutputResolution::from_index(output_resolution.selected());
            if new_profile.output_resolution == OutputResolution::Custom {
                new_profile.output_width = output_width.text().trim().parse().ok();
                new_profile.output_height = output_height.text().trim().parse().ok();
            }
            new_profile.force_windows_fullscreen = fullscreen.is_active();
            new_profile.force_grab_cursor = grab.is_active();
            let (_, fsr, scaling_filter) = filters[filter.selected() as usize];
            new_profile.fsr = fsr;
            new_profile.mangoapp = mangoapp.is_active();
            new_profile.skip_gamescope = skip_gamescope.is_active();
            new_profile.gamemode = gamemode.is_active();
            new_profile.gamescope_backend = GamescopeBackend::ALL[backend.selected() as usize];
            new_profile.scaling_filter = scaling_filter;
            new_profile.vulkan_device = gpu.text().trim().to_ascii_lowercase();
            let text = fps.text();
            if !text.trim().is_empty() {
                let Ok(limit) = text.trim().parse::<u32>() else {
                    return Err("Nested refresh rate must be between 1 and 1000".into());
                };
                new_profile.fps_limit = Some(limit);
            }
        }
        if mode == ProfileMode::Custom {
            new_profile.custom_template = custom.text().to_string();
        }
        new_profile.validate().map_err(|error| error.to_string())?;
        Ok(new_profile)
    });

    let show = {
        let actions = actions.clone();
        move |work: Box<dyn FnOnce() -> std::io::Result<String> + Send>| {
            actions.set_sensitive(false);
            copy.set_sensitive(false);
            buffer.set_text("Reading…");
            let actions = actions.downgrade();
            let copy = copy.downgrade();
            let buffer = buffer.downgrade();
            run_background(work, move |result| {
                if let (Some(actions), Some(copy), Some(buffer)) =
                    (actions.upgrade(), copy.upgrade(), buffer.upgrade())
                {
                    actions.set_sensitive(true);
                    match result {
                        Ok(text) if text.is_empty() => buffer.set_text("No entries yet."),
                        Ok(text) => {
                            buffer.set_text(&text);
                            copy.set_sensitive(true);
                        }
                        Err(error) => buffer.set_text(&error),
                    }
                }
            });
        }
    };
    let appid = game.appid;
    for (action, should_copy) in [(&preview, false), (&copy_preview, true)] {
        let preview = preview.downgrade();
        let copy = copy_preview.downgrade();
        let output = preview_output.downgrade();
        let read_profile = read_profile.clone();
        action.connect_clicked(move |_| {
            let (Some(preview), Some(copy), Some(output)) =
                (preview.upgrade(), copy.upgrade(), output.upgrade())
            else {
                return;
            };
            let profile = read_profile();
            preview.set_sensitive(false);
            copy.set_sensitive(false);
            output.set_text("Resolving the current settings…");
            let (preview, copy, output) =
                (preview.downgrade(), copy.downgrade(), output.downgrade());
            run_background(
                move || runner::command_preview(&profile.map_err(std::io::Error::other)?),
                move |result| {
                    if let (Some(preview), Some(copy), Some(output)) =
                        (preview.upgrade(), copy.upgrade(), output.upgrade())
                    {
                        preview.set_sensitive(true);
                        copy.set_sensitive(true);
                        if should_copy && let Ok(text) = &result {
                            copy.clipboard().set_text(text);
                        }
                        output.set_text(&result.unwrap_or_else(|error| error));
                    }
                },
            );
        });
    }
    last.connect_clicked({
        let show = show.clone();
        move |_| show(Box::new(move || diagnostics::last_command(appid)))
    });
    log.connect_clicked({
        let show = show.clone();
        move |_| show(Box::new(move || diagnostics::launch_log(appid)))
    });
    report.connect_clicked(move |_| show(Box::new(|| Ok(diagnostics::environment_report()))));

    let error_label = gtk::Label::builder().xalign(0.0).wrap(true).build();
    error_label.add_css_class("error");
    error_label.set_visible(false);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&save);

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&root)
        .build();
    let footer = gtk::Box::new(gtk::Orientation::Vertical, 8);
    footer.set_margin_top(12);
    footer.set_margin_bottom(12);
    footer.set_margin_start(16);
    footer.set_margin_end(16);
    footer.append(&error_label);
    footer.append(&buttons);
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    layout.append(&scrolled);
    layout.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    layout.append(&footer);
    window.set_child(Some(&layout));

    {
        let window = window.clone();
        cancel.connect_clicked(move |_| window.close());
    }

    {
        let window = window.clone();
        let list = list.clone();
        let search = search.clone();
        let parent = parent.clone();
        let status = status.clone();
        let state = state.clone();
        let appid = game.appid;
        save.connect_clicked(move |_| {
            let show_error = |message: &str| {
                error_label.set_text(message);
                error_label.set_visible(true);
            };
            let new_profile = match read_profile() {
                Ok(profile) => profile,
                Err(error) => {
                    show_error(&error);
                    return;
                }
            };
            if let Some(error) = state.borrow().config_error.as_ref() {
                show_error(&format!("Cannot save while config is invalid: {error}"));
                return;
            }
            match Config::update_profile(appid, new_profile) {
                Ok(updated) => state.borrow_mut().config = updated,
                Err(error) => {
                    show_error(&format!("Cannot save config: {error}"));
                    return;
                }
            }

            status.set_text("Profile saved");
            render_games(&list, &search, &parent, &status, state.clone());
            window.close();
        });
    }

    window.present();
}

fn run_background<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
    done: impl FnOnce(Result<T, String>) + 'static,
) {
    use gtk::glib::{self, ControlFlow};
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work().map_err(|error| error.to_string()));
    });
    let mut done = Some(done);
    glib::timeout_add_local(Duration::from_millis(50), move || {
        use std::sync::mpsc::TryRecvError;
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return ControlFlow::Continue,
            Err(TryRecvError::Disconnected) => Err("Background task stopped".into()),
        };
        done.take().unwrap()(result);
        ControlFlow::Break
    });
}

fn game_icon(game: &steam::SteamGame) -> gtk::Image {
    let image = if let Some(path) = game.icon.as_ref() {
        gtk::Image::from_file(path)
    } else {
        let icon_name = format!("steam_icon_{}", game.appid);
        match gdk::Display::default() {
            Some(display) if gtk::IconTheme::for_display(&display).has_icon(&icon_name) => {
                gtk::Image::from_icon_name(&icon_name)
            }
            _ => gtk::Image::from_icon_name("applications-games-symbolic"),
        }
    };
    image.set_pixel_size(48);
    image.set_size_request(52, 52);
    image.set_valign(gtk::Align::Center);
    image
}

fn resolution_summary(profile: &GameProfile) -> String {
    if profile.profile == ProfileMode::Default {
        return "Steam default".to_string();
    }
    match profile.resolution {
        ResolutionMode::ActiveMonitor => "Active monitor".to_string(),
        ResolutionMode::Custom => match (profile.width, profile.height) {
            (Some(width), Some(height)) => format!("{width}×{height}"),
            _ => "Custom resolution".to_string(),
        },
    }
}

fn section_heading(title: &str) -> gtk::Label {
    let label = gtk::Label::builder().label(title).xalign(0.0).build();
    label.add_css_class("heading");
    label
}

fn labelled(label: &str, widget: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let label = gtk::Label::builder().label(label).xalign(0.0).build();
    row.append(&label);
    row.append(widget);
    row
}

fn hint(text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .build();
    label.add_css_class("dim-label");
    label
}

fn check(label: &str, active: bool) -> gtk::CheckButton {
    gtk::CheckButton::builder()
        .label(label)
        .active(active)
        .build()
}

fn number_entry(placeholder: &str, value: Option<u32>) -> gtk::Entry {
    let entry = gtk::Entry::builder()
        .placeholder_text(placeholder)
        .input_purpose(gtk::InputPurpose::Digits)
        .hexpand(true)
        .build();
    if let Some(value) = value {
        entry.set_text(&value.to_string());
    }
    entry
}

fn dimension_entries(
    width: Option<u32>,
    height: Option<u32>,
) -> (gtk::Box, gtk::Entry, gtk::Entry) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let width = number_entry("Width", width);
    let height = number_entry("Height", height);
    row.append(&width);
    row.append(&height);
    (row, width, height)
}

fn describe_target(target: &compositor::Target) -> String {
    let mut text = target.monitor.clone();
    if let Some((width, height)) = target.size {
        text.push_str(&format!(" · {width}×{height}"));
    }
    if let Some(workspace) = &target.workspace {
        text.push_str(&format!(" · workspace {}", workspace.name));
    }
    text
}

fn launch_target_text() -> String {
    let Some(session) = compositor::active() else {
        return "No active Sway or Hyprland IPC session · Steam launches normally".into();
    };
    match session.focused_target() {
        Ok(target) => format!("{} · {}", session.label(), describe_target(&target)),
        Err(error) => format!("{} · Focused target unavailable ({error})", session.label()),
    }
}
