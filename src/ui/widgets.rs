//! The widgets every page is made of.

use super::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Filled,
    Outlined,
    Plain,
}

impl Ui {
    // --- Text ---

    /// One line, in the middle of `r`'s height; returns its width.
    pub fn label(&mut self, r: Rect, text: &str, style: Style, color: u32) -> f32 {
        self.label_at(r, text, style, color, Align::Left)
    }

    pub fn label_at(&mut self, r: Rect, text: &str, style: Style, color: u32, align: Align) -> f32 {
        if !self.sees(r) || text.is_empty() {
            return 0.0;
        }
        self.say(r, text);
        let shape = Shape {
            align,
            lines: 1,
            ..Shape::new(r.w)
        };
        let line = text.lines().next().unwrap_or("");
        let layout = self
            .fonts
            .layout(line, &[Run::new(line.len(), style, color)], shape);
        self.draw(&layout, r.x, r.y + (r.h - layout.height) / 2.0);
        layout.width
    }

    /// Wrapped text from the top of `r`; returns its height.
    pub fn paragraph(
        &mut self,
        r: Rect,
        text: &str,
        style: Style,
        color: u32,
        lines: usize,
    ) -> f32 {
        let layout = self.wrap(text, style, color, r.w, lines);
        self.say(rect(r.x, r.y, r.w, layout.height), text);
        self.draw(&layout, r.x, r.y);
        layout.height
    }

    pub fn wrap(
        &mut self,
        text: &str,
        style: Style,
        color: u32,
        width: f32,
        lines: usize,
    ) -> Layout {
        let shape = Shape {
            lines,
            ..Shape::new(width)
        };
        let run = Run::new(text.len(), style, color);
        self.fonts.layout(text, &[run], shape)
    }

    pub fn title(&mut self, r: Rect, text: &str) -> f32 {
        self.paragraph(r, text, Style::new(22.0), TEXT, usize::MAX)
    }

    pub fn icon(&mut self, r: Rect, icon: char, size: f32, color: u32) {
        let mut buffer = [0; 4];
        let word = self
            .fonts
            .word(Style::icon(size), icon.encode_utf8(&mut buffer), false);
        let at = r.center(size, size);
        self.canvas
            .word(&word, size, color, at.x, at.y + size, self.clip);
    }

    // --- Buttons ---

    /// The line around something, which shows when the keyboard is there.
    pub fn edge(&mut self, r: Rect, radius: f32, focused: bool) {
        match focused {
            true => self.border(r, radius, MARK, BORDER),
            false => self.border(r, radius, LINE, EDGE),
        }
    }

    fn ring(&mut self, r: Rect, radius: f32, color: u32) {
        self.border(r, radius, color, BORDER);
    }

    pub fn button_width(&mut self, icon: Option<char>, label: &str) -> f32 {
        let text = self.fonts.width(Style::new(14.0).bold(), label);
        (text + if icon.is_some() { 26.0 } else { 0.0 } + 40.0).ceil()
    }

    pub fn button(&mut self, r: Rect, kind: Kind, icon: Option<char>, label: &str) -> bool {
        self.button_if(r, kind, icon, label, true)
    }

    pub fn button_if(
        &mut self,
        r: Rect,
        kind: Kind,
        icon: Option<char>,
        label: &str,
        on: bool,
    ) -> bool {
        let tap = match on {
            true => self.tap(self.id(("button", label)), r),
            false => Tap::default(),
        };
        let radius = r.h / 2.0;
        let (fill, text) = match (kind, on) {
            (Kind::Filled, true) => (Some(ACCENT), TEXT),
            (Kind::Filled, false) => (Some(LINE), DIM),
            (_, true) => (None, TEXT),
            (_, false) => (None, TEXT & 0xffffff | 0x60000000),
        };
        if let Some(color) = fill {
            self.fill(r, radius, color);
        }
        if tap.over || tap.down {
            self.fill(r, radius, PRESSED);
        }
        if kind == Kind::Outlined {
            self.edge(r, radius, false);
        }
        if tap.focused {
            self.ring(r, radius, if fill.is_some() { TEXT } else { MARK });
        }
        let style = Style::new(14.0).bold();
        let shown = icon.is_some() as u8 as f32 * 26.0;
        let width = self.fonts.width(style, label) + shown;
        let mut inside = r.inset(((r.w - width) / 2.0).max(4.0), 0.0);
        if let Some(icon) = icon {
            let place = inside.cut_left(26.0);
            self.icon(rect(place.x, place.y, 18.0, place.h), icon, 18.0, text);
        }
        inside.w += 1.0;
        self.label(inside, label, style, text);
        tap.clicked
    }

