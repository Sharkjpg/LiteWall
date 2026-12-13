use super::*;
use litewall::config::Playlist;
use std::collections::BTreeMap;
pub const ADD: i32 = 122;
pub const RESET: i32 = 123;
pub const EVERY: i32 = 124;
pub const ORDER: i32 = 125;
pub const START: i32 = 126;
pub const STOP: i32 = 127;
pub const SUMMARY: i32 = 128;
pub const THEME: i32 = 129;
pub type Drafts = BTreeMap<String, Playlist>;
const TIMES: [(u64, &str); 11] = [
    (5, "5 sec"),
    (15, "15 sec"),
    (30, "30 sec"),
    (60, "1 min"),
    (300, "5 min"),
    (600, "10 min"),
    (900, "15 min"),
    (1800, "30 min"),
    (3600, "1 hour"),
    (21600, "6 hours"),
    (86400, "1 day"),
];

impl App {
    pub fn init_editor(&mut self) {
        for (_, label) in TIMES {
            self.w.add(EVERY, label);
        }
        for label in ["In order", "Random"] {
            self.w.add(ORDER, label);
        }
        if let Some(first) = self.devices.get(1).and_then(|d| self.drafts.get(d)) {
            if self
                .devices
                .iter()
                .skip(1)
                .all(|d| self.drafts.get(d) == Some(first))
            {
                self.drafts.insert("all".into(), first.clone());
            }
        }
        self.show_editor();
    }

    pub fn show_editor(&mut self) {
        let device = self.device().to_owned();
        let p = self.drafts.entry(device).or_default();
        self.w.select(
            EVERY,
            TIMES.iter().position(|v| v.0 == p.seconds).unwrap_or(4),
        );
        self.w.select(ORDER, p.random as usize);
        let positions: std::collections::HashMap<_, _> = p
            .items
            .iter()
            .enumerate()
            .map(|(i, s)| (s, i + 1))
            .collect();
        POSITIONS.with_borrow_mut(|v| {
            *v = self
                .entries
                .iter()
                .enumerate()
                .filter_map(|(i, e)| positions.get(&e.spec).map(|&n| (i, n)))
                .collect();
        });
        unsafe {
            let _ = InvalidateRect(Some(self.w.ctl(LIST)), None, false);
        }
        self.editor_buttons();
    }

    pub fn editor_buttons(&self) {
        let Some(p) = self.drafts.get(self.device()) else {
            return;
        };
        let active = self.state["monitors"].as_array().is_some_and(|ms| {
            ms.iter().any(|m| {
                (self.device() == "all" || m["device"] == self.device())
                    && m["playlist_active"] == true
            })
        });
        let count = p.items.len();
        self.w.text(
            SUMMARY,
            &format!(
                "Playlist   /   {count} {}{}",
                if count == 1 { "item" } else { "items" },
                if active { "    ·    Active" } else { "" }
            ),
        );
        let included = self.selected().is_some_and(|e| p.items.contains(&e.spec));
        self.w
            .text(ADD, if included { "Remove" } else { "+ Add selected" });
        self.w.text(
            START,
            if active {
                "Restart playlist"
            } else {
                "Start playlist"
            },
        );
        self.w.enable(
            ADD,
            !self.busy
                && self
                    .selected()
                    .is_some_and(|e| included || e.grade() != litewall::compat::Grade::Red),
        );
        self.w.enable(RESET, !self.busy && count > 0);
        self.w.enable(START, !self.busy && count >= 2);
        self.w.enable(STOP, !self.busy && active);
        for id in [EVERY, ORDER, DISPLAY] {
            self.w.enable(id, !self.busy);
        }
    }

    pub fn edit(&mut self, id: i32) {
        let device = self.device().to_owned();
        let selected = self.selected().map(|e| e.spec.clone());
        let p = self.drafts.entry(device).or_default();
        match id {
            ADD => {
                if let Some(s) = selected {
                    if let Some(i) = p.items.iter().position(|item| item == &s) {
                        p.items.remove(i);
                    } else {
                        p.items.push(s);
                    }
                }
            }
            RESET => p.items.clear(),
            ORDER => p.random = self.w.index(ORDER) == 1,
            EVERY => {
                if let Some(&(seconds, _)) = TIMES.get(self.w.index(EVERY)) {
                    p.seconds = seconds;
                }
            }
            _ => return,
        }
        self.w.text(
            INFO,
            if p.items.len() < 2 {
                "Add at least two wallpapers. Numbers show playback order."
            } else {
                "Start or restart the playlist to save these changes."
            },
        );
        self.show_editor();
    }
}
