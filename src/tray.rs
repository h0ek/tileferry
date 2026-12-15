use adw::prelude::*;
use glib::Variant;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;
use tileferry::config::ApplicationSettings;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/MenuBar";
const MENU_IDS: [i32; 4] = [1, 2, 3, 4];

const ITEM_XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
<property name="Category" type="s" access="read"/>
<property name="Id" type="s" access="read"/>
<property name="Title" type="s" access="read"/>
<property name="Status" type="s" access="read"/>
<property name="WindowId" type="i" access="read"/>
<property name="IconName" type="s" access="read"/>
<property name="IconPixmap" type="a(iiay)" access="read"/>
<property name="OverlayIconName" type="s" access="read"/>
<property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
<property name="AttentionIconName" type="s" access="read"/>
<property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
<property name="AttentionMovieName" type="s" access="read"/>
<property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
<property name="ItemIsMenu" type="b" access="read"/>
<property name="Menu" type="o" access="read"/>
<method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
<method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
<signal name="NewTitle"/><signal name="NewIcon"/><signal name="NewToolTip"/>
</interface></node>"#;

const MENU_XML: &str = r#"<node><interface name="com.canonical.dbusmenu">
<property name="Version" type="u" access="read"/>
<property name="TextDirection" type="s" access="read"/>
<property name="Status" type="s" access="read"/>
<property name="IconThemePath" type="as" access="read"/>
<method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
<method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/></method>
<method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
<method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
<method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
<method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
<method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/></method>
<signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
</interface></node>"#;

type Properties = BTreeMap<String, Variant>;
type Layout = (i32, Properties, Vec<Variant>);
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

pub struct Tray {
    window: glib::WeakRef<adw::ApplicationWindow>,
    settings: Cell<ApplicationSettings>,
    connection: RefCell<Option<gio::DBusConnection>>,
    ready: Cell<bool>,
    checking: Cell<bool>,
    owner: RefCell<Option<String>>,
    start_pending: Cell<bool>,
    auto_hidden: Cell<bool>,
    running: RefCell<BTreeMap<u64, String>>,
    revision: Cell<u32>,
}

impl Tray {
    pub fn new(window: &adw::ApplicationWindow, settings: ApplicationSettings) -> Rc<Self> {
        Rc::new(Self {
            window: window.downgrade(),
            settings: Cell::new(settings),
            connection: RefCell::new(None),
            ready: Cell::new(false),
            checking: Cell::new(false),
            owner: RefCell::new(None),
            start_pending: Cell::new(settings.start_in_tray),
            auto_hidden: Cell::new(false),
            running: RefCell::new(BTreeMap::new()),
            revision: Cell::new(1),
        })
    }

    pub fn settings(&self) -> ApplicationSettings {
        self.settings.get()
    }

    pub fn set_settings(&self, settings: ApplicationSettings) {
        self.settings.set(settings);
    }

    pub fn available(&self) -> bool {
        self.ready.get()
    }

    pub fn show(&self) {
        self.start_pending.set(false);
        self.auto_hidden.set(false);
        if let Some(window) = self.window.upgrade() {
            window.present();
        }
    }

    pub fn close_to_tray(&self) -> bool {
        if self.settings.get().close_to_tray
            && self.available()
            && let Some(window) = self.window.upgrade()
        {
            self.auto_hidden.set(false);
            window.set_visible(false);
            true
        } else {
            false
        }
    }

    pub fn game_started(&self, serial: u64, name: &str) {
        let first = self.running.borrow().is_empty();
        self.running.borrow_mut().insert(serial, name.to_owned());
        self.menu_changed();
        if first
            && self.settings.get().hide_on_launch
            && self.available()
            && let Some(window) = self.window.upgrade()
            && window.is_visible()
        {
            self.auto_hidden.set(true);
            window.set_visible(false);
        }
    }

    pub fn game_finished(&self, serial: u64, failed: bool) {
        if self.running.borrow_mut().remove(&serial).is_none() {
            return;
        }
        self.menu_changed();
        if self.running.borrow().is_empty()
            && self.auto_hidden.replace(false)
            && (failed || self.settings.get().restore_on_exit || !self.available())
        {
            self.show();
        }
    }