    /// Buttons at the right, the last one being what is meant to happen.
    pub fn actions(&mut self, mut r: Rect, labels: &[&str]) -> Option<usize> {
        let mut clicked = None;
        for (i, label) in labels.iter().enumerate().rev() {
            let last = i + 1 == labels.len();
            let width = self.button_width(None, label);
            let place = r.cut_right(width);
            r.cut_right(8.0);
            let kind = if last { Kind::Filled } else { Kind::Plain };
            if self.button(place, kind, None, label) {
                clicked = Some(i);
            }
        }
        clicked
    }

    pub fn icon_button(&mut self, r: Rect, icon: char, tip: &str) -> bool {
        self.icon_tap(r, icon, tip, TEXT).clicked
    }

    pub fn icon_tap(&mut self, r: Rect, icon: char, tip: &str, color: u32) -> Tap {
        let tap = self.tap(self.id(("icon", tip)), r);
        let round = r.center(r.w.min(40.0), r.h.min(40.0));
        if tap.over || tap.down {
            self.fill(round, 20.0, PRESSED);
        }
        if tap.focused {
            self.ring(round, 20.0, MARK);
        }
        self.icon(r, icon, 24.0, color);
        self.tip(&tap, r, tip);
        tap
    }

    /// A row of a list: filled when selected or focused.
    pub fn row(&mut self, id: Id, r: Rect, selected: bool) -> Tap {
        let tap = self.tap(id, r);
        if selected {
            self.say(r, "Selected");
        }
        // On a card, [`BORDER`] inside its line: round like its corners.
        let round = !PAPER && self.surface == CARD;
        let radius = if round { 9.0 } else { 0.0 };
        if selected || tap.focused {
            self.fill(r, radius, ACCENT);
        } else if tap.over || tap.down {
            self.fill(r, radius, HOVER);
        }
        tap
    }

    /// A row with an icon, a title and a second line.
    pub fn tile(&mut self, id: Id, r: Rect, icon: char, title: &str, more: &str) -> Tap {
        let tap = self.row(id, r, false);
        let mut inside = r.inset(16.0, 0.0);
        if icon != '\0' {
            let place = inside.cut_left(40.0);
            self.icon(rect(place.x, place.y, 24.0, place.h), icon, 24.0, DIM);
        }
        self.two_lines(inside, title, more);
        tap
    }

    pub fn two_lines(&mut self, mut r: Rect, title: &str, more: &str) {
        if more.is_empty() {
            self.label(r, title, Style::new(16.0), TEXT);
            return;
        }
        let height = 44.0;
        r = r.center(r.w, height);
        self.label(r.cut_top(24.0), title, Style::new(16.0), TEXT);
        self.label(r, more, Style::new(14.0), DIM);
    }

    pub fn switch(&mut self, id: Id, r: Rect, on: bool, label: &str, more: &str) -> bool {
        let tap = self.row(id, r, false);
        let mut inside = r.inset(16.0, 0.0);
        let track = inside.cut_right(52.0).center(52.0, 32.0);
        inside.cut_right(16.0);
        self.two_lines(inside, label, more);
        self.fill(track, 16.0, if on && !tap.focused { ACCENT } else { BACK });
        let edge = if PAPER { 2.0 } else { EDGE };
        self.border(track, 16.0, if on { TEXT } else { LINE }, edge);
        let size = if on { 24.0 } else { 16.0 };
        let x = if on {
            track.right() - 28.0
        } else {
            track.x + 8.0
        };
        let knob = rect(x, track.y + (32.0 - size) / 2.0, size, size);
        self.fill(knob, size / 2.0, if on { TEXT } else { DIM });
        self.say(track, if on { "On" } else { "Off" });
        tap.clicked
    }

