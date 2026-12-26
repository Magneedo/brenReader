//! Pictures on their way to the screen, and those that are there.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;

use super::App;
use crate::image::{self, Fit};
use crate::jobs::{self, Kind};
use crate::ui::*;

/// What is shown, as a name nothing else has, and the size it is wanted at.
type Name = (String, Fit);

enum Slot {
    Loading,
    Ready(Arc<Picture>, u32),
    /// Asked for again after this time.
    Failed(std::time::Instant),
}

#[derive(Default)]
pub struct Pictures {
    slots: HashMap<Name, Slot>,
    pass: u32,
}

/// Bytes kept besides what is on screen.
const KEPT: usize = 8 << 20;

/// Tells the app when a request was dropped before anybody answered it.
struct Asked(Option<Name>);

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(name) = self.0.take() {
            jobs::reply(move |app: &mut App| {
                app.pictures.slots.remove(&name);
            });
        }
    }
}

impl Pictures {
    /// The picture called `name`, once it was loaded and decoded.
    pub fn get(
        &mut self,
        name: &str,
        fit: Fit,
        load: impl FnOnce() -> Result<Vec<u8>> + Send + 'static,
    ) -> Option<Arc<Picture>> {
        let key = (name.to_string(), fit);
        let pass = self.pass;
        match self.slots.get_mut(&key) {
            Some(Slot::Ready(picture, used)) => {
                *used = pass;
                return Some(picture.clone());
            }
            Some(Slot::Failed(until)) if *until < std::time::Instant::now() => {}
            Some(_) => return None,
            None => {}
        }
        self.slots.insert(key.clone(), Slot::Loading);
        let mut asked = Asked(Some(key));
        jobs::run(Kind::Picture, move || {
            let result = load().and_then(|bytes| image::decode(&bytes, fit));
            let Some(key) = asked.0.take() else { return };
            jobs::reply(move |app: &mut App| {
                let slot = match result {
                    Ok(picture) => Slot::Ready(Arc::new(picture), app.pictures.pass),
                    Err(_) => {
                        let wait = std::time::Duration::from_secs(30);
                        Slot::Failed(std::time::Instant::now() + wait)
                    }
                };
                app.pictures.slots.insert(key, slot);
            });
        });
        None
    }

    pub fn failed(&self, name: &str, fit: Fit) -> bool {
        matches!(
            self.slots.get(&(name.to_string(), fit)),
            Some(Slot::Failed(_))
        )
    }

    /// Forgets what `name` looks like.
    pub fn forget(&mut self, name: &str) {
        self.slots.retain(|key, _| key.0 != name);
    }

    /// Drops what was not shown for the longest time.
    pub(super) fn trim(&mut self) {
        let size = |p: &Picture| p.pixels.len() * 4;
        let mut old: Vec<(u32, usize, Name)> = vec![];
        for (key, slot) in &self.slots {
            if let Slot::Ready(picture, used) = slot
                && *used != self.pass
            {
                old.push((*used, size(picture), key.clone()));
            }
        }
        let mut sum: usize = old.iter().map(|o| o.1).sum();
        if sum > KEPT {
            old.sort_by_key(|o| o.0);
            for (_, size, key) in old {
                if sum <= KEPT {
                    break;
                }
                sum -= size;
                self.slots.remove(&key);
            }
        }
        self.pass += 1;
    }
}

impl App {
    /// The icon of a feed, filling `r`; nothing while it loads.
    pub fn web_picture(&mut self, ui: &mut Ui, r: Rect, url: &str, radius: f32) {
        if url.is_empty() || !ui.sees(r) {
            return;
        }
        let r = ui.snap(r);
        let (w, h) = ui.pixels(r);
        let from = url.to_string();
        let load = move || crate::library::image(&from);
        let fit = Fit::Cover(w, h);
        if let Some(picture) = self.pictures.get(url, fit, load) {
            ui.picture(r, radius, &picture);
        } else if self.pictures.failed(url, fit) {
            ui.icon(r, icons::RSS_FEED, r.w, DIM);
        }
    }
}
