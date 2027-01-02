//! Painting: shapes are listed first, compared with the list of the frame
//! before, and only the part of the window that changed is painted.

use std::sync::Arc;

use super::text::{Fonts, Word};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn has(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    /// Smaller by `x` at both sides and `y` above and below.
    pub fn inset(&self, x: f32, y: f32) -> Rect {
        let (w, h) = ((self.w - 2.0 * x).max(0.0), (self.h - 2.0 * y).max(0.0));
        rect(self.x + x, self.y + y, w, h)
    }
    pub fn moved(&self, x: f32, y: f32) -> Rect {
        rect(self.x + x, self.y + y, self.w, self.h)
    }
    /// A box of this size in the middle.
    pub fn center(&self, w: f32, h: f32) -> Rect {
        rect(
            self.x + (self.w - w) / 2.0,
            self.y + (self.h - h) / 2.0,
            w,
            h,
        )
    }
    // Each of these cuts a strip off this rectangle and returns it.
    pub fn cut_top(&mut self, h: f32) -> Rect {
        let strip = rect(self.x, self.y, self.w, h.min(self.h).max(0.0));
        self.y += strip.h;
        self.h -= strip.h;
        strip
    }
    pub fn cut_bottom(&mut self, h: f32) -> Rect {
        let h = h.min(self.h).max(0.0);
        self.h -= h;
        rect(self.x, self.bottom(), self.w, h)
    }
    pub fn cut_left(&mut self, w: f32) -> Rect {
        let strip = rect(self.x, self.y, w.min(self.w).max(0.0), self.h);
        self.x += strip.w;
        self.w -= strip.w;
        strip
    }
    pub fn cut_right(&mut self, w: f32) -> Rect {
        let w = w.min(self.w).max(0.0);
        self.w -= w;
        rect(self.right(), self.y, w, self.h)
    }
    pub fn common(&self, other: &Rect) -> Rect {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let w = self.right().min(other.right()) - x;
        let h = self.bottom().min(other.bottom()) - y;
        rect(x, y, w.max(0.0), h.max(0.0))
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
}

/// Whole pixels of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Area {
    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
    fn common(&self, o: &Area) -> Area {
        Area {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }
    fn join(&self, o: &Area) -> Area {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Area {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }
}

/// A picture ready to be copied to the window.
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// 0xAARRGGBB; the alpha of an opaque picture is not looked at.
    pub pixels: Vec<u32>,
    pub opaque: bool,
}

#[derive(Clone)]
enum Shape {
    /// 0xAARRGGBB.
    Fill(u32),
    Border(u32, f32),
    /// A color as before, and over how many pixels it fades.
    Shadow(u32, f32),
    Word(Arc<Word>, f32, u32, f32, f32),
    Picture(Arc<Picture>),
}

#[derive(Clone)]
pub struct Item {
    area: Area,
    clip: Area,
    radius: f32,
    shape: Shape,
}

impl Item {
    /// The same elsewhere, as far as `view` shows it.
    fn moved(&self, (x, y): (i32, i32), view: &Area) -> Item {
        let place = |a: &Area| Area {
            x0: a.x0 + x,
            y0: a.y0 + y,
            x1: a.x1 + x,
            y1: a.y1 + y,
        };
        let mut item = self.clone();
        item.area = place(&self.area);
        item.clip = place(&self.clip).common(view);
        if let Shape::Word(_, _, _, left, base) = &mut item.shape {
            *left += x as f32;
            *base += y as f32;
        }
        item
    }
}

impl PartialEq for Item {
    fn eq(&self, o: &Item) -> bool {
        self.area == o.area
            && self.clip == o.clip
            && self.radius == o.radius
            && match (&self.shape, &o.shape) {
                (Shape::Fill(a), Shape::Fill(b)) => a == b,
                (Shape::Border(a, w), Shape::Border(b, v)) => a == b && w == v,
                (Shape::Shadow(a, w), Shape::Shadow(b, v)) => a == b && w == v,
                (Shape::Word(a, s, c, x, y), Shape::Word(b, t, d, z, w)) => {
                    Arc::ptr_eq(a, b) && s == t && c == d && x == z && y == w
                }
                (Shape::Picture(a), Shape::Picture(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

#[derive(Default)]
pub struct Canvas {
    pub scale: f32,
    pub width: i32,
    pub height: i32,
    items: Vec<Item>,
    shown: Vec<Item>,
    /// Which of them belong together: a name, the first and the last.
    groups: Vec<(u64, usize, usize)>,
    shown_groups: Vec<(u64, usize, usize)>,
    /// What the last frames painted, newest first.
    painted: [Area; 3],
    stale: bool,
}

impl Canvas {
    pub fn resize(&mut self, width: i32, height: i32, scale: f32) {
        if (self.width, self.height, self.scale) != (width, height, scale) {
            (self.width, self.height, self.scale) = (width, height, scale);
            self.stale = true;
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.groups.clear();
    }

    /// How many shapes there are so far.
    pub fn count(&self) -> usize {
        self.items.len()
    }

    /// Makes the shapes from `start` on a group.
    pub fn group(&mut self, id: u64, start: usize) {
        self.groups.push((id, start, self.items.len()));
    }

    /// What the window shows of a group.
    pub fn shown(&self, id: u64) -> Vec<Item> {
        let group = self.shown_groups.iter().find(|g| g.0 == id);
        group.map_or(vec![], |g| self.shown[g.1..g.2].to_vec())
    }

    /// Moves the shapes from `start` on by `left` (1 to 0) of the way `from`
    /// somewhere, and has `old` go ahead of them. Returns them as they were.
    pub fn slide(
        &mut self,
        start: usize,
        from: (f32, f32),
        left: f32,
        old: &[Item],
        view: Rect,
    ) -> Vec<Item> {
        // The groups among them are no longer what they were.
        self.groups.retain(|g| g.2 <= start);
        let way = self.area(rect(0.0, 0.0, from.0, from.1));
        let view = self.area(view).common(&self.whole());
        let part = |v: i32| (v as f32 * left).round() as i32;
        let by = (part(way.x1), part(way.y1));
        let still = self.items.split_off(start);
        let new = still.iter().map(|i| i.moved(by, &view));
        let ahead = (by.0 - way.x1, by.1 - way.y1);
        let old = old.iter().map(|i| i.moved(ahead, &view));
        let seen = |i: &Item| !i.area.common(&i.clip).is_empty();
        self.items.extend(new.chain(old).filter(seen));
        still
    }

    /// Has the next frame painted in full.
    pub fn forget(&mut self) {
        self.stale = true;
    }

    fn area(&self, r: Rect) -> Area {
        let s = self.scale;
        Area {
            x0: (r.x * s).round() as i32,
            y0: (r.y * s).round() as i32,
            x1: (r.right() * s).round() as i32,
            y1: (r.bottom() * s).round() as i32,
        }
    }

    fn whole(&self) -> Area {
        Area {
            x0: 0,
            y0: 0,
            x1: self.width,
            y1: self.height,
        }
    }

    fn push(&mut self, r: Rect, clip: Rect, radius: f32, shape: Shape) {
        let item = Item {
            area: self.area(r),
            clip: self.area(clip).common(&self.whole()),
            radius: (radius * self.scale).round(),
            shape,
        };
        if !item.area.common(&item.clip).is_empty() {
            self.items.push(item);
        }
    }

    pub fn fill(&mut self, r: Rect, clip: Rect, radius: f32, color: u32) {
        self.push(r, clip, radius, Shape::Fill(color));
    }

    pub fn border(&mut self, r: Rect, clip: Rect, radius: f32, color: u32, width: f32) {
        let width = (width * self.scale).round().max(1.0);
        self.push(r, clip, radius, Shape::Border(color, width));
    }

    pub fn picture(&mut self, r: Rect, clip: Rect, radius: f32, picture: &Arc<Picture>) {
        self.push(r, clip, radius, Shape::Picture(picture.clone()));
    }

    /// The shadow of a box: nothing at the edges of `r`, all of `color` from
    /// `soft` further in. That far in the box has to cover it.
    pub fn shadow(&mut self, r: Rect, clip: Rect, radius: f32, color: u32, soft: f32) {
        self.push(r, clip, radius, Shape::Shadow(color, soft * self.scale));
    }

    /// A word whose baseline starts at (x, y).
    pub fn word(&mut self, word: &Arc<Word>, size: f32, color: u32, x: f32, y: f32, clip: Rect) {
        let room = rect(
            x - size * 0.4,
            y - size * 1.4,
            word.width + size * 0.8,
            size * 2.2,
        );
        let s = self.scale;
        // Baselines sit on whole pixels, like the glyphs drawn for them.
        let shape = Shape::Word(word.clone(), size * s, color, x * s, (y * s).round());
        self.push(room, clip, 0.0, shape);
    }

    /// The part that differs from what is shown.
    pub fn changed(&mut self) -> Area {
        if self.stale {
            return self.whole();
        }
        let (new, old) = (&self.items, &self.shown);
        let mut area = Area::default();
        let mut add = |i: &Item| area = area.join(&i.area.common(&i.clip));
        if new.len() == old.len() {
            for (a, b) in new.iter().zip(old).filter(|(a, b)| a != b) {
                add(a);
                add(b);
            }
            if area.is_empty() {
                // It looks the same, but may be made of other groups.
                self.shown_groups.clone_from(&self.groups);
            }
            return area;
        }
        let same = new.iter().zip(old).take_while(|(a, b)| a == b).count();
        let (new, old) = (&new[same..], &old[same..]);
        let after = new.iter().rev().zip(old.iter().rev());
        let after = after.take_while(|(a, b)| a == b).count();
        new[..new.len() - after].iter().for_each(&mut add);
        old[..old.len() - after].iter().for_each(&mut add);
        area
    }

    /// Takes over the frame that `other` painted when that is just the one
    /// wanted now, and leaves it what was shown so far; the pixels have to
    /// follow. Returns the part that differs.
    #[cfg(feature = "kobo")]
    pub fn trade(&mut self, other: &mut Canvas) -> Option<Area> {
        let size = |c: &Canvas| (c.width, c.height, c.stale);
        if size(self) != size(other) || self.stale || self.items != other.shown {
            return None;
        }
        let area = self.changed();
        std::mem::swap(&mut self.shown, &mut other.shown);
        std::mem::swap(&mut self.shown_groups, &mut other.shown_groups);
        Some(area)
    }

    /// Has the letters ready that the next frame needs.
    pub fn prepare(&self, fonts: &mut Fonts) {
        self.letters(fonts, &self.whole());
    }

    fn letters(&self, fonts: &mut Fonts, region: &Area) {
        let seen = |i: &&Item| !i.area.common(&i.clip).common(region).is_empty();
        let items = self.items.iter().filter(seen);
        fonts.prepare(items.filter_map(|item| match &item.shape {
            Shape::Word(word, size, _, x, _) => Some((&**word, *size, *x)),
            _ => None,
        }));
    }

    /// Paints what changed into `pixels`, `stride` of them to a row. They hold
    /// the frame `age` frames ago (0 when nothing is known about them).
    /// Returns the area it painted.
    pub fn paint(
        &mut self,
        fonts: &mut Fonts,
        pixels: &mut [u32],
        stride: usize,
        age: usize,
    ) -> Area {
        let changed = self.changed();
        let known = !self.stale && (1..=self.painted.len()).contains(&age);
        let region = match known {
            true => self.painted[..age - 1]
                .iter()
                .fold(changed, |a, b| a.join(b)),
            false => self.whole(),
        };
        self.painted.rotate_right(1);
        self.painted[0] = changed;
        self.letters(fonts, &region);
        let fonts = &*fonts;
        let rows = (region.y1 - region.y0).max(0);
        // A whole window is worth waking other cores for.
        let large = rows * (region.x1 - region.x0) > 400_000;
        let height = if large { (rows + 3) / 4 } else { rows.max(1) };
        let start = region.y0.max(0) as usize * stride;
        let bands = pixels[start..].chunks_mut(height as usize * stride);
        let bands = bands.zip((region.y0..region.y1).step_by(height as usize));
        let band = |(pixels, top): (&mut [u32], i32)| {
            let bottom = region.y1.min(top + height);
            let part = Area {
                y0: top,
                y1: bottom,
                ..region
            };
            self.band(
                Target {
                    pixels,
                    stride,
                    top,
                },
                part,
                fonts,
            );
        };
        match large {
            true => std::thread::scope(|s| bands.for_each(|b| drop(s.spawn(move || band(b))))),
            false => bands.for_each(band),
        }
        std::mem::swap(&mut self.items, &mut self.shown);
        std::mem::swap(&mut self.groups, &mut self.shown_groups);
        self.stale = false;
        region
    }

    fn band(&self, mut target: Target, region: Area, fonts: &Fonts) {
        for item in &self.items {
            let clip = item.clip.common(&region);
            let visible = item.area.common(&clip);
            if visible.is_empty() {
                continue;
            }
            match &item.shape {
                Shape::Fill(color) => target.fill(item, visible, *color),
                Shape::Border(color, width) => target.border(item, visible, *color, *width),
                Shape::Picture(picture) => target.picture(item, visible, picture),
                Shape::Shadow(color, soft) => target.shadow(item, visible, *color, *soft),
                Shape::Word(word, size, color, x, y) => {
                    fonts.draw(word, *size, *x, *y, |x, y, mask| {
                        target.mask(x, y, mask, clip, *color)
                    });
                }
            }
        }
    }
}

/// Added to every pixel: iOS mixes the window with what is behind it.
const OPAQUE: u32 = 0xff000000;

/// `s` over `d`; `a` goes from 0 to 256.
fn mix(d: u32, s: u32, a: u32) -> u32 {
    let b = 256 - a;
    let red_blue = ((d & 0xff00ff) * b + (s & 0xff00ff) * a) >> 8 & 0xff00ff;
    let green = ((d & 0xff00) * b + (s & 0xff00) * a) >> 8 & 0xff00;
    OPAQUE | red_blue | green
}

/// A color between two; `t` goes from 0 to 1.
pub fn blend(a: u32, b: u32, t: f32) -> u32 {
    a & OPAQUE | mix(a, b, (t * 256.0) as u32) & !OPAQUE
}

/// How much of pixel (x, y) a rounded box covers, from 0 to 256.
fn coverage(a: &Area, radius: f32, x: i32, y: i32) -> u32 {
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let cx = px.clamp(
        a.x0 as f32 + radius,
        (a.x1 as f32 - radius).max(a.x0 as f32 + radius),
    );
    let cy = py.clamp(
        a.y0 as f32 + radius,
        (a.y1 as f32 - radius).max(a.y0 as f32 + radius),
    );
    let far = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
    ((radius - far + 0.5).clamp(0.0, 1.0) * 256.0) as u32
}

struct Target<'a> {
    pixels: &'a mut [u32],
    stride: usize,
    /// The row of the window that `pixels` start with.
    top: i32,
}

impl Target<'_> {
    fn row(&mut self, y: i32, from: i32, to: i32) -> &mut [u32] {
        let y = (y - self.top) as usize * self.stride;
        &mut self.pixels[y + from as usize..y + to.max(from) as usize]
    }

    /// Calls `edge` with each pixel near a rounded corner and `inner` with
    /// each stretch of a row between them.
    fn rounded(
        &mut self,
        (a, radius): (&Area, f32),
        v: Area,
        mut edge: impl FnMut(&mut u32, i32, i32, u32),
        mut inner: impl FnMut(&mut [u32], i32, i32),
    ) {
        let half = (a.x1 - a.x0).min(a.y1 - a.y0) as f32 / 2.0;
        let radius = radius.min(half);
        let r = radius.ceil() as i32;
        for y in v.y0..v.y1 {
            let corner = y < a.y0 + r || y >= a.y1 - r;
            let (from, to) = match corner && r > 0 {
                true => ((a.x0 + r).clamp(v.x0, v.x1), (a.x1 - r).clamp(v.x0, v.x1)),
                false => (v.x0, v.x1),
            };
            for x in (v.x0..from).chain(to.max(from)..v.x1) {
                let cover = coverage(a, radius, x, y);
                if cover > 0 {
                    edge(&mut self.row(y, x, x + 1)[0], x, y, cover);
                }
            }
            if from < to {
                inner(self.row(y, from, to), from, y);
            }
        }
    }

    fn fill(&mut self, item: &Item, v: Area, color: u32) {
        let alpha = (color >> 24) + (color >> 31);
        self.rounded(
            (&item.area, item.radius),
            v,
            |d, _, _, cover| *d = mix(*d, color, (cover * alpha) >> 8),
            |row, _, _| match alpha {
                256 => row.fill(color | OPAQUE),
                _ => row.iter_mut().for_each(|d| *d = mix(*d, color, alpha)),
            },
        );
    }

    fn border(&mut self, item: &Item, v: Area, color: u32, width: f32) {
        let (a, w) = (item.area, width as i32);
        let inside = Area {
            x0: a.x0 + w,
            y0: a.y0 + w,
            x1: a.x1 - w,
            y1: a.y1 - w,
        };
        let half = (a.x1 - a.x0).min(a.y1 - a.y0) as f32 / 2.0;
        let radius = item.radius.min(half);
        let inner = (radius - width).max(0.0);
        let r = (radius.ceil() as i32).max(w);
        for y in v.y0..v.y1 {
            let straight = y >= a.y0 + r && y < a.y1 - r;
            let edge = if straight { w } else { r };
            let (left, right) = ((a.x0 + edge).min(v.x1), (a.x1 - edge).max(v.x0));
            for x in (v.x0..left.max(v.x0)).chain(right.max(left).min(v.x1)..v.x1) {
                let mut cover = if straight {
                    256
                } else {
                    coverage(&a, radius, x, y)
                };
                if !straight && !inside.is_empty() {
                    cover = cover.saturating_sub(coverage(&inside, inner, x, y));
                }
                let d = &mut self.row(y, x, x + 1)[0];
                *d = mix(*d, color, cover);
            }
            if !straight && (y < a.y0 + w || y >= a.y1 - w) && left < right {
                self.row(y, left.max(v.x0), right.min(v.x1))
                    .fill(color | OPAQUE);
            }
        }
    }

    fn picture(&mut self, item: &Item, v: Area, p: &Picture) {
        let a = item.area;
        let (w, h) = ((a.x1 - a.x0) as usize, (a.y1 - a.y0) as usize);
        if p.width == 0 || p.height == 0 {
            return;
        }
        // Pictures come at the size they are shown at; while a sharper one
        // is on its way the nearest pixels do.
        let exact = (p.width, p.height) == (w, h);
        let step = (p.width << 16) / w;
        let line = |y: i32| {
            let y = (y - a.y0) as usize;
            let y = if exact { y } else { y * p.height / h };
            &p.pixels[y * p.width..][..p.width]
        };
        let alpha = |s: u32| if p.opaque { 256 } else { (s >> 24) + (s >> 31) };
        self.rounded(
            (&a, item.radius),
            v,
            |d, x, y, cover| {
                let s = line(y)[((x - a.x0) as usize * step) >> 16];
                *d = mix(*d, s, (cover * alpha(s)) >> 8);
            },
            |row, from, y| {
                let (line, from) = (line(y), (from - a.x0) as usize);
                if exact && p.opaque {
                    row.copy_from_slice(&line[from..][..row.len()]);
                    return;
                }
                let mut at = from * step;
                for d in row {
                    let s = line[at >> 16];
                    at += step;
                    *d = if p.opaque { s } else { mix(*d, s, alpha(s)) };
                }
            },
        );
    }

    fn shadow(&mut self, item: &Item, v: Area, color: u32, soft: f32) {
        let (a, radius) = (&item.area, item.radius);
        let alpha = (color >> 24) as f32;
        let wide = soft.ceil() as i32;
        let (left, right) = (a.x0 + wide, (a.x1 - wide).max(a.x0 + wide));
        // Pixels from the nearer of two edges.
        let depth = |at: i32, from: i32, to: i32| (at - from).min(to - 1 - at) as f32 + 0.5;
        let cover = |depth: f32| {
            let part = (depth / soft).clamp(0.0, 1.0);
            (part * part * (3.0 - 2.0 * part) * alpha) as u32
        };
        for y in v.y0..v.y1 {
            let down = depth(y, a.y0, a.y1);
            if down < soft {
                let (from, to) = (left.clamp(v.x0, v.x1), right.clamp(v.x0, v.x1));
                let cover = cover(down);
                let row = self.row(y, from, to);
                row.iter_mut().for_each(|d| *d = mix(*d, color, cover));
            }
            for x in (v.x0..left.min(v.x1)).chain(right.max(v.x0)..v.x1) {
                let across = depth(x, a.x0, a.x1);
                let depth = match across.max(down) < radius {
                    true => radius - (radius - across).hypot(radius - down),
                    false => across.min(down),
                };
                let d = &mut self.row(y, x, x + 1)[0];
                *d = mix(*d, color, cover(depth));
            }
        }
    }

    fn mask(&mut self, x: i32, y: i32, mask: &super::text::Mask, clip: Area, color: u32) {
        let (from, to) = (x.max(clip.x0), (x + mask.width as i32).min(clip.x1));
        if from >= to {
            return;
        }
        let opacity = (color >> 24) + (color >> 31);
        for row in y.max(clip.y0)..(y + mask.height as i32).min(clip.y1) {
            let start = (row - y) as usize * mask.width + (from - x) as usize;
            let count = (to - from) as usize;
            let line = self.row(row, from, to);
            if mask.colored {
                let source = mask.data[start * 4..][..count * 4].as_chunks::<4>().0;
                for (d, s) in line.iter_mut().zip(source) {
                    let color = (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32;
                    let a = s[3] as u32;
                    *d = mix(*d, color, ((a + (a >> 7)) * opacity) >> 8);
                }
                continue;
            }
            for (d, &a) in line.iter_mut().zip(&mask.data[start..][..count]) {
                if a > 0 {
                    let a = a as u32;
                    *d = mix(*d, color, ((a + (a >> 7)) * opacity) >> 8);
                }
            }
        }
    }
}

#[cfg(all(test, not(feature = "kobo")))]
mod tests {
    use super::super::{System, Ui};
    use super::*;

    struct Nothing;

    impl System for Nothing {
        fn copy(&mut self, _: &str) {}
        fn paste(&mut self) -> Option<String> {
            None
        }
        fn open(&mut self, _: &str) {}
    }

    /// Wherever they are, also where the scale is not whole.
    #[test]
    fn lines_are_one_thickness() {
        let mut ui = Ui::new(Box::new(Nothing));
        for scale in [1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 3.0] {
            ui.resize(2000, 2000, scale);
            ui.begin();
            for at in (0..40).map(|i| i as f32 * 7.3) {
                ui.line(rect(0.0, at, 90.0, 1.0));
                ui.line(rect(at, 0.0, 1.0, 90.0));
            }
            let thick = ui.canvas.scale.round() as i32;
            for Item { area: a, .. } in &ui.canvas.items {
                assert_eq!((a.x1 - a.x0).min(a.y1 - a.y0), thick, "at {scale}");
            }
        }
    }
}
