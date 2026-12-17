mod about;
mod launch_buttons;
mod tray;

use adw::prelude::*;
use gtk::gdk;
use launch_buttons::LaunchButtons;
use std::cell::{Cell, RefCell};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use tileferry::config::ApplicationSettings;
use tileferry::config::{
    Config, GameProfile, GamescopeBackend, MAX_SETUPS, NamedSetups, OutputResolution, ProfileMode,
    ResolutionMode, ScalingFilter, ScalingMode, WindowMode, validate_setup_name,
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
    launch_buttons: Rc<LaunchButtons>,
    tray: Rc<tray::Tray>,
}

fn main() -> gtk::glib::ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("tileferry {}", env!("CARGO_PKG_VERSION"));
        return gtk::glib::ExitCode::SUCCESS;
    }
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(|app| {
        if app
            .windows()
            .iter()
            .any(|window| window.is::<adw::ApplicationWindow>())
        {
            app.activate_action("show", None);
        } else {
            build_ui(app);
        }
    });
    let code = app.run();
    drop(app);
    if let Some(executable) = RESTART.with(|pending| pending.borrow_mut().take()) {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new(executable).exec();
        eprintln!("Cannot restart TileFerry: {error}");
        return gtk::glib::ExitCode::FAILURE;
    }
    code
}