    /// Buttons of which one is chosen.
    pub fn segments(&mut self, r: Rect, options: &[(char, &str)], chosen: usize) -> Option<usize> {
        let (mut clicked, mut ring) = (None, None);
        let width = r.w / options.len() as f32;
        // Only the outer ends are round.
        let radius = r.h / 2.0;
        for (i, (icon, label)) in options.iter().enumerate() {
            let place = rect(r.x + width * i as f32, r.y, width, r.h);
            let tap = self.tap(self.id(("segment", label, i)), place);
            if i == chosen {
                self.say(place, "Selected");
            }
            let (first, last) = (i == 0, i + 1 == options.len());
            let wide = rect(
                if first { place.x } else { place.x - radius },
                place.y,
                width + if first { 0.0 } else { radius } + if last { 0.0 } else { radius },
                place.h,
            );
            let color = match (i == chosen, tap.over) {
                (true, _) => Some(ACCENT),
                (false, true) => Some(PRESSED),
                _ => None,
            };
            if let Some(color) = color {
                self.clipped(place, |ui| ui.fill(wide, radius, color));
            }
            if tap.focused {
                ring = Some((place, wide, if i == chosen { TEXT } else { MARK }));
            }
            if i > 0 {
                self.line(rect(place.x - EDGE / 2.0, r.y, EDGE, r.h));
            }
            let text = if i == chosen { TEXT } else { DIM };
            let style = Style::new(14.0);
            let mut inside = place.inset(6.0, 0.0);
            if *icon != '\0' {
                let label_width = self.fonts.width(style, label);
                if label.is_empty() || label_width + 26.0 > inside.w {
                    self.icon(inside, *icon, 20.0, text);
                    self.say(place, label);
                    clicked = clicked.or(tap.clicked.then_some(i));
                    continue;
                }
                inside = inside.center(label_width + 27.0, r.h);
                let place = inside.cut_left(26.0);
                self.icon(rect(place.x, place.y, 20.0, place.h), *icon, 20.0, text);
            }
            self.label_at(inside, label, style, text, Align::Center);
            clicked = clicked.or(tap.clicked.then_some(i));
        }
        self.edge(r, radius, false);
        if let Some((place, wide, color)) = ring {
            self.clipped(place, |ui| {
                ui.border(wide, radius, color, BORDER);
                if wide.x < place.x {
                    ui.fill(rect(place.x, place.y, BORDER, place.h), 0.0, color);
                }
                if wide.right() > place.right() {
                    let end = rect(place.right() - BORDER, place.y, BORDER, place.h);
                    ui.fill(end, 0.0, color);
                }
            });
        }
        clicked
    }

    /// A slider with `steps` places between `from` and `to`.
    pub fn slider(
        &mut self,
        id: Id,
        r: Rect,
        value: f32,
        (from, to): (f32, f32),
        steps: usize,
    ) -> Option<f32> {
        let tap = self.sense(id, r, TAP | DRAG | FOCUS);
        let track = r.inset(12.0, 0.0);
        let part = ((value - from) / (to - from)).clamp(0.0, 1.0);
        let bar = track.center(track.w, 4.0);
        self.fill(bar, 2.0, LINE);
        self.fill(rect(bar.x, bar.y, bar.w * part, bar.h), 2.0, TEXT);
        let knob = rect(
            track.x + track.w * part - 10.0,
            r.y + r.h / 2.0 - 10.0,
            20.0,
            20.0,
        );
        self.fill(knob, 10.0, TEXT);
        if tap.focused {
            self.ring(knob.inset(-5.0, -5.0), 15.0, MARK);
        }
        let step = (to - from) / steps as f32;
        if self.focused() == Some(id) {
            let by = self.pressed(Key::Right) as i32 - self.pressed(Key::Left) as i32;
            if by != 0 {
                return Some((value + step * by as f32).clamp(from, to));
            }
        }
        let at = match self.drag(id) {
            Some(drag) => Some(drag.at.0),
            None => tap.clicked.then_some(self.clicks().0.0),
        };
        let part = (at? - track.x) / track.w;
        let next = from + (part * steps as f32).round().clamp(0.0, steps as f32) * step;
        (next != value).then_some(next)
    }

