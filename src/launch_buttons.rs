use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

mod state;

use state::{PlayState, PlayStates};

#[derive(Default)]
pub struct LaunchButtons {
    states: RefCell<PlayStates>,
    buttons: RefCell<BTreeMap<u32, glib::WeakRef<gtk::Button>>>,
}

impl LaunchButtons {
    pub fn clear_buttons(&self) {
        self.buttons.borrow_mut().clear();
    }

    pub fn bind(&self, appid: u32, button: &gtk::Button) {
        self.buttons.borrow_mut().insert(appid, button.downgrade());
        self.update(appid);
    }

    pub fn begin(&self, appid: u32) -> bool {
        if !self.states.borrow_mut().begin(appid) {
            return false;
        }
        self.update(appid);
        true
    }

    pub fn running(&self, appid: u32) {
        self.states.borrow_mut().running(appid);
        self.update(appid);
    }

    pub fn finish(&self, appid: u32, error: Option<&str>) {
        self.states.borrow_mut().finish(appid, error);
        self.update(appid);
    }

    pub fn untracked(&self, appid: u32, reason: &str) {
        self.states.borrow_mut().untracked(appid, reason);
        self.update(appid);
    }

    fn update(&self, appid: u32) {
        let Some(button) = self
            .buttons
            .borrow()
            .get(&appid)
            .and_then(glib::WeakRef::upgrade)
        else {
            return;
        };
        match self.states.borrow().get(appid) {
            PlayState::Ready => {
                button.set_label("Play");
                button.set_tooltip_text(Some("Launch this game through Steam"));
                button.set_sensitive(true);
            }
            PlayState::Launching => {
                let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                content.set_halign(gtk::Align::Center);
                let spinner = gtk::Spinner::new();
                spinner.start();
                content.append(&spinner);
                content.append(&gtk::Label::new(Some("Launching…")));
                button.set_child(Some(&content));
                button.set_tooltip_text(Some("Waiting for Steam and the game command to start"));
                button.set_sensitive(false);
            }
            PlayState::Running => {
                button.set_label("Running");
                button.set_tooltip_text(Some("The tracked game command is running"));
                button.set_sensitive(false);
            }
            PlayState::Untracked(reason) => {
                button.set_label("Play");
                button.set_tooltip_text(Some(&reason));
                button.set_sensitive(true);
            }
            PlayState::Retry(reason) => {
                button.set_label("Retry");
                button.set_tooltip_text(Some(&reason));
                button.set_sensitive(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_rows_does_not_clear_launch_status() {
        let buttons = LaunchButtons::default();
        assert!(buttons.begin(42));
        buttons.running(42);
        buttons.clear_buttons();
        assert_eq!(buttons.states.borrow().get(42), PlayState::Running);
        assert!(!buttons.begin(42));
        buttons.finish(42, None);
        assert_eq!(buttons.states.borrow().get(42), PlayState::Ready);
    }
}
