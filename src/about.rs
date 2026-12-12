use adw::prelude::*;
use std::path::PathBuf;

pub fn install_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    if !home.is_absolute() {
        return None;
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    Some(data.join("tileferry-install"))
}

pub fn managed_executable() -> bool {
    let releases = install_root().and_then(|root| root.join("releases").canonicalize().ok());
    releases.is_some_and(|releases| {
        std::env::current_exe().is_ok_and(|exe| {
            exe.parent().and_then(std::path::Path::parent) == Some(releases.as_path())
        })
    })
}

pub fn show(parent: &adw::ApplicationWindow) {
    let window = gtk::Window::builder()
        .title("About TileFerry")
        .transient_for(parent)
        .modal(true)
        .default_width(340)
        .resizable(false)
        .build();
    let header = gtk::HeaderBar::new();
    header.set_show_title_buttons(false);
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.add_css_class("flat");
    close.set_tooltip_text(Some("Close"));
    let dialog = window.downgrade();
    close.connect_clicked(move |_| {
        if let Some(dialog) = dialog.upgrade() {
            dialog.close();
        }
    });
    header.pack_end(&close);
    window.set_titlebar(Some(&header));

    let keyboard = gtk::EventControllerKey::new();
    keyboard.set_propagation_phase(gtk::PropagationPhase::Capture);
    let dialog = window.downgrade();
    keyboard.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape
            && let Some(dialog) = dialog.upgrade()
        {
            dialog.close();
            return gtk::glib::Propagation::Stop;
        }
        gtk::glib::Propagation::Proceed
    });
    window.add_controller(keyboard);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(24);
    content.set_margin_bottom(24);
    content.set_margin_start(24);
    content.set_margin_end(24);
    content.set_halign(gtk::Align::Center);

    const ICON_SIZE: i32 = 96;
    let bytes =
        gtk::glib::Bytes::from_static(include_bytes!("../data/io.github.h0ek.TileFerry.png"));
    let stream = gtk::gio::MemoryInputStream::from_bytes(&bytes);
    if let Ok(pixbuf) = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
        &stream,
        ICON_SIZE,
        ICON_SIZE,
        true,
        gtk::gio::Cancellable::NONE,
    ) {
        use gtk::gdk::prelude::GdkCairoContextExt;

        let icon = gtk::DrawingArea::builder()
            .content_width(ICON_SIZE)
            .content_height(ICON_SIZE)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        icon.set_draw_func(move |_, context, width, height| {
            let x = f64::from(width - pixbuf.width()) / 2.0;
            let y = f64::from(height - pixbuf.height()) / 2.0;
            context.set_source_pixbuf(&pixbuf, x, y);
            let _ = context.paint();
        });
        content.append(&icon);
    } else {
        let image = gtk::Image::from_icon_name(super::APP_ID);
        image.set_pixel_size(ICON_SIZE);
        content.append(&image);
    }

    let title = gtk::Label::new(Some("TileFerry"));
    title.add_css_class("title-1");
    content.append(&title);
    content.append(&gtk::Label::new(Some(env!("CARGO_PKG_VERSION"))));
    content.append(&gtk::LinkButton::with_label(
        "https://github.com/h0ek/tileferry",
        "GitHub",
    ));
    if managed_executable() {
        add_updater(&content, &window);
    }
    window.set_child(Some(&content));
    window.present();
}

#[derive(serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum UpdateCheck {
    NoReleases,
    Current,
    Unavailable { version: String },
    Available { version: String },
}