    /// Shows a choice that opens a menu.
    pub fn choice(&mut self, r: Rect, label: &str, value: &str) -> Option<Id> {
        let id = self.id(("choice", label));
        let tap = self.tap(id, r);
        if tap.over {
            self.fill(r, 12.0, HOVER);
        }
        self.edge(r, 12.0, tap.focused);
        self.caption(r, label, DIM);
        let mut inside = r.inset(14.0, 0.0);
        let arrow = inside.cut_right(24.0);
        self.icon(arrow, icons::EXPAND_MORE, 24.0, DIM);
        self.label(inside, value, Style::new(16.0), TEXT);
        tap.clicked.then_some(id)
    }

    /// A small label that sits on the border of `r`.
    pub(super) fn caption(&mut self, r: Rect, label: &str, color: u32) {
        if label.is_empty() {
            return;
        }
        let style = Style::new(12.0);
        let width = self.fonts.width(style, label).min(r.w - 32.0);
        let place = rect(r.x + 12.0, r.y - 7.0, width + 8.0, 16.0);
        self.fill(place, 0.0, self.surface);
        self.label(
            rect(place.x + 4.0, place.y, width + 1.0, 16.0),
            label,
            style,
            color,
        );
    }

    // --- Progress ---

    pub fn progress(&mut self, r: Rect, part: f32) {
        self.fill(r, r.h / 2.0, LINE);
        let width = r.w * part.clamp(0.0, 1.0);
        self.fill(rect(r.x, r.y, width, r.h), r.h / 2.0, TEXT);
    }

    /// Something is going on, and nobody knows for how long.
    pub fn busy(&mut self, r: Rect) {
        self.say(r, "Loading");
        if PAPER {
            return self.icon(r, icons::SYNC, 24.0, DIM);
        }
        let step = (self.now * 8.0) as usize;
        for i in 0..8 {
            let turn = i as f32 / 8.0 * std::f32::consts::TAU;
            let at = r
                .center(4.0, 4.0)
                .moved(turn.sin() * 9.0, -turn.cos() * 9.0);
            let age = (step + 8 - i) % 8;
            self.fill(at, 2.0, blend(TEXT, LINE, age as f32 / 7.0));
        }
        self.wake_at((step + 1) as f64 / 8.0);
    }

    /// What a page says when it has nothing to show.
    pub fn empty(&mut self, r: Rect, icon: char, text: &str) {
        let width = r.w.min(420.0) - 32.0;
        let shape = Shape {
            align: Align::Center,
            ..Shape::new(width)
        };
        let run = Run::new(text.len(), Style::new(14.0), DIM);
        let layout = self.fonts.layout(text, &[run], shape);
        let place = r.center(width, layout.height + 64.0);
        self.icon(rect(place.x, place.y, place.w, 48.0), icon, 48.0, LINE);
        self.say(place, text);
        self.draw(&layout, place.x, place.y + 64.0);
    }

    // --- Scrolling ---

    /// Shows a part of something `height` tall; `body` gets where all of it lies.
    pub fn scroll<R>(
        &mut self,
        id: Id,
        view: Rect,
        height: f32,
        body: impl FnOnce(&mut Ui, Rect) -> R,
    ) -> R {
        let max = (height - view.h).max(0.0);
        let known = self.scrolls.entry(id).or_default();
        known.max = max;
        known.view = view.h;
        known.offset = known.offset.min(max);
        let offset = known.offset;
        if max > 0.0 {
            self.hits.push(Hit {
                id,
                rect: self.clip.common(&view),
                sense: SCROLL,
                layer: self.layer,
                scroll: None,
            });
            self.page_keys(id, view);
        }
        let pull = (self.scrolls[&id].pull * 0.5).min(PULL * 0.6);
        if pull > 0.0 {
            let icon = rect(view.x, view.y + pull - 34.0, view.w, 28.0);
            let color = if pull >= PULL * 0.5 { TEXT } else { DIM };
            self.clipped(view, |ui| ui.icon(icon, icons::SYNC, 24.0, color));
        }
        let outer = self.scroll.replace(id);
        let result = self.clipped(view, |ui| {
            body(ui, rect(view.x, view.y - offset + pull, view.w, height))
        });
        self.scroll = outer;
        if max > 0.0 {
            self.scrollbar(id, view, height);
        }
        result
    }

