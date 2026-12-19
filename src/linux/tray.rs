//! Tray icon (Linux build): a StatusNotifierItem over D-Bus (KDE Plasma, XFCE, Cinnamon,
//! waybar, GNOME with the AppIndicator extension, ...). With no tray host the daemon simply
//! runs without one; everything is also reachable through the CLI.

use ksni::blocking::TrayMethods;
use std::sync::mpsc::{channel, Receiver, Sender};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    OpenBrowser,
    TogglePause,
    Reload,
    OpenLog,
    Quit,
}

struct LwTray {
    paused: bool,
    tx: Sender<Event>,
}

impl LwTray {
    fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        crate::daemon::wake();
    }
}

impl ksni::Tray for LwTray {
    fn id(&self) -> String {
        "litewall".into()
    }
    fn title(&self) -> String {
        if self.paused {
            "LiteWall (paused)".into()
        } else {
            "LiteWall".into()
        }
    }
    fn icon_name(&self) -> String {
        "preferences-desktop-wallpaper".into()
    }
    /// Left click opens the wallpaper browser (pause/resume is in the menu and on middle click).
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Event::OpenBrowser);
    }
    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        self.send(Event::TogglePause);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem {
                label: "Open wallpaper browser".into(),
                icon_name: "preferences-desktop-wallpaper".into(),
                activate: Box::new(|t: &mut Self| t.send(Event::OpenBrowser)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: if self.paused { "Resume" } else { "Pause" }.into(),
                activate: Box::new(|t: &mut Self| t.send(Event::TogglePause)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Reload".into(),
                activate: Box::new(|t: &mut Self| t.send(Event::Reload)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Open log".into(),
                activate: Box::new(|t: &mut Self| t.send(Event::OpenLog)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self| t.send(Event::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct Tray {
    handle: Option<ksni::blocking::Handle<LwTray>>,
    rx: Receiver<Event>,
}

impl Tray {
    /// Start the tray icon when `enabled`. Never fails: no session bus or tray host just means
    /// no icon.
    pub fn create(enabled: bool) -> Tray {
        let (tx, rx) = channel();
        let handle = if enabled && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
            match (LwTray { paused: false, tx })
                .disable_dbus_name(std::env::var_os("FLATPAK_ID").is_some())
                .assume_sni_available(true)
                .spawn()
            {
                Ok(h) => Some(h),
                Err(e) => {
                    crate::warn!("tray icon unavailable: {e}");
                    None
                }
            }
        } else {
            None
        };
        Tray { handle, rx }
    }

    pub fn set_paused(&self, paused: bool) {
        if let Some(h) = &self.handle {
            h.update(|t| t.paused = paused);
        }
    }

    pub fn drain(&self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown().wait();
        }
    }
}