    pub fn start(self: &Rc<Self>) {
        if let Err(error) = self.export() {
            tileferry::diagnostics::log(0, &format!("Tray unavailable: {error}"));
            self.start_pending.set(false);
            return;
        }
        self.check_host();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_secs(2), move || {
            let Some(tray) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if tray.window.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            tray.check_host();
            glib::ControlFlow::Continue
        });
    }

    fn export(self: &Rc<Self>) -> Result<(), glib::Error> {
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let item = gio::DBusNodeInfo::for_xml(ITEM_XML)?
            .lookup_interface(ITEM)
            .unwrap();
        let menu = gio::DBusNodeInfo::for_xml(MENU_XML)?
            .lookup_interface(MENU)
            .unwrap();
        let weak = Rc::downgrade(self);
        let properties = weak.clone();
        let pixmaps = icon_pixmaps();
        let item_id = connection
            .register_object(ITEM_PATH, &item)
            .method_call(move |_, _, _, _, method, _, invocation| {
                if matches!(method, "Activate" | "SecondaryActivate")
                    && let Some(tray) = weak.upgrade()
                {
                    tray.show();
                }
                invocation.return_value(None);
            })
            .property(move |_, _, _, _, name| {
                let title = properties
                    .upgrade()
                    .map(|tray| tray.running_label())
                    .unwrap_or_default();
                item_property(name, &title, &pixmaps)
            })
            .build()?;
        let weak = Rc::downgrade(self);
        let menu_result = connection
            .register_object(MENU_PATH, &menu)
            .method_call(move |_, _, _, _, method, args, invocation| {
                if let Some(tray) = weak.upgrade() {
                    tray.menu_call(method, &args, invocation);
                } else {
                    invocation.return_dbus_error(
                        "org.freedesktop.DBus.Error.Failed",
                        "TileFerry is closing",
                    );
                }
            })
            .property(|_, _, _, _, name| match name {
                "Version" => 3u32.to_variant(),
                "TextDirection" => "ltr".to_variant(),
                "Status" => "normal".to_variant(),
                "IconThemePath" => Vec::<String>::new().to_variant(),
                _ => ().to_variant(),
            })
            .build();
        if let Err(error) = menu_result {
            let _ = connection.unregister_object(item_id);
            return Err(error);
        }
        self.connection.replace(Some(connection));
        Ok(())
    }

    fn check_host(self: &Rc<Self>) {
        if self.checking.replace(true) {
            return;
        }
        let Some(connection) = self.connection.borrow().clone() else {
            self.checking.set(false);
            return;
        };
        let tray = self.clone();
        connection.call(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetNameOwner",
            Some(&(WATCHER,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |result| {
                let owner = result
                    .ok()
                    .and_then(|value| value.get::<(String,)>().map(|tuple| tuple.0));
                if let Some(owner) = owner {
                    tray.check_registered_host(owner);
                } else {
                    tray.owner.replace(None);
                    tray.finish_check(false);
                }
            },
        );
    }

    fn check_registered_host(self: &Rc<Self>, owner: String) {
        let Some(connection) = self.connection.borrow().clone() else {
            self.finish_check(false);
            return;
        };
        let tray = self.clone();
        connection.call(
            Some(&owner.clone()),
            WATCHER_PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(WATCHER, "IsStatusNotifierHostRegistered").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |result| {
                let registered = result
                    .ok()
                    .and_then(|value| value.get::<(Variant,)>())
                    .and_then(|tuple| tuple.0.get::<bool>())
                    .unwrap_or(false);
                if !registered {
                    tray.owner.replace(None);
                    tray.finish_check(false);
                } else if tray.owner.borrow().as_ref() == Some(&owner) && tray.available() {
                    tray.finish_check(true);
                } else {
                    tray.register_item(owner);
                }
            },
        );
    }

    fn register_item(self: &Rc<Self>, owner: String) {
        let Some(connection) = self.connection.borrow().clone() else {
            self.finish_check(false);
            return;
        };
        let tray = self.clone();
        connection.call(
            Some(&owner.clone()),
            WATCHER_PATH,
            WATCHER,
            "RegisterStatusNotifierItem",
            Some(&(ITEM_PATH,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            move |result| {
                let success = result.is_ok();
                tray.owner.replace(success.then_some(owner));
                tray.finish_check(success);
            },
        );
    }

    fn finish_check(&self, ready: bool) {
        self.checking.set(false);
        let was_ready = self.ready.replace(ready);
        if ready && self.start_pending.replace(false) {
            if let Some(window) = self.window.upgrade() {
                window.set_visible(false);
            }
        } else if !ready {
            self.start_pending.set(false);
            if was_ready
                && self
                    .window
                    .upgrade()
                    .is_some_and(|window| !window.is_visible())
            {
                self.show();
            }
        }
    }

    fn running_label(&self) -> String {
        let running = self.running.borrow();
        match running.len() {
            0 => "No tracked game".into(),
            1 => format!("Running: {}", running.values().next().unwrap()),
            n => format!("{n} tracked games running"),
        }
    }

    fn menu_changed(&self) {
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        if let Some(connection) = self.connection.borrow().as_ref() {
            let _ = connection.emit_signal(
                None,
                MENU_PATH,
                MENU,
                "LayoutUpdated",
                Some(&(revision, 0i32).to_variant()),
            );
            let _ = connection.emit_signal(None, ITEM_PATH, ITEM, "NewToolTip", None);
        }
    }

    fn menu_properties(&self, id: i32, names: &[String]) -> Properties {
        let mut properties = Properties::new();
        if id == 0 {
            properties.insert("children-display".into(), "submenu".to_variant());
        } else {
            let label = match id {
                1 => "Show TileFerry".into(),
                2 => self.running_label(),
                3 => "Settings".into(),
                4 => "Quit TileFerry".into(),
                _ => String::new(),
            };
            properties.insert("label".into(), label.to_variant());
            properties.insert("enabled".into(), (id != 2).to_variant());
            properties.insert("visible".into(), true.to_variant());
        }
        if !names.is_empty() {
            properties.retain(|name, _| names.contains(name));
        }
        properties
    }

    fn layout(&self, id: i32, depth: i32, names: &[String]) -> Layout {
        let children = if id == 0 && depth != 0 {
            MENU_IDS
                .iter()
                .map(|id| self.layout(*id, 0, names).to_variant())
                .collect()
        } else {
            Vec::new()
        };
        (id, self.menu_properties(id, names), children)
    }

    fn menu_call(
        self: &Rc<Self>,
        method: &str,
        args: &Variant,
        invocation: gio::DBusMethodInvocation,
    ) {
        let value = match method {
            "GetLayout" => args
                .get::<(i32, i32, Vec<String>)>()
                .filter(|(id, _, _)| *id == 0 || MENU_IDS.contains(id))
                .map(|(id, depth, names)| {
                    (self.revision.get(), self.layout(id, depth, &names)).to_variant()
                }),
            "GetGroupProperties" => args.get::<(Vec<i32>, Vec<String>)>().map(|(ids, names)| {
                let ids = if ids.is_empty() {
                    MENU_IDS.to_vec()
                } else {
                    ids
                };
                let properties: Vec<_> = ids
                    .into_iter()
                    .filter(|id| *id == 0 || MENU_IDS.contains(id))
                    .map(|id| (id, self.menu_properties(id, &names)))
                    .collect();
                (properties,).to_variant()
            }),
            "GetProperty" => args.get::<(i32, String)>().and_then(|(id, name)| {
                if id != 0 && !MENU_IDS.contains(&id) {
                    return None;
                }
                self.menu_properties(id, &[])
                    .remove(&name)
                    .map(|property| (property,).to_variant())
            }),
            "AboutToShow" => Some((false,).to_variant()),
            "AboutToShowGroup" => Some((Vec::<i32>::new(), Vec::<i32>::new()).to_variant()),
            "Event" => {
                if let Some((id, event, _, _)) = args.get::<(i32, String, Variant, u32)>() {
                    self.queue_event(id, &event);
                }
                invocation.return_value(None);
                return;
            }
            "EventGroup" => args
                .get::<(Vec<(i32, String, Variant, u32)>,)>()
                .map(|(events,)| {
                    let mut failed = Vec::new();
                    for (id, event, _, _) in events {
                        if MENU_IDS.contains(&id) {
                            self.queue_event(id, &event);
                        } else {
                            failed.push(id);
                        }
                    }
                    (failed,).to_variant()
                }),
            _ => None,
        };
        if let Some(value) = value {
            invocation.return_value(Some(&value));
        } else {
            invocation.return_dbus_error(
                "org.freedesktop.DBus.Error.InvalidArgs",
                "Unknown menu item or property",
            );
        }
    }

    fn queue_event(self: &Rc<Self>, id: i32, event: &str) {
        if event != "clicked" {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(tray) = weak.upgrade() else {
                return;
            };
            let Some(window) = tray.window.upgrade() else {
                return;
            };
            match id {
                1 => tray.show(),
                3 => {
                    tray.show();
                    if let Some(app) = window.application() {
                        app.activate_action("settings", None);
                    }
                }
                4 => {
                    if let Some(app) = window.application() {
                        app.quit();
                    }
                }
                _ => {}
            }
        });
    }
}

fn icon_pixmaps() -> Pixmaps {
    let bytes = glib::Bytes::from_static(include_bytes!("../data/io.github.h0ek.TileFerry.png"));
    let stream = gio::MemoryInputStream::from_bytes(&bytes);
    let Ok(icon) = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(
        &stream,
        32,
        32,
        true,
        gio::Cancellable::NONE,
    ) else {
        return Vec::new();
    };
    let bytes = icon.read_pixel_bytes();
    let pixels = bytes.as_ref();
    let (width, height) = (icon.width(), icon.height());
    let stride = icon.rowstride() as usize;
    let channels = icon.n_channels() as usize;
    if !(3..=4).contains(&channels) || width <= 0 || height <= 0 {
        return Vec::new();
    }
    let mut argb = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let offset = y * stride + x * channels;
            let Some(pixel) = pixels.get(offset..offset + channels) else {
                return Vec::new();
            };
            argb.extend_from_slice(&[
                if channels == 4 { pixel[3] } else { 255 },
                pixel[0],
                pixel[1],
                pixel[2],
            ]);
        }
    }
    vec![(width, height, argb)]
}