    /// Like [`Ui::scroll`] for content that says how tall it is once drawn.
    pub fn scroll_free(&mut self, id: Id, view: Rect, body: impl FnOnce(&mut Ui, Rect) -> f32) {
        let height = self.heights.get(&id).copied().unwrap_or(view.h);
        let now = self.scroll(id, view, height, body);
        if (now - height).abs() > 0.5 {
            self.heights.insert(id, now);
            self.again = true;
        }
    }

    /// Has a page of what scrolls end between its rows, which are this high.
    pub fn rows(&mut self, id: Id, height: f32) {
        self.scrolls.entry(id).or_default().row = height;
    }

    /// Where a page back and a page on lead from here.
    pub fn leads(&mut self, id: Id, back: f32, on: f32) {
        self.scrolls.entry(id).or_default().leads = Some((back, on));
    }

    /// How tall something was in the last pass.
    pub fn known_height(&self, id: Id, usual: f32) -> f32 {
        self.heights.get(&id).copied().unwrap_or(usual)
    }

    pub fn set_height(&mut self, id: Id, height: f32) {
        if self.heights.insert(id, height) != Some(height) {
            self.again = true;
        }
    }

    pub fn offset(&self, id: Id) -> f32 {
        self.scrolls.get(&id).map_or(0.0, |s| s.offset)
    }

    /// Where it will be once it has stopped.
    pub fn goal(&self, id: Id) -> f32 {
        let known = self.scrolls.get(&id);
        known.map_or(0.0, |s| s.aim.map_or(s.offset, |aim| aim.1))
    }

    pub fn set_offset(&mut self, id: Id, offset: f32) {
        let s = self.scrolls.entry(id).or_default();
        // The end is not known before the content was laid out.
        s.offset = offset.max(0.0);
        (s.speed, s.aim) = (0.0, None);
        self.again = true;
    }

    /// Scrolls there in a moment; false when it is there already.
    pub fn glide_to(&mut self, id: Id, offset: f32) -> bool {
        let now = self.now;
        let s = self.scrolls.entry(id).or_default();
        let to = offset.clamp(0.0, s.max);
        if (to - s.offset).abs() <= 1.0 {
            return false;
        }
        s.speed = 0.0;
        if PAPER {
            s.offset = to;
            self.again = true;
            return true;
        }
        s.aim = Some((s.offset, to, now));
        self.again_soon();
        true
    }

    /// How far it can scroll.
    pub fn reach(&self, id: Id) -> f32 {
        self.scrolls.get(&id).map_or(0.0, |s| s.max)
    }

    fn page_keys(&mut self, id: Id, view: Rect) {
        let focus = self.focus[self.top];
        let focus = self
            .before
            .iter()
            .find(|h| Some(h.id) == focus && h.sense & FOCUS != 0);
        let mine = match focus {
            Some(hit) => hit.scroll == Some(id),
            None => self.pointer.is_none_or(|p| view.has(p)),
        };
        if !mine || self.key.is_none() {
            return;
        }
        let keys = [Key::PageDown, Key::PageUp, Key::Home, Key::End];
        let Some(key) = keys.into_iter().find(|key| self.pressed(*key)) else {
            return;
        };
        if let Some(s) = self.scrolls.get_mut(&id) {
            match key {
                Key::PageDown => s.turn(1.0),
                Key::PageUp => s.turn(-1.0),
                Key::Home => s.offset = 0.0,
                _ => s.offset = s.max,
            }
            self.again = true;
        }
    }

    fn scrollbar(&mut self, id: Id, view: Rect, height: f32) {
        let s = self.scrolls[&id];
        let recent = self.now - s.moved < 0.8 && s.moved > 0.0;
        let near = !self.touch && self.pointer.is_some_and(|p| view.has(p));
        if !PAPER && !recent && !near {
            return;
        }
        if recent && !PAPER {
            self.wake_at(s.moved + 0.8);
        }
        let thumb = (view.h * view.h / height).max(32.0).min(view.h);
        let room = view.h - thumb;
        let y = view.y + room * (s.offset / s.max.max(1.0));
        let strip = rect(view.right() - 12.0, view.y, 12.0, view.h);
        let bar = self.id(("bar", id));
        let tap = match self.touch {
            true => Tap::default(),
            false => self.sense(bar, strip, DRAG),
        };
        if tap.down {
            self.heights.insert(bar, s.offset);
        }
        if let Some(drag) = self.drag(bar) {
            let from = self.heights.get(&bar).copied().unwrap_or(s.offset);
            let by = (drag.at.1 - drag.start.1) / room.max(1.0) * s.max;
            self.set_offset(id, (from + by).clamp(0.0, s.max));
        }
        let wide = if tap.over || tap.down { 8.0 } else { 4.0 };
        let place = rect(view.right() - wide - 2.0, y, wide, thumb);
        self.fill(place, wide / 2.0, DIM & 0xffffff | 0x99000000);
    }