fn updater(args: &[&str]) -> std::io::Result<String> {
    let script = install_root()
        .ok_or_else(|| std::io::Error::other("TileFerry installation directory is unavailable"))?
        .join("current/tileferry-install.py");
    let output = std::process::Command::new("timeout")
        .args(["--kill-after=3s", "120s", "python3"])
        .arg(script)
        .args(args)
        .output()
        .map_err(|error| std::io::Error::other(format!("Cannot start the updater: {error}")))?;
    if output.status.code() == Some(124) {
        return Err(std::io::Error::other("The updater timed out. Try again."));
    }
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail.trim();
        return Err(std::io::Error::other(if detail.is_empty() {
            format!("Update process ended with {}", output.status)
        } else {
            detail.to_owned()
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn restart_updated() -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;

    let root = install_root()
        .ok_or_else(|| std::io::Error::other("TileFerry installation directory is unavailable"))?;
    let releases = root.join("releases").canonicalize()?;
    let executable = root.join("current/tileferry").canonicalize()?;
    let release = executable
        .parent()
        .ok_or_else(|| std::io::Error::other("Invalid installed executable"))?;
    if release.parent() != Some(releases.as_path())
        || !release
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("release-"))
        || executable.file_name().and_then(|name| name.to_str()) != Some("tileferry")
        || executable == std::env::current_exe()?
    {
        return Err(std::io::Error::other(
            "Cannot identify a different installed TileFerry executable",
        ));
    }
    Err(std::process::Command::new(executable).exec())
}

fn add_updater(content: &gtk::Box, window: &gtk::Window) {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    let status = gtk::Label::builder().wrap(true).max_width_chars(38).build();
    let check = gtk::Button::with_label("Check for updates");
    let install = gtk::Button::with_label("Download and install");
    install.set_visible(false);
    let version = Rc::new(RefCell::new(None::<String>));
    let installing = Rc::new(Cell::new(false));
    window.connect_close_request({
        let installing = installing.clone();
        move |_| {
            if installing.get() {
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        }
    });
    check.connect_clicked({
        let status = status.clone();
        let install = install.downgrade();
        let version = version.clone();
        move |button| {
            let Some(install) = install.upgrade() else {
                return;
            };
            button.set_sensitive(false);
            install.set_visible(false);
            version.replace(None);
            status.set_text("Checking GitHub Releases…");
            let check = button.downgrade();
            let install = install.downgrade();
            let status = status.downgrade();
            let version = version.clone();
            super::run_background(
                || Ok(serde_json::from_str::<UpdateCheck>(&updater(&["check"])?)?),
                move |result| {
                    let (Some(check), Some(install), Some(status)) =
                        (check.upgrade(), install.upgrade(), status.upgrade())
                    else {
                        return;
                    };
                    check.set_sensitive(true);
                    match result {
                        Ok(UpdateCheck::NoReleases) => {
                            status.set_text("No releases available on GitHub.")
                        }
                        Ok(UpdateCheck::Current) => {
                            status.set_text("No newer release on this channel.")
                        }
                        Ok(UpdateCheck::Unavailable { version }) => status.set_text(&format!(
                            "TileFerry {version} has no verified package for this platform."
                        )),
                        Ok(UpdateCheck::Available { version: found }) => {
                            status.set_text(&format!("TileFerry {found} is available."));
                            version.replace(Some(found));
                            install.set_visible(true);
                        }
                        Err(error) => status.set_text(&error),
                    }
                },
            );
        }
    });
    install.connect_clicked({
        let check = check.downgrade();
        let status = status.clone();
        move |button| {
            let (Some(check), Some(version)) = (check.upgrade(), version.borrow().clone()) else {
                return;
            };
            installing.set(true);
            check.set_sensitive(false);
            button.set_sensitive(false);
            status.set_text("Downloading and verifying the release…");
            let check = check.downgrade();
            let install = button.downgrade();
            let status = status.downgrade();
            let installing = installing.clone();
            super::run_background(
                move || updater(&["update", &version]),
                move |result| {
                    installing.set(false);
                    let (Some(check), Some(install), Some(status)) =
                        (check.upgrade(), install.upgrade(), status.upgrade())
                    else {
                        return;
                    };
                    check.set_sensitive(true);
                    install.set_sensitive(true);
                    match result {
                        Ok(installed) => {
                            install.set_visible(false);
                            if installed == env!("CARGO_PKG_VERSION") {
                                status.set_text("The installed version is already running.");
                                return;
                            }
                            status.set_text(&format!("TileFerry {installed} installed. Restarting…"));
                            if let Err(error) = restart_updated() {
                                status.set_text(&format!(
                                    "TileFerry {installed} installed. Automatic restart failed ({error}). Close and reopen the app."
                                ));
                            }
                        }
                        Err(error) => status.set_text(&error),
                    }
                },
            );
        }
    });
    content.append(&check);
    content.append(&install);
    content.append(&status);
}
