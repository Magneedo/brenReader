//! Choosing files and folders where the system has no picker of its own.

use std::path::{Path, PathBuf};

use super::feeds::dialog_id;
use super::*;

pub enum For {
    Files,
    Comic,
    Export,
}

pub struct Browse {
    what: For,
    folder: PathBuf,
    /// Name, whether it is a folder, and whether it was picked.
    entries: Vec<(String, bool, bool)>,
    path: Field,
}

const ROW: f32 = 40.0;

impl Browse {
    fn new(what: For) -> Browse {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or("/".into());
        let last = db::setting("folder").map(PathBuf::from);
        let folder = last.filter(|f| f.is_dir()).unwrap_or(home);
        let mut browse = Browse {
            what,
            folder: PathBuf::new(),
            entries: vec![],
            path: Field::default(),
        };
        browse.go(&folder);
        browse
    }

    fn go(&mut self, folder: &Path) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        self.entries = entries
            .flatten()
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    e.path().is_dir(),
                    false,
                )
            })
            .filter(|e| !e.0.starts_with('.'))
            .filter(|e| e.1 || matches!(self.what, For::Files))
            .collect();
        self.entries.sort_by_key(|e| (!e.1, e.0.to_lowercase()));
        self.folder = folder.to_path_buf();
        self.path.set(&folder.to_string_lossy());
    }
}

impl App {
    pub(super) fn pick_files(&mut self, ui: &mut Ui, folder: bool) {
        if !ui.system.pick() {
            let what = if folder { For::Comic } else { For::Files };
            self.browse = Some(Browse::new(what));
            ui.again();
        }
    }

    pub(super) fn pick_export(&mut self) {
        self.browse = Some(Browse::new(For::Export));
    }

    pub(super) fn browse_dialog(&mut self, ui: &mut Ui) {
        let Some(mut b) = self.browse.take() else {
            return;
        };
        let list = ui.id("files");
        let mut go = None;
        let mut take = None;
        let mut close = false;
        close |= ui.tall_sheet(dialog_id("browse"), 640.0, 640.0, |ui, r| {
            let mut r = r.inset(20.0, 20.0);
            let title = match b.what {
                For::Files => "Add files",
                For::Comic => "Add a folder of pictures as a comic",
                For::Export => "Folder for highlight notes",
            };
            let h = ui.title(r, title);
            r.cut_top(h + 12.0);
            let mut top = r.cut_top(46.0);
            if ui.icon_button(top.cut_left(40.0), icons::ARROW_UPWARD, "Up one folder") {
                go = b.folder.parent().map(Path::to_path_buf);
            }
            top.cut_left(8.0);
            let look = FieldLook {
                address: true,
                ..Default::default()
            };
            if ui.field(ui.id("path"), top, &mut b.path, look) == Some(Typed::Submitted) {
                let path = PathBuf::from(b.path.text.trim());
                if path.is_dir() {
                    go = Some(path);
                } else if path.is_file() && matches!(b.what, For::Files) {
                    take = Some(vec![path]);
                } else {
                    ui.toast("Nothing is there");
                }
            }
            r.cut_top(8.0);
            let mut bottom = r.cut_bottom(52.0);
            bottom.cut_top(12.0);
            let picked = b.entries.iter().filter(|e| e.2).count();
            let label = match b.what {
                For::Files if picked > 1 => format!("Add {picked} files"),
                For::Files => "Add".to_string(),
                _ => "Use this folder".to_string(),
            };
            match ui.actions(bottom, &["Cancel", &label]) {
                Some(0) => close = true,
                Some(_) if matches!(b.what, For::Files) => {
                    let picked = b.entries.iter().filter(|e| e.2);
                    let files: Vec<PathBuf> = picked.map(|e| b.folder.join(&e.0)).collect();
                    take = Some(files).filter(|f| !f.is_empty());
                }
                Some(_) => take = Some(vec![b.folder.clone()]),
                None => {}
            }
            let height = b.entries.len() as f32 * ROW;
            ui.rows(list, ROW);
            ui.scroll(list, r, height, |ui, all| {
                let first = (((r.y - all.y) / ROW).floor() - 1.0).max(0.0) as usize;
                let last = ((r.bottom() - all.y) / ROW).ceil() as usize + 1;
                for i in first..last.min(b.entries.len()) {
                    let (name, folder, picked) = b.entries[i].clone();
                    let place = rect(all.x, all.y + i as f32 * ROW, all.w, ROW);
                    let tap = ui.row(ui.id(("file", i)), place, picked);
                    let mut inside = place.inset(8.0, 0.0);
                    let icon = match folder {
                        true => icons::FOLDER,
                        false => icons::INSERT_DRIVE_FILE,
                    };
                    ui.icon(
                        inside.cut_left(24.0),
                        icon,
                        20.0,
                        if picked { TEXT } else { DIM },
                    );
                    inside.cut_left(10.0);
                    ui.label(inside, &name, Style::new(14.0), TEXT);
                    if tap.clicked && folder {
                        go = Some(b.folder.join(&name));
                    } else if tap.clicked {
                        b.entries[i].2 = !picked;
                        ui.again();
                        // Twice in a row means this one.
                        if ui.clicks().1 == 2 {
                            take = Some(vec![b.folder.join(&name)]);
                        }
                    }
                }
            });
        });
        if let Some(folder) = go {
            b.go(&folder);
            ui.set_offset(list, 0.0);
        }
        if let Some(files) = take {
            save("folder", b.folder.to_string_lossy());
            match b.what {
                For::Export => self.set_export(&files[0]),
                _ => self.add_files(files),
            }
            ui.again();
        } else if close {
            ui.again();
        } else {
            self.browse = Some(b);
        }
    }
}