    // --- Panels ---

    /// A soft shadow, as mail's menus have.
    fn shadow(&mut self, r: Rect) {
        const SOFT: f32 = 14.0;
        let place = r.moved(0.0, 8.0).inset(-SOFT, -SOFT);
        let radius = self.round(12.0) + SOFT;
        self.canvas
            .shadow(place, self.clip, radius, 0x73000000, 2.0 * SOFT);
    }

    /// Something above the page, which is dimmed unless it comes up by `rise`
    /// 0; true when it should close.
    fn panel(&mut self, id: Id, r: Rect, rise: f32, body: impl FnOnce(&mut Ui, Rect)) -> bool {
        self.above(|ui| {
            let window = ui.window();
            let outside = ui.id(("outside", id));
            if rise > 0.0 {
                if !ui.before.iter().any(|h| h.id == outside) {
                    ui.start(id, (0.0, rise), vec![]);
                }
                let shade = (0x8a as f32 * (1.0 - ui.way(id))) as u32;
                if !PAPER {
                    ui.fill(window, 0.0, shade << 24);
                }
            } else if !PAPER {
                ui.shadow(r);
            }
            let tap = ui.sense(outside, window, TAP | SCRIM);
            ui.moving(id, window, |ui| {
                // The panel itself swallows clicks.
                ui.sense(ui.id(("inside", id)), r, DRAG);
                ui.fill(r, 12.0, CARD);
                let under = std::mem::replace(&mut ui.surface, CARD);
                ui.clipped(r, |ui| ui.scoped(id, |ui| body(ui, r)));
                ui.surface = under;
                ui.edge(r, 12.0, false);
            });
            tap.clicked || ui.pressed(Key::Escape)
        })
    }

    /// A dialog as tall as what `body` puts in it, which returns that height.
    pub fn modal(&mut self, id: Id, width: f32, body: impl FnOnce(&mut Ui, Rect) -> f32) -> bool {
        self.fitted(id, width, 24.0, false, body)
    }

    /// A dialog at the bottom of the window.
    pub fn sheet(&mut self, id: Id, width: f32, body: impl FnOnce(&mut Ui, Rect) -> f32) -> bool {
        self.fitted(id, width, 16.0, true, body)
    }

    fn fitted(
        &mut self,
        id: Id,
        width: f32,
        pad: f32,
        low: bool,
        body: impl FnOnce(&mut Ui, Rect) -> f32,
    ) -> bool {
        let content = self.id(("content", id));
        let known = self.heights.get(&content).copied().unwrap_or(100.0);
        let mut room = self.window();
        room.cut_top(self.insets[0] + 24.0);
        room.cut_bottom(self.insets[2].max(self.keyboard) + if low { 8.0 } else { 24.0 });
        let height = (known + 2.0 * pad).min(room.h);
        let width = width.min(room.w - 16.0);
        let mut place = room.center(width, height);
        if low {
            place.y = room.bottom() - height;
        }
        self.panel(id, place, if low { height } else { 24.0 }, |ui, r| {
            ui.scroll_free(content, r.inset(BORDER, pad), |ui, r| {
                body(ui, r.inset(pad - BORDER, 0.0))
            });
        })
    }

    /// A sheet of a fixed size, for a list that scrolls by itself.
    pub fn tall_sheet(
        &mut self,
        id: Id,
        width: f32,
        height: f32,
        body: impl FnOnce(&mut Ui, Rect),
    ) -> bool {
        let mut room = self.window();
        room.cut_top(self.insets[0] + 24.0);
        room.cut_bottom(self.insets[2].max(self.keyboard) + 8.0);
        let height = height.min(room.h);
        let mut place = room.center(width.min(room.w - 16.0), height);
        place.y = room.bottom() - height;
        self.panel(id, place, height, |ui, r| body(ui, r.inset(BORDER, BORDER)))
    }