thread_local! {
    static RESTART: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn restart_after_exit(executable: PathBuf) -> std::io::Result<()> {
    let app = gtk::gio::Application::default()
        .ok_or_else(|| std::io::Error::other("TileFerry application is unavailable"))?;
    RESTART.with(|pending| pending.replace(Some(executable)));
    app.quit();
    Ok(())
}

fn build_ui(app: &adw::Application) {
    let (config, config_error) = match Config::load() {
        Ok(config) => (config, None),
        Err(error) => (Config::default(), Some(error.to_string())),
    };
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("TileFerry")
        .icon_name(APP_ID)
        .default_width(980)
        .default_height(720)
        .build();

    let tray = tray::Tray::new(&window, config.application);
    let state = Rc::new(RefCell::new(AppState {
        games: Vec::new(),
        config,
        config_error,
        latest_launch: Rc::new(Cell::new(0)),
        launch_buttons: Rc::new(LaunchButtons::default()),
        tray: tray.clone(),
    }));

    let show_action = gtk::gio::SimpleAction::new("show", None);
    show_action.connect_activate({
        let tray = tray.clone();
        move |_, _| tray.show()
    });
    app.add_action(&show_action);
    let settings_action = gtk::gio::SimpleAction::new("settings", None);
    settings_action.connect_activate({
        let parent = window.downgrade();
        let state = state.clone();
        move |_, _| {
            if let Some(parent) = parent.upgrade() {
                state.borrow().tray.show();
                open_settings(&parent, state.clone());
            }
        }
    });
    app.add_action(&settings_action);
    window.connect_close_request({
        let tray = tray.clone();
        move |_| {
            if tray.close_to_tray() {
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        }
    });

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
    let settings = gtk::Button::from_icon_name("emblem-system-symbolic");
    settings.set_tooltip_text(Some("Settings"));
    settings.set_action_name(Some("app.settings"));
    header.pack_end(&settings);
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
                                state.tray.set_settings(state.config.application);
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
    tray.start();
}

fn render_games(
    list: &gtk::ListBox,
    search: &gtk::SearchEntry,
    parent: &adw::ApplicationWindow,
    status: &gtk::Label,
    state: Rc<RefCell<AppState>>,
) {
    let launch_buttons = state.borrow().launch_buttons.clone();
    launch_buttons.clear_buttons();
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
        play.set_size_request(128, -1);
        launch_buttons.bind(game.appid, &play);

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
                    state.tray.clone(),
                    state.launch_buttons.clone(),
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
    tray: Rc<tray::Tray>,
    launch_buttons: Rc<LaunchButtons>,
) {
    if !launch_buttons.begin(appid) {
        return;
    }
    let serial = latest.get().wrapping_add(1);
    latest.set(serial);
    status.set_text(&format!("{name} · Preparing Steam launch…"));
    let status = status.downgrade();
    let latest = latest.clone();
    let name = name.to_owned();
    let settings = tray.settings();
    let require_helper = expect_helper || settings.hide_on_launch;
    run_background(
        move || {
            let request = match compositor::active()
                .map(|session| LaunchRequest::write(appid, session))
                .transpose()
            {
                Ok(request) => request,
                Err(error) => {
                    let reason = format!("Cannot prepare Steam request: {error}");
                    diagnostics::log(appid, &reason);
                    if require_helper || error.kind() == std::io::ErrorKind::AlreadyExists {
                        return Err(std::io::Error::other(reason));
                    }
                    None
                }
            };
            let steam_result = steam::launch(appid, settings.silent_steam).map_err(|error| {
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
        move |result| match result {
            Ok((request, steam_result)) => {
                let detail = match &request {
                    Some(request) => request
                        .target
                        .as_ref()
                        .map(|target| format!(" · {}", describe_target(target)))
                        .unwrap_or_default(),
                    None => " · No helper request; game status unavailable.".into(),
                };
                if latest.get() == serial
                    && let Some(status) = status.upgrade()
                {
                    status.set_text(&format!("{name} · Request sent to Steam{detail}"));
                }
                watch_launch(LaunchWatch {
                    appid,
                    serial,
                    name,
                    status,
                    latest,
                    request,
                    steam_result,
                    tray,
                    launch_buttons,
                    require_helper,
                });
            }
            Err(error) => {
                launch_buttons.finish(appid, Some(&error));
                if latest.get() == serial
                    && let Some(status) = status.upgrade()
                {
                    status.set_text(&format!("{name} · {error}"));
                }
            }
        },
    );
}

struct LaunchWatch {
    appid: u32,
    serial: u64,
    name: String,
    status: gtk::glib::WeakRef<gtk::Label>,
    latest: Rc<Cell<u64>>,
    request: Option<LaunchRequest>,
    steam_result: Receiver<std::io::Result<std::process::ExitStatus>>,
    tray: Rc<tray::Tray>,
    launch_buttons: Rc<LaunchButtons>,
    require_helper: bool,
}

fn watch_launch(watch: LaunchWatch) {
    use gtk::glib::{self, ControlFlow};
    let LaunchWatch {
        appid,
        serial,
        name,
        status,
        latest,
        request,
        steam_result,
        tray,
        launch_buttons,
        require_helper,
    } = watch;
    let started = Instant::now();
    let mut previous = LaunchState::Pending;
    let mut confirmed_at = None;
    glib::timeout_add_local(Duration::from_millis(300), move || {
        let report = |message: &str| {
            if latest.get() == serial
                && let Some(status) = status.upgrade()
            {
                status.set_text(&format!("{name} · {message}"));
            }
        };
        let finish = |error: Option<&str>| {
            launch_buttons.finish(appid, error);
            tray.game_finished(serial, error.is_some());
            ControlFlow::Break
        };
        let fail = |reason: &str| {
            diagnostics::log(appid, reason);
            report(reason);
            finish(Some(reason))
        };
        let untracked = |reason: &str| {
            report(reason);
            launch_buttons.untracked(appid, reason);
            tray.game_finished(serial, false);
            ControlFlow::Break
        };
        let current = match request.as_ref().map(LaunchRequest::status).transpose() {
            Ok(Some(Some(state))) => state,
            Ok(None) => LaunchState::Pending,
            Ok(Some(None)) => return fail("Launch request was replaced or removed"),
            Err(error) => return fail(&format!("Cannot read helper status ({error})")),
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
                    match request.cancel_if_pending(&reason) {
                        Ok(true) => {
                            report(&reason);
                            return finish(Some(&reason));
                        }
                        Ok(false) => {}
                        Err(error) => return fail(&format!("{reason} ({error})")),
                    }
                } else {
                    return fail(&reason);
                }
            }
        }

        if current != previous {
            match &current {
                LaunchState::Pending => {}
                LaunchState::Confirmed => {
                    confirmed_at = Some(Instant::now());
                    report("Helper confirmed the request. Waiting for the game command…");
                }
                LaunchState::Passthrough => {
                    return untracked(
                        "Older helper is passing through Steam’s game command; exit tracking unavailable.",
                    );
                }
                LaunchState::WrapperStarted => {
                    launch_buttons.running(appid);
                    report("Helper confirmed and started the game command");
                    tray.game_started(serial, &name);
                }
                LaunchState::Finished => {
                    report("Game command exited successfully");
                    return finish(None);
                }
                LaunchState::Failed(reason) => {
                    return fail(&format!("Helper reported an error. {reason}"));
                }
            }
            previous = current;
        }

        if request.is_none() && started.elapsed() >= Duration::from_secs(10) {
            return untracked(
                "Steam launch requested. Game status unavailable without the helper; check Steam before launching again.",
            );
        }

        if started.elapsed() >= runner::ACK_TIMEOUT
            && previous == LaunchState::Pending
            && let Some(request) = &request
        {
            let reason = "No helper confirmation. Check the tileferry-run path in Steam Launch Options. The game may still be running.";
            match request.cancel_if_pending(reason) {
                Ok(true) => {
                    if require_helper {
                        report(reason);
                        return finish(Some(reason));
                    }
                    return untracked(reason);
                }
                Ok(false) => {}
                Err(error) => return fail(&format!("{reason} ({error})")),
            }
        }

        if previous == LaunchState::Confirmed
            && confirmed_at.is_some_and(|time| time.elapsed() >= runner::ACK_TIMEOUT)
        {
            return fail(
                "Helper confirmed the request but game startup timed out. Check Steam before retrying; the helper may still be running.",
            );
        }
        ControlFlow::Continue
    });
}

fn open_settings(parent: &adw::ApplicationWindow, state: Rc<RefCell<AppState>>) {
    let (previous, config_error, available) = {
        let state = state.borrow();
        (
            state.config.application,
            state.config_error.clone(),
            state.tray.available(),
        )
    };
    let window = gtk::Window::builder()
        .title("TileFerry Settings")
        .transient_for(parent)
        .modal(true)
        .default_width(510)
        .resizable(false)
        .build();
    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(18);
    root.set_margin_bottom(18);
    root.set_margin_start(18);
    root.set_margin_end(18);
    root.append(&section_heading("Application behavior"));
    let hide = check("Hide to tray when playing", previous.hide_on_launch);
    hide.set_tooltip_text(Some(
        "Hide only after the TileFerry helper starts the game command.",
    ));
    let restore = check(
        "Restore window when the game exits",
        previous.restore_on_exit,
    );
    restore.set_tooltip_text(Some(
        "If disabled, the app stays in the tray after the last tracked game exits.",
    ));
    restore.set_sensitive(previous.hide_on_launch);
    hide.connect_toggled({
        let restore = restore.clone();
        move |button| restore.set_sensitive(button.is_active())
    });
    let close = check("Close to tray", previous.close_to_tray);
    close.set_tooltip_text(Some("Closing the window hides it while a tray host is available. Use Quit TileFerry in the tray menu to exit."));
    let start = check("Start TileFerry in tray", previous.start_in_tray);
    start.set_tooltip_text(Some(
        "Hide on the next launch only if a tray host accepts the icon.",
    ));
    for control in [&hide, &restore, &close, &start] {
        root.append(control);
    }
    let note = gtk::Label::builder().wrap(true).xalign(0.0).build();
    note.add_css_class("dim-label");
    note.set_text(if available {
        "System tray available. Game exit tracking requires tileferry-run in Steam Launch Options."
    } else {
        "No system tray host detected. TileFerry will remain visible until a host is available."
    });
    root.append(&note);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    root.append(&section_heading("Steam integration"));
    let silent = check("Launch Steam silently", previous.silent_steam);
    silent.set_tooltip_text(Some(
        "Pass -silent to Steam. An existing Steam window, login or update dialog may still appear.",
    ));
    root.append(&silent);
    let error = gtk::Label::builder().wrap(true).xalign(0.0).build();
    error.add_css_class("error");
    if let Some(message) = &config_error {
        error.set_text(message);
    }
    root.append(&error);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    save.set_sensitive(config_error.is_none());
    cancel.connect_clicked({
        let dialog = window.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        }
    });
    save.connect_clicked({
        let dialog = window.downgrade();
        move |_| {
            let settings = ApplicationSettings {
                hide_on_launch: hide.is_active(),
                restore_on_exit: restore.is_active(),
                close_to_tray: close.is_active(),
                silent_steam: silent.is_active(),
                start_in_tray: start.is_active(),
            };
            match Config::update_application(previous, settings) {
                Ok(config) => {
                    let mut state = state.borrow_mut();
                    state.tray.set_settings(settings);
                    state.config = config;
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.close();
                    }
                }
                Err(message) => error.set_text(&message.to_string()),
            }
        }
    });
    buttons.append(&cancel);
    buttons.append(&save);
    root.append(&buttons);
    window.set_child(Some(&root));
    window.present();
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
    let original_profile = current.clone();
    let original_setups = state.borrow().config.setups_for(game.appid);
    let setups = Rc::new(RefCell::new(original_setups.clone()));
    let window = gtk::Window::builder()
        .title(format!("Configure {}", game.name))
        .transient_for(parent)
        .modal(true)
        .default_width(680)
        .default_height(620)
        .build();

    let header = gtk::HeaderBar::new();
    header.set_show_title_buttons(false);
    header.set_title_widget(Some(&adw::WindowTitle::new(&game.name, "")));
    window.set_titlebar(Some(&header));

    let root = settings_page();
    let performance = settings_page();
    let input_page = settings_page();
    let steam_page = settings_page();
    let diagnostic_page = settings_page();
    let monitor_preview = hint("Detecting the focused monitor…");
    root.append(&monitor_preview);

    root.append(&section_heading("Launch settings"));
    let profile = gtk::DropDown::from_strings(&[
        "Steam default",
        "Gamescope",
        "Gamescope + legacy Unity",
        "Custom command",
    ]);
    profile.set_selected(current.profile.index());
    root.append(&setting_row(
        "Launch mode",
        &profile,
        "Choose Steam passthrough, Gamescope, legacy Unity or a custom argument template.",
    ));

    let resolution = gtk::DropDown::from_strings(&["Active monitor", "Custom", "Adaptive"]);
    resolution.set_selected(current.resolution.index());
    let resolution_row = setting_row(
        "Game resolution",
        &resolution,
        "Virtual game display. Active monitor uses physical pixels; Adaptive scales them; Custom sets a fixed size.",
    );
    root.append(&resolution_row);
    let (dimensions, width, height) = dimension_entries(current.width, current.height);
    let dimensions = setting_row(
        "Game size (px)",
        &dimensions,
        "Width and height of the virtual game display.",
    );
    root.append(&dimensions);
    let adaptive = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let adaptive_percent = gtk::SpinButton::with_range(50.0, 100.0, 1.0);
    adaptive_percent.set_value(f64::from(current.adaptive_percent));
    adaptive_percent.set_numeric(true);
    adaptive.append(&setting_row(
        "Resolution scale (%)",
        &adaptive_percent,
        "Percentage of physical monitor width and height, rounded down to even pixels.",
    ));
    let adaptive_max_width = number_entry("No maximum", current.adaptive_max_width);
    adaptive.append(&setting_row(
        "Maximum game width",
        &adaptive_max_width,
        "Optional width cap in pixels. Height follows the monitor aspect ratio.",
    ));
    let adaptive_hint = hint(
        "Adaptive resolution is calculated at launch. Set Output resolution to Active monitor for upscaling.",
    );
    adaptive.append(&adaptive_hint);
    root.append(&adaptive);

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
    filter.set_tooltip_text(Some("FSR and NIS sharpen spatial upscaling; Linear smooths, Nearest and Pixel retain sharp pixel edges."));
    let mangoapp = check("Show MangoHud overlay", current.mangoapp);
    let gamemode = check("Enable GameMode", current.gamemode);
    let performance_options = gtk::Box::new(gtk::Orientation::Vertical, 10);
    performance.append(&section_heading("Performance and overlay"));
    performance_options.append(&toggle_row(
        &gamemode,
        "Temporarily requests system performance optimizations. Requires gamemoderun.",
    ));
    performance_options.append(&toggle_row(
        &mangoapp,
        "Gamescope performance overlay. Requires MangoHud's mangoapp executable.",
    ));
    performance.append(&performance_options);

    let skip_gamescope = check("Launch without Gamescope", current.skip_gamescope);
    skip_gamescope.set_visible(current.profile.uses_gamescope());
    let capture_output = check("Capture wrapper output", current.capture_output);
    capture_output.set_visible(current.profile.uses_gamescope());
    capture_output.set_tooltip_text(Some(
        "Save bounded stdout/stderr logs for this game. Logs can contain private information.",
    ));
    let advanced_options = gtk::Box::new(gtk::Orientation::Vertical, 10);
    input_page.append(&section_heading("Window and input"));
    input_page.append(&advanced_options);
    let output_resolution =
        gtk::DropDown::from_strings(&["Match internal resolution", "Active monitor", "Custom"]);
    output_resolution.set_selected(current.output_resolution.index());
    gamescope.append(&setting_row("Output resolution", &output_resolution, "Gamescope output size. Match internal resolution uses TileFerry's game size, not the game's settings. Active monitor enables native-size output."));
    let (output_dims, output_width, output_height) =
        dimension_entries(current.output_width, current.output_height);
    let output_dims = setting_row(
        "Output size (px)",
        &output_dims,
        "Custom Gamescope output width and height.",
    );
    output_dims.set_visible(current.output_resolution == OutputResolution::Custom);
    output_resolution.connect_selected_notify({
        let output_dims = output_dims.clone();
        move |selection| {
            output_dims.set_visible(selection.selected() == OutputResolution::Custom.index())
        }
    });
    gamescope.append(&output_dims);
    gamescope.append(&setting_row("Scaling filter", &filter, "FSR/NIS sharpen upscaled 3D images; Linear smooths, Nearest and Pixel preserve sharp pixel edges."));
    let scaler = gtk::DropDown::from_strings(&["Automatic", "Fit", "Fill", "Stretch", "Integer"]);
    scaler.set_selected(
        ScalingMode::ALL
            .iter()
            .position(|mode| *mode == current.scaling_mode)
            .unwrap() as u32,
    );
    gamescope.append(&setting_row("Scaling mode", &scaler, "Fit preserves aspect ratio; Fill may crop; Stretch changes aspect; Integer uses whole-number scaling."));

    let fullscreen = check(
        "Force game windows fullscreen",
        current.force_windows_fullscreen,
    );
    let grab = check("Force cursor grab", current.force_grab_cursor);
    let clipboard_sync = check("Clipboard synchronization", current.clipboard_sync);
    let fps = number_entry("Gamescope default", current.fps_limit);
    performance_options.append(&setting_row(
        "Nested refresh (Hz)",
        &fps,
        "Virtual display refresh rate. Not a guaranteed FPS limit; blank uses Gamescope's default.",
    ));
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
    let window_mode = gtk::DropDown::from_strings(&[
        "Fullscreen",
        "Borderless",
        "Windowed",
        "Compositor fullscreen",
    ]);
    window_mode.set_selected(
        WindowMode::ALL
            .iter()
            .position(|mode| *mode == current.window_mode)
            .unwrap() as u32,
    );
    advanced_options.append(&setting_row(
        "Gamescope window",
        &window_mode,
        "Compositor fullscreen starts borderless and asks Sway or Lua-enabled Hyprland to fullscreen the matched window. Requires the TileFerry helper.",
    ));
    advanced_options.append(&toggle_row(
        &fullscreen,
        "Forces game windows inside Gamescope to match the virtual display.",
    ));
    advanced_options.append(&toggle_row(&grab, "Always use relative mouse mode. Some games or backends may hide the cursor when this is enabled."));
    advanced_options.append(&toggle_row(&clipboard_sync, "Share host Wayland clipboard text with this game while Gamescope runs. Requires wl-paste, xclip and the TileFerry helper. Copied passwords, tokens and other private text may become readable by the game. TileFerry never logs or saves clipboard contents."));
    let cursor_delay = number_entry("Gamescope default", current.cursor_hide_delay);
    advanced_options.append(&setting_row(
        "Cursor hide delay (ms)",
        &cursor_delay,
        "Delay before Gamescope hides an idle cursor. This does not fix pointer-lock bugs.",
    ));
    advanced_options.append(&section_heading("Compatibility"));
    advanced_options.append(&setting_row("Backend", &backend, "Automatic detection or explicit Wayland/SDL. Compatibility varies by driver and compositor."));
    performance_options.append(&setting_row(
        "Gamescope Vulkan device",
        &gpu,
        "Compositor GPU in vendor:device format, not the GPU selected by the game.",
    ));
    let extra_args = gtk::Entry::builder()
        .text(&current.extra_gamescope_args)
        .placeholder_text("--sharpness 8")
        .build();
    advanced_options.append(&setting_row("Additional arguments", &extra_args, "Only supported, non-conflicting options are accepted. Arguments are passed directly, without a shell."));
    advanced_options.append(&hint("Allowed: --sharpness, --nested-unfocused-refresh, --framerate-limit, --mouse-sensitivity, --force-composition, --adaptive-sync, --expose-wayland. Installed Gamescope must advertise each option."));
    let no_performance = hint("Performance options are available for Gamescope profiles.");
    let no_input = hint("Window and input options are available for Gamescope profiles.");
    performance.append(&no_performance);
    input_page.append(&no_input);
    let uses_gamescope = current.profile.uses_gamescope();
    advanced_options.set_visible(uses_gamescope);
    performance_options.set_visible(uses_gamescope);
    no_performance.set_visible(!uses_gamescope);
    no_input.set_visible(!uses_gamescope);
    gamescope.set_visible(current.profile.uses_gamescope());
    root.append(&gamescope);

    let custom = gtk::Entry::new();
    custom.set_text(&current.custom_template);
    custom.set_placeholder_text(Some("gamescope -f -- {command}"));
    let custom_box = setting_row(
        "Custom template",
        &custom,
        "Argument template with one standalone {command} and optional {width}/{height}. Not a shell script.",
    );
    let custom_hint = hint("Use one standalone {command}. {width} and {height} are optional.");
    let custom_group = gtk::Box::new(gtk::Orientation::Vertical, 6);
    custom_group.append(&custom_box);
    custom_group.append(&custom_hint);
    custom_group.set_visible(current.profile == ProfileMode::Custom);
    root.append(&custom_group);

    steam_page.append(&section_heading("Steam Launch Options"));
    let steam_default = hint("Steam default uses the game’s current Steam Launch Options.");
    steam_page.append(&steam_default);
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
    steam_page.append(&steam_setup);

    steam_page.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    steam_page.append(&section_heading("Standalone Steam command"));
    let standalone_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    standalone_box.append(&hint(
        "Preview the current settings as a fixed Steam Launch Options line. To use it, replace the helper line and launch from Steam. TileFerry’s automatic workspace placement, compositor fullscreen, clipboard synchronization and launch diagnostics require the helper.",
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
    steam_page.append(&standalone_box);

    let non_default = current.profile != ProfileMode::Default;
    resolution_row.set_visible(non_default);
    steam_setup.set_visible(non_default);
    steam_default.set_visible(!non_default);
    dimensions.set_visible(non_default && current.resolution == ResolutionMode::Custom);
    adaptive.set_visible(non_default && current.resolution == ResolutionMode::Adaptive);
    {
        let dimensions = dimensions.clone();
        let adaptive = adaptive.clone();
        let output_resolution = output_resolution.clone();
        let launch_mode = profile.downgrade();
        resolution.connect_selected_notify(move |resolution| {
            let mode = ResolutionMode::from_index(resolution.selected());
            let non_default = launch_mode
                .upgrade()
                .is_some_and(|mode| mode.selected() != ProfileMode::Default.index());
            dimensions.set_visible(non_default && mode == ResolutionMode::Custom);
            adaptive.set_visible(non_default && mode == ResolutionMode::Adaptive);
            if mode == ResolutionMode::Adaptive
                && output_resolution.selected() == OutputResolution::MatchGame.index()
            {
                output_resolution.set_selected(OutputResolution::ActiveMonitor.index());
            }
        });
    }
    {
        let resolution = resolution.clone();
        let gamescope = gamescope.clone();
        let skip_gamescope = skip_gamescope.clone();
        let adaptive = adaptive.clone();
        let capture_output = capture_output.clone();
        profile.connect_selected_notify(move |profile| {
            let mode = ProfileMode::from_index(profile.selected());
            let non_default = mode != ProfileMode::Default;
            resolution_row.set_visible(non_default);
            dimensions.set_visible(
                non_default && resolution.selected() == ResolutionMode::Custom.index(),
            );
            steam_setup.set_visible(non_default);
            steam_default.set_visible(!non_default);
            adaptive.set_visible(
                non_default && resolution.selected() == ResolutionMode::Adaptive.index(),
            );
            gamescope.set_visible(mode.uses_gamescope());
            advanced_options.set_visible(mode.uses_gamescope());
            performance_options.set_visible(mode.uses_gamescope());
            no_performance.set_visible(!mode.uses_gamescope());
            no_input.set_visible(!mode.uses_gamescope());
            skip_gamescope.set_visible(mode.uses_gamescope());
            capture_output.set_visible(mode.uses_gamescope());
            custom_group.set_visible(mode == ProfileMode::Custom);
        });
    }

    diagnostic_page.append(&section_heading("Troubleshooting"));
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
    let wrapper_log = gtk::Button::with_label("Wrapper output");
    for button in [&last, &log, &report, &wrapper_log] {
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
    tool_box.prepend(&capture_output);
    skip_gamescope.set_tooltip_text(Some(
        "Run Steam's original game command without Gamescope while keeping the saved profile.",
    ));
    tool_box.prepend(&skip_gamescope);
    diagnostic_page.append(&tool_box);

    let apply_profile = {
        let profile = profile.clone();
        let resolution = resolution.clone();
        let adaptive_percent = adaptive_percent.clone();
        let adaptive_max_width = adaptive_max_width.clone();
        let width = width.clone();
        let height = height.clone();
        let output_resolution = output_resolution.clone();
        let output_width = output_width.clone();
        let output_height = output_height.clone();
        let fullscreen = fullscreen.clone();
        let grab = grab.clone();
        let clipboard_sync = clipboard_sync.clone();
        let cursor_delay = cursor_delay.clone();
        let window_mode = window_mode.clone();
        let scaler = scaler.clone();
        let extra_args = extra_args.clone();
        let capture_output = capture_output.clone();
        let filter = filter.clone();
        let mangoapp = mangoapp.clone();
        let skip_gamescope = skip_gamescope.clone();
        let gamemode = gamemode.clone();
        let backend = backend.clone();
        let gpu = gpu.clone();
        let fps = fps.clone();
        let custom = custom.clone();
        move |saved: &GameProfile| {
            resolution.set_selected(saved.resolution.index());
            adaptive_percent.set_value(f64::from(saved.adaptive_percent));
            set_number(&adaptive_max_width, saved.adaptive_max_width);
            set_number(&width, saved.width);
            set_number(&height, saved.height);
            output_resolution.set_selected(saved.output_resolution.index());
            set_number(&output_width, saved.output_width);
            set_number(&output_height, saved.output_height);
            fullscreen.set_active(saved.force_windows_fullscreen);
            grab.set_active(saved.force_grab_cursor);
            clipboard_sync.set_active(saved.clipboard_sync);
            set_number(&cursor_delay, saved.cursor_hide_delay);
            window_mode.set_selected(
                WindowMode::ALL
                    .iter()
                    .position(|mode| *mode == saved.window_mode)
                    .unwrap() as u32,
            );
            scaler.set_selected(
                ScalingMode::ALL
                    .iter()
                    .position(|mode| *mode == saved.scaling_mode)
                    .unwrap() as u32,
            );
            extra_args.set_text(&saved.extra_gamescope_args);
            capture_output.set_active(saved.capture_output);
            filter.set_selected(
                filters
                    .iter()
                    .position(|(_, fsr, filter)| {
                        *fsr == saved.fsr && (*fsr || *filter == saved.scaling_filter)
                    })
                    .unwrap_or_default() as u32,
            );
            mangoapp.set_active(saved.mangoapp);
            skip_gamescope.set_active(saved.skip_gamescope);
            gamemode.set_active(saved.gamemode);
            backend.set_selected(
                GamescopeBackend::ALL
                    .iter()
                    .position(|mode| *mode == saved.gamescope_backend)
                    .unwrap() as u32,
            );
            gpu.set_text(&saved.vulkan_device);
            set_number(&fps, saved.fps_limit);
            custom.set_text(&saved.custom_template);
            profile.set_selected(saved.profile.index());
        }
    };
    let read_profile = Rc::new(move || -> Result<GameProfile, String> {
        let (_, fsr, scaling_filter) = filters[filter.selected() as usize];
        let new_profile = GameProfile {
            profile: ProfileMode::from_index(profile.selected()),
            resolution: ResolutionMode::from_index(resolution.selected()),
            adaptive_percent: adaptive_percent.value_as_int() as u32,
            adaptive_max_width: optional_number(&adaptive_max_width, "Maximum game width")?,
            width: optional_number(&width, "Game width")?,
            height: optional_number(&height, "Game height")?,
            output_resolution: OutputResolution::from_index(output_resolution.selected()),
            output_width: optional_number(&output_width, "Output width")?,
            output_height: optional_number(&output_height, "Output height")?,
            force_windows_fullscreen: fullscreen.is_active(),
            force_grab_cursor: grab.is_active(),
            clipboard_sync: clipboard_sync.is_active(),
            cursor_hide_delay: optional_number(&cursor_delay, "Cursor hide delay")?,
            window_mode: WindowMode::ALL[window_mode.selected() as usize],
            scaling_mode: ScalingMode::ALL[scaler.selected() as usize],
            extra_gamescope_args: extra_args.text().trim().to_owned(),
            capture_output: capture_output.is_active(),
            fsr,
            fps_limit: optional_number(&fps, "Nested refresh rate")?,
            mangoapp: mangoapp.is_active(),
            skip_gamescope: skip_gamescope.is_active(),
            gamemode: gamemode.is_active(),
            gamescope_backend: GamescopeBackend::ALL[backend.selected() as usize],
            scaling_filter,
            vulkan_device: gpu.text().trim().to_ascii_lowercase(),
            custom_template: custom.text().to_string(),
        };
        new_profile.validate().map_err(|error| error.to_string())?;
        Ok(new_profile)
    });

    let setups_page = setup_page(
        setups.clone(),
        read_profile.clone(),
        apply_profile,
        &original_profile,
    );
    start_monitor_preview(&window, &monitor_preview, read_profile.clone());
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
    wrapper_log.connect_clicked({
        let show = show.clone();
        move |_| show(Box::new(move || diagnostics::wrapper_output(appid)))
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

    let tabs = gtk::Stack::new();
    tabs.set_vexpand(true);
    tabs.set_hhomogeneous(false);
    tabs.set_vhomogeneous(false);
    for (name, title, page) in [
        ("display", "Display", &root),
        ("performance", "Performance", &performance),
        ("input", "Window & input", &input_page),
        ("steam", "Steam", &steam_page),
        ("setups", "Setups", &setups_page),
        ("diagnostics", "Diagnostics", &diagnostic_page),
    ] {
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(page)
            .build();
        tabs.add_titled(&scrolled, Some(name), title);
    }
    let switcher = gtk::StackSwitcher::new();
    switcher.set_stack(Some(&tabs));
    switcher.set_halign(gtk::Align::Center);
    switcher.set_margin_top(10);
    switcher.set_margin_bottom(6);
    let footer = gtk::Box::new(gtk::Orientation::Vertical, 8);
    footer.set_margin_top(12);
    footer.set_margin_bottom(12);
    footer.set_margin_start(16);
    footer.set_margin_end(16);
    footer.append(&error_label);
    footer.append(&buttons);
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    layout.append(&switcher);
    layout.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    layout.append(&tabs);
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
            match Config::update_game(
                appid,
                new_profile,
                &original_profile,
                &original_setups,
                &setups.borrow(),
            ) {
                Ok(updated) => {
                    let mut state = state.borrow_mut();
                    state.tray.set_settings(updated.application);
                    state.config = updated;
                }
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
        ResolutionMode::Adaptive => format!("Adaptive ({}%)", profile.adaptive_percent),
        ResolutionMode::Custom => match (profile.width, profile.height) {
            (Some(width), Some(height)) => format!("{width}×{height}"),
            _ => "Custom resolution".to_string(),
        },
    }
}

fn settings_page() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
    page.set_margin_top(16);
    page.set_margin_bottom(16);
    page.set_margin_start(18);
    page.set_margin_end(18);
    page
}

fn setting_row(title: &str, widget: &impl IsA<gtk::Widget>, tooltip: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let heading = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let label = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .wrap(true)
        .build();
    label.set_width_chars(22);
    label.set_tooltip_text(Some(tooltip));
    let info = gtk::Image::from_icon_name("dialog-information-symbolic");
    info.set_tooltip_text(Some(tooltip));
    info.add_css_class("dim-label");
    heading.append(&label);
    heading.append(&info);
    heading.set_valign(gtk::Align::Center);
    widget.set_hexpand(true);
    widget.set_tooltip_text(Some(tooltip));
    row.append(&heading);
    row.append(widget);
    row
}

fn toggle_row(toggle: &gtk::CheckButton, tooltip: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let info = gtk::Image::from_icon_name("dialog-information-symbolic");
    info.set_tooltip_text(Some(tooltip));
    info.add_css_class("dim-label");
    toggle.set_tooltip_text(Some(tooltip));
    row.append(toggle);
    row.append(&info);
    row
}

fn optional_number(entry: &gtk::Entry, name: &str) -> Result<Option<u32>, String> {
    let text = entry.text();
    if text.trim().is_empty() {
        Ok(None)
    } else {
        text.trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| format!("{name} must be a non-negative whole number"))
    }
}

fn start_monitor_preview(
    window: &gtk::Window,
    label: &gtk::Label,
    read_profile: Rc<impl Fn() -> Result<GameProfile, String> + 'static>,
) {
    use gtk::glib::{self, ControlFlow};
    let label = label.downgrade();
    let window = window.downgrade();
    let busy = Rc::new(Cell::new(false));
    let tick = move || {
        let Some(window) = window.upgrade() else {
            return ControlFlow::Break;
        };
        if !window.is_visible() {
            return ControlFlow::Break;
        }
        let Some(label) = label.upgrade() else {
            return ControlFlow::Break;
        };
        if busy.replace(true) {
            return ControlFlow::Continue;
        }
        let busy = busy.clone();
        let label = label.downgrade();
        let read_profile = read_profile.clone();
        run_background(
            || {
                let session = compositor::active()
                    .ok_or_else(|| std::io::Error::other("No supported compositor IPC"))?;
                let target = session.focused_target()?;
                let output = session.outputs().ok().and_then(|outputs| {
                    outputs
                        .into_iter()
                        .find(|output| output.name == target.monitor)
                });
                Ok((target, output))
            },
            move |result| {
                busy.set(false);
                let Some(label) = label.upgrade() else {
                    return;
                };
                let text = match result {
                    Ok((target, output)) => {
                        let size = output
                            .as_ref()
                            .map(|output| output.physical)
                            .or(target.size);
                        let display = output.map_or_else(
                            || describe_target(&target),
                            |output| output.description(),
                        );
                        match read_profile().and_then(|profile| {
                            profile
                                .resolve_sizes(size)
                                .map_err(|error| error.to_string())
                        }) {
                            Ok(sizes) => {
                                let mut text = format!("Focused: {display}");
                                if let Some((width, height)) = sizes.game {
                                    text.push_str(&format!("\nGame: {width}×{height}"));
                                }
                                if let Some((width, height)) = sizes.output {
                                    text.push_str(&format!(" · Output: {width}×{height}"));
                                }
                                text
                            }
                            Err(error) => format!("Focused: {display}\n{error}"),
                        }
                    }
                    Err(error) => format!("Monitor unavailable: {error}"),
                };
                label.set_text(&text);
            },
        );
        ControlFlow::Continue
    };
    glib::timeout_add_local(Duration::from_secs(2), tick);
}

fn section_heading(title: &str) -> gtk::Label {
    let label = gtk::Label::builder().label(title).xalign(0.0).build();
    label.add_css_class("heading");
    label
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

fn set_number(entry: &gtk::Entry, value: Option<u32>) {
    entry.set_text(&value.map(|number| number.to_string()).unwrap_or_default());
}

fn setup_page(
    setups: Rc<RefCell<NamedSetups>>,
    read: Rc<impl Fn() -> Result<GameProfile, String> + 'static>,
    apply: impl Fn(&GameProfile) + 'static,
    active: &GameProfile,
) -> gtk::Box {
    let page = settings_page();
    page.append(&section_heading("Saved setups"));
    page.append(&hint("Keep named snapshots of this game's settings. Load replaces the current form, not the saved snapshot. Save commits all changes; Cancel discards them."));
    let model = gtk::StringList::new(&[]);
    let selected = gtk::DropDown::from_strings(&[]);
    selected.set_model(Some(&model));
    page.append(&setting_row(
        "Saved setup",
        &selected,
        "Choose a saved configuration for this game.",
    ));
    page.append(&section_heading(
        "Selected setup · Differences from defaults",
    ));
    let summary = hint("No saved setup selected.");
    summary.set_selectable(true);
    page.append(&summary);
    let update_summary = {
        let model = model.clone();
        let setups = setups.clone();
        let summary = summary.downgrade();
        move |selection: &gtk::DropDown| {
            if let Some(summary) = summary.upgrade() {
                let text = if selection.selected() < model.n_items() {
                    model.string(selection.selected()).and_then(|name| {
                        setups
                            .borrow()
                            .get(name.as_str())
                            .map(GameProfile::setup_summary)
                    })
                } else {
                    None
                };
                summary.set_text(&text.unwrap_or_else(|| "No saved setup selected.".into()));
            }
        }
    };
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let load = gtk::Button::with_label("Load");
    load.set_tooltip_text(Some("Replace the unsaved form with the selected setup"));
    let replace = gtk::Button::with_label("Replace selected");
    replace.set_tooltip_text(Some(
        "Replace the selected snapshot with the current form when you Save",
    ));
    let delete = gtk::Button::with_label("Delete");
    delete.set_tooltip_text(Some("Remove the selected snapshot when you Save"));
    delete.add_css_class("destructive-action");
    for action in [&load, &replace, &delete] {
        actions.append(action);
    }
    page.append(&actions);
    let name = gtk::Entry::builder()
        .placeholder_text("e.g. Dock – working")
        .hexpand(true)
        .max_length(80)
        .build();
    page.append(&setting_row(
        "New setup name",
        &name,
        "Give the current configuration a unique name.",
    ));
    let add = gtk::Button::with_label("Save as new setup");
    add.set_halign(gtk::Align::Start);
    page.append(&add);
    let message = hint("");
    page.append(&message);
    let refresh = {
        let model = model.clone();
        let selected = selected.clone();
        let setups = setups.clone();
        let update_summary = update_summary.clone();
        move |preferred: Option<&str>| {
            let names: Vec<String> = setups.borrow().keys().cloned().collect();
            let items: Vec<&str> = names.iter().map(String::as_str).collect();
            model.splice(0, model.n_items(), &items);
            let index = preferred.and_then(|name| names.iter().position(|item| item == name));
            selected.set_selected(
                index.map_or(if names.is_empty() { u32::MAX } else { 0 }, |i| i as u32),
            );
            update_summary(&selected);
        }
    };
    selected.connect_selected_notify({
        let load = load.downgrade();
        let replace = replace.downgrade();
        let delete = delete.downgrade();
        let update_summary = update_summary.clone();
        move |selection| {
            update_summary(selection);
            let available = selection.selected() != u32::MAX;
            for action in [&load, &replace, &delete] {
                if let Some(action) = action.upgrade() {
                    action.set_sensitive(available);
                }
            }
        }
    });
    let matching = setups
        .borrow()
        .iter()
        .find(|(_, profile)| *profile == active)
        .map(|(name, _)| name.clone());
    refresh(matching.as_deref());
    if let Some(name) = matching {
        message.set_text(&format!("Settings at opening match: {name}"));
    } else {
        message.set_text("Settings at opening do not match a saved setup.");
    }
    for action in [&load, &replace, &delete] {
        action.set_sensitive(selected.selected() != u32::MAX);
    }
    load.connect_clicked({
        let setups = setups.clone();
        let selected = selected.clone();
        let model = model.clone();
        let message = message.clone();
        move |_| {
            if selected.selected() >= model.n_items() {
                return;
            }
            let Some(name) = model.string(selected.selected()) else {
                return;
            };
            let saved = setups.borrow().get(name.as_str()).cloned();
            if let Some(saved) = saved {
                apply(&saved);
                message.set_text(
                    "Setup loaded into the form. Click Save to use it for the next launch.",
                );
            }
        }
    });
    replace.connect_clicked({
        let setups = setups.clone();
        let selected = selected.clone();
        let model = model.clone();
        let read = read.clone();
        let message = message.clone();
        let update_summary = update_summary.clone();
        move |_| {
            if selected.selected() >= model.n_items() {
                return;
            }
            let Some(name) = model.string(selected.selected()) else {
                return;
            };
            match read() {
                Ok(profile) => {
                    if let Some(saved) = setups.borrow_mut().get_mut(name.as_str()) {
                        *saved = profile;
                        message.set_text("Snapshot replaced in the dialog. Click Save to commit.");
                    }
                    update_summary(&selected);
                }
                Err(error) => message.set_text(&error),
            }
        }
    });
    delete.connect_clicked({
        let setups = setups.clone();
        let selected = selected.clone();
        let model = model.clone();
        let refresh = refresh.clone();
        let message = message.clone();
        move |_| {
            if selected.selected() >= model.n_items() {
                return;
            }
            let Some(name) = model.string(selected.selected()) else {
                return;
            };
            setups.borrow_mut().remove(name.as_str());
            refresh(None);
            message.set_text("Setup removed from the dialog. Click Save to commit.");
        }
    });
    add.connect_clicked(move |_| {
        let name_text = name.text();
        let setup_name = name_text.trim();
        if let Err(error) = validate_setup_name(setup_name) {
            message.set_text(&error.to_string());
            return;
        }
        if setups.borrow().contains_key(setup_name) {
            message.set_text("This name already exists. Choose another or use Replace selected.");
            return;
        }
        if setups.borrow().len() >= MAX_SETUPS {
            message.set_text("A game can have up to 64 saved setups.");
            return;
        }
        match read() {
            Ok(profile) => {
                setups.borrow_mut().insert(setup_name.to_owned(), profile);
                refresh(Some(setup_name));
                name.set_text("");
                message.set_text("Snapshot created in the dialog. Click Save to commit.");
            }
            Err(error) => message.set_text(&error),
        }
    });
    page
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