fn item_property(name: &str, running: &str, pixmaps: &Pixmaps) -> Variant {
    match name {
        "Category" => "ApplicationStatus".to_variant(),
        "Id" => "tileferry".to_variant(),
        "Title" => "TileFerry".to_variant(),
        "Status" => "Active".to_variant(),
        "WindowId" => 0i32.to_variant(),
        "IconName" => super::APP_ID.to_variant(),
        "IconPixmap" => pixmaps.to_variant(),
        "OverlayIconName" | "AttentionIconName" | "AttentionMovieName" => "".to_variant(),
        "OverlayIconPixmap" | "AttentionIconPixmap" => Pixmaps::new().to_variant(),
        "ToolTip" => (super::APP_ID, pixmaps.clone(), "TileFerry", running).to_variant(),
        "ItemIsMenu" => false.to_variant(),
        "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH.to_owned())
            .unwrap()
            .to_variant(),
        _ => ().to_variant(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_properties_have_dbus_types() {
        assert_eq!(
            item_property("IconPixmap", "", &Vec::new())
                .type_()
                .as_str(),
            "a(iiay)"
        );
        assert_eq!(item_property("Menu", "", &Vec::new()).type_().as_str(), "o");
        assert_eq!(
            item_property("ToolTip", "", &Vec::new()).type_().as_str(),
            "(sa(iiay)ss)"
        );
        let layout: Layout = (
            0,
            Properties::new(),
            vec![(1i32, Properties::new(), Vec::<Variant>::new()).to_variant()],
        );
        assert_eq!(layout.to_variant().type_().as_str(), "(ia{sv}av)");
    }
}