    /// `Some(None)` when the menu was left without a choice.
    pub(super) fn menu_panel(
        &mut self,
        id: Id,
        at: Rect,
        items: &[MenuItem],
        selected: Option<usize>,
    ) -> Option<Option<usize>> {
        const ROW: f32 = 44.0;
        let style = Style::new(15.0);
        let icons = items.iter().any(|i| i.icon != '\0') || selected.is_some();
        let widest = items.iter().map(|i| self.fonts.width(style, &i.label));
        let widest = widest.fold(0.0, f32::max);
        let width = widest + 34.0 + if icons { 36.0 } else { 0.0 };
        let window = self.window().inset(8.0, 8.0);
        let width = width.ceil().max(112.0).max(at.w.min(280.0)).min(window.w);
        let all = items.len() as f32 * ROW;
        let height = (all + 12.0).min(window.h);
        let y = match at.bottom() + height <= window.bottom() {
            true => at.bottom(),
            false if at.y - height >= window.y => at.y - height,
            false => window.bottom() - height,
        };
        let x = at.x.min(window.right() - width).max(window.x);
        let mut result = None;
        let list = self.id(("menu", id));
        let open = self.is_top() && self.focus[self.top].is_none();
        let shown = selected.and_then(|s| items.iter().position(|i| i.value == s));
        if self.heights.insert(list, 1.0).is_none() {
            // Opens at the choice made before.
            let first = shown.unwrap_or(0) as f32 * ROW - height / 2.0 + ROW;
            self.set_offset(list, first);
        }
        let closed = self.panel(id, rect(x, y, width, height), 0.0, |ui, r| {
            ui.scroll(list, r.inset(BORDER, 6.0), all, |ui, r| {
                for (i, item) in items.iter().enumerate() {
                    let place = rect(r.x, r.y + i as f32 * ROW, r.w, ROW);
                    let row = ui.id(i);
                    if open && ui.keys && i == shown.unwrap_or(0) {
                        ui.wanted = Some(row);
                    }
                    let tap = ui.row(row, place, false);
                    let mut inside = place.inset(14.0, 0.0);
                    if icons {
                        let icon = match selected {
                            Some(s) if s == item.value && item.icon == '\0' => icons::CHECK,
                            _ => item.icon,
                        };
                        let place = inside.cut_left(36.0);
                        if icon != '\0' {
                            ui.icon(rect(place.x, place.y, 22.0, place.h), icon, 22.0, TEXT);
                        }
                    }
                    ui.label(inside, &item.label, style, TEXT);
                    if tap.clicked {
                        result = Some(Some(item.value));
                    }
                }
            });
        });
        if closed && result.is_none() {
            result = Some(None);
        }
        if result.is_some() {
            self.heights.remove(&list);
        }
        result
    }

    pub(super) fn toast_panel(&mut self, text: &str) {
        let style = Style::new(14.0);
        let width = (self.width - 32.0).min(560.0) - 32.0;
        let layout = self.wrap(text, style, TEXT, width, 6);
        let (w, h) = (layout.width + 33.0, layout.height + 28.0);
        let low = self.insets[2].max(self.keyboard) + 88.0;
        let place = rect((self.width - w) / 2.0, self.height - low - h, w, h);
        self.clip = self.window();
        self.fill(place, 12.0, ACCENT);
        self.apart = true;
        self.say(place, text);
        self.apart = false;
        self.draw(&layout, place.x + 16.0, place.y + 14.0);
    }

    pub(super) fn tip_panel(&mut self, at: Rect, text: &str) {
        let layout = self.wrap(text, Style::new(12.0), TEXT, 300.0, 3);
        let (w, h) = (layout.width + 21.0, layout.height + 14.0);
        let x = (at.x + (at.w - w) / 2.0).min(self.width - w - 4.0).max(4.0);
        let below = at.bottom() + 6.0;
        let y = if below + h > self.height {
            at.y - h - 6.0
        } else {
            below
        };
        self.clip = self.window();
        let place = rect(x, y, w, h);
        self.fill(place, 8.0, BACK);
        self.border(place, 8.0, LINE, if PAPER { 2.0 } else { EDGE });
        self.draw(&layout, x + 10.0, y + 7.0);
    }
}
