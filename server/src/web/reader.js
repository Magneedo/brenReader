// The book reader. Books run nothing themselves: their chapters lie in a frame
// without scripts, and this lays out, turns and marks them from outside.
"use strict";
{
const book = JSON.parse($("#book").dataset.book);
const flows = book.how === "book" || book.how === "text";
const look = { theme: "dark", font: "Serif", size: 18, line: 1.5, margin: 24, justify: true, paged: true, view: "single", fit: "page", ink: false, color: "blue", ...book.look };
const COLORS = ["blue", "yellow", "green", "pink"];
const FONTS = { Serif: "ui-serif, Georgia, serif", Sans: "system-ui, sans-serif", Mono: "ui-monospace, monospace" };
const main = $("#book");
const clamp = (x, a, b) => Math.max(a, Math.min(b, x));
const icon = name => {
	const all = document.createElementNS("http://www.w3.org/2000/svg", "svg"), use = document.createElementNS(all.namespaceURI, "use");
	use.setAttribute("href", "#i-" + name);
	all.setAttribute("class", "i");
	all.setAttribute("aria-hidden", "true");
	all.append(use);
	return all;
};
const button = (words, act, more) => Object.assign(make("button", words, more), { onclick: act, type: "button" });
// What browsers have stored under the first name of this server stays there.
const local = {
	get: key => {
		try {
			return JSON.parse(localStorage.getItem("b-reader:" + key));
		} catch {}
	},
	set: (key, value) => {
		try {
			value === null ? localStorage.removeItem("b-reader:" + key) : localStorage.setItem("b-reader:" + key, JSON.stringify(value));
		} catch {}
	},
};
if (!book.known) Object.assign(look, local.get("look"));

// ------------------------------------------------- what other devices know

const known = new Map();
const marks = () => [...known.values()].filter(k => k.kind === "mark" && k.value);
const key = k => k.kind + k.id;
let unsent = book.known && local.get("unsent") || {}, timer, told;

/// Takes over what is newer. Says what of this book changed.
function learn(changes) {
	return changes.filter(k => {
		if (k.doc !== book.doc || (known.get(key(k))?.at ?? -1) >= k.at) return false;
		known.set(key(k), k);
		return true;
	});
}

/// Keeps something for all devices.
function keep(kind, id, value) {
	const change = { doc: book.doc, kind, id, value, at: Math.max(Date.now(), (known.get(kind + id)?.at ?? 0) + 1) };
	known.set(key(change), change);
	if (!book.known) return local.set(book.doc, value);
	unsent[book.doc + key(change)] = change;
	clearTimeout(timer);
	timer = setTimeout(send, kind === "place" ? 1500 : 0);
}

/// Sends what is waiting and takes in what is new.
async function send(ask) {
	clearTimeout(timer);
	const now = unsent, changes = Object.values(now);
	if (!book.known || !changes.length && ask !== true) return [];
	unsent = {};
	try {
		const body = JSON.stringify({ since: book.now, clock: Date.now(), changes });
		const answer = await fetch("/sync", { method: "POST", body, keepalive: body.length < 60000, headers: { "Content-Type": "application/json" } });
		if (!answer.ok) throw answer.status;
		const got = await answer.json();
		book.now = got.now;
		local.set("unsent", Object.keys(unsent).length ? unsent : null);
		told = false;
		return learn(got.changes);
	} catch (why) {
		unsent = { ...now, ...unsent };
		local.set("unsent", unsent);
		if (!told) say(why === 401 ? "Sign in again to keep your place." : "Not connected. Your place is kept here until then."), (told = true);
		return [];
	}
}

let moved = 0;
document.addEventListener("visibilitychange", async () => {
	if (document.hidden) return save(), send(), sendLook();
	const before = moved, news = await send(true);
	if (news.some(k => k.kind === "mark")) paint();
	const place = news.find(k => k.kind === "place" && k.value);
	if (place && before === moved) jump(place.value), say("Gone on to where you were on another device.");
});
addEventListener("pagehide", () => (save(), send(), sendLook()));

// ------------------------------------------------------------ the chapters

const frame = $("#frame");
const spine = book.spine || [], sizes = spine.map(s => s[1] || 1), all = sizes.reduce((a, b) => a + b, 0);
const before = n => sizes.slice(0, n).reduce((a, b) => a + b, 0);
const path = n => `${book.base}/${spine[n][0]}`;
let c = 0, to, doc, win, page = 0, pages = 1, nodes = [], seen = [], starts, length = 0, W = 1, H = 1, way = 1, waiting = 0, ready = false;

/// Opens a chapter at a place: { o } letters in, { f } of it, { q } words, { id }.
function open(n, place) {
	hide();
	c = clamp(n, 0, spine.length - 1);
	to = place;
	if (doc && at(win.location.pathname) === c) return settle();
	frame.classList.add("wait");
	frame.contentWindow.location.replace(path(c));
}

/// The chapter with this address, or -1.
const at = address => spine.findIndex((s, n) => path(n) === address);

function loaded() {
	const now = frame.contentDocument;
	const n = now ? at(frame.contentWindow.location.pathname) : -1;
	if (n < 0) return;
	// A link that led here by itself.
	if (n !== c) (c = n), (to = { id: decodeURIComponent(frame.contentWindow.location.hash.slice(1)) });
	doc = now;
	ready = false;
	win = frame.contentWindow;
	doc.title = book.title;
	listen();
	const walk = doc.createTreeWalker(doc.body, 4);
	nodes = [];
	starts = new Map();
	length = 0;
	for (let node; (node = walk.nextNode()); length += node.length) nodes.push([node, length]), starts.set(node, length);
	seen = nodes.filter(n => /\S/.test(n[0].data));
	style();
	paint();
	if (c + 1 < spine.length) fetch(path(c + 1)).catch(() => {});
}

function style() {
	document.body.classList.remove("dark", "black", "light", "sepia");
	document.body.classList.add(look.theme);
	if (!flows) return;
	if (!doc) return;
	const root = doc.documentElement, colors = getComputedStyle(document.body);
	const set = (name, value) => root.style.setProperty(name, value);
	const paged = look.paged && !book.fixed;
	if (!$("#chapter", doc)) (doc.head || root).append(Object.assign(doc.createElement("link"), { id: "chapter", rel: "stylesheet", href: book.text, onload: () => ((ready = true), laid()) }));
	const wide = main.clientWidth;
	const size = book.fixed && /width\s*=\s*([\d.]+)[^]*height\s*=\s*([\d.]+)/.exec(root.dataset.size || "");
	root.classList.toggle("paged", paged);
	root.classList.toggle("fixed", !!size);
	root.classList.toggle("flow", !size);
	if (size) {
		const scale = Math.min(wide / size[1], main.clientHeight / size[2]);
		Object.assign(frame.style, { width: size[1] + "px", height: size[2] + "px", transformOrigin: "0 0", transform: `scale(${scale})`, left: (wide - size[1] * scale) / 2 + "px" });
	} else {
		const width = Math.min(wide, 760 + 2 * look.margin);
		// Scrolling goes on at the window's edge, not somewhere in the middle.
		const margin = paged ? look.margin : look.margin + (wide - width) / 2;
		Object.assign(frame.style, { width: (paged ? width : wide) + "px", height: "100%", transform: "", left: (paged ? (wide - width) / 2 : 0) + "px" });
		set("--margin", margin + "px");
	}
	set("--back", colors.getPropertyValue("--page"));
	set("--ink", colors.getPropertyValue("--ink"));
	set("--dim", colors.getPropertyValue("--faint"));
	set("--size", look.size + "px");
	set("--line", look.line);
	set("--top", Math.min(look.margin, 32) + 8 + "px");
	set("--font", FONTS[look.font] || FONTS.Serif);
	set("--align", look.justify ? "justify" : "start");
	if (ready) laid();
}

/// After the styles: how many pages there are, and back to the place.
function laid() {
	if (!look.justify) {
		const odd = [...doc.querySelectorAll("p, li, div, dd, blockquote")].filter(e => win.getComputedStyle(e).textAlign === "justify");
		odd.forEach(e => (e.style.textAlign = "start"));
	}
	W = frame.clientWidth;
	H = frame.clientHeight;
	way = win.getComputedStyle(doc.body).direction === "rtl" ? -1 : 1;
	doc.documentElement.dir = way < 0 ? "rtl" : "";
	pages = 1;
	if (doc.documentElement.classList.contains("paged")) {
		doc.body.style.transform = "";
		const range = doc.createRange();
		range.selectNodeContents(doc.body);
		const r = range.getBoundingClientRect();
		pages = Math.max(1, Math.floor((way > 0 ? r.right - 1 : W - r.left - 1) / W) + 1);
	} else doc.body.style.transform = "";
	frame.classList.remove("wait");
	to ??= { o: anchor ?? here() };
	page = 0;
	settle();
	last ??= same(current());
}

/// Goes to the place that was asked for.
function settle() {
	const place = to;
	to = null;
	let o = place.o;
	if (place.id !== undefined) {
		const goal = place.id && (doc.getElementById(place.id) || doc.getElementsByName(place.id)[0]);
		o = goal ? letters(goal, 0) : 0;
		// Pictures have no letters.
		if (goal && !goal.textContent.trim() && !paged()) return win.scrollTo(0, goal.getBoundingClientRect().top + win.scrollY - 40), turned();
	}
	if (place.q) o = find(place.q, (place.f || 0) * length) ?? o;
	o ??= Math.round((place.f || 0) * length);
	if (place.end) paged() ? (page = pages - 1) : win.scrollTo(0, 1e9);
	else if (!o) (page = 0), win.scrollTo(0, 0);
	else {
		const d = depth(Math.min(o, length - 1), true);
		if (paged()) page = clamp(d ?? 0, 0, pages - 1);
		else win.scrollTo(0, Math.max(0, d - 24));
	}
	anchor = o;
	turned();
}
const paged = () => look.paged && !book.fixed;
/// The letter that stays in sight whatever the window and the type do.
let anchor;

/// Shows the page that is due and says where that is.
function turned() {
	if (paged()) doc.body.style.transform = page ? `translateX(${-way * page * W}px)` : "";
	moved++;
	status();
	$("#next").hidden = paged() || book.fixed || c + 1 >= spine.length || win.scrollY + H < doc.documentElement.scrollHeight - 60;
	clearTimeout(waiting);
	waiting = setTimeout(save, 400);
}

/// The run of text a letter is in, and which one there.
function spot(o) {
	let a = 0, b = nodes.length - 1;
	while (a < b) {
		const m = (a + b + 1) >> 1;
		nodes[m][1] <= o ? (a = m) : (b = m - 1);
	}
	return nodes[a] && [nodes[a][0], clamp(o - nodes[a][1], 0, nodes[a][0].length)];
}

/// How many letters come before a place in the document.
function letters(node, n) {
	if (starts.has(node)) return starts.get(node) + n;
	const range = doc.createRange();
	range.setStart(doc.body, 0);
	range.setEnd(node, n);
	return range.toString().length;
}

function range(a, b) {
	const [from, to] = [spot(a), spot(b)], r = doc.createRange();
	r.setStart(...from);
	r.setEnd(...to);
	return r;
}

/// The page a letter is on, or how far down it is; `top` counts from its upper
/// edge. Null when it shows nowhere.
function depth(o, top) {
	for (let n = o; n < Math.min(o + 400, length); n++) {
		const [node, i] = spot(n);
		if (i >= node.length) continue;
		const one = doc.createRange();
		one.setStart(node, i);
		one.setEnd(node, i + 1);
		const r = one.getClientRects()[0];
		if (!r || !r.height) continue;
		if (!paged()) return (top ? r.top : r.bottom) + win.scrollY;
		return way > 0 ? Math.floor((r.left + 1) / W) + page : Math.floor((W - r.right + 1) / W) + page;
	}
	return null;
}

/// The first letter in sight.
function here() {
	if (!seen.length) return 0;
	const goal = paged() ? page : win.scrollY + 24;
	const past = o => (depth(o) ?? -1) >= goal;
	let a = 0, b = seen.length - 1;
	while (a < b) {
		const m = (a + b) >> 1;
		past(seen[m][1] + seen[m][0].data.trimEnd().length - 1) ? (b = m) : (a = m + 1);
	}
	const [node, start] = seen[a];
	let low = node.data.length - node.data.trimStart().length, high = node.data.trimEnd().length - 1;
	while (low < high) {
		const m = (low + high) >> 1;
		past(start + m) ? (high = m) : (low = m + 1);
	}
	return start + low;
}

const text = (a, b) => (b > a ? range(a, b).toString() : "");
const squeezed = s => s.replace(/\s+/g, " ").trim();
const pattern = (words, gap) => words.trim().split(/\s+/).map(w => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join(gap);

/// Where these words are, nearest to `near`.
function find(words, near) {
	const chapter = nodes.map(n => n[0].data).join("");
	for (const part of [words, words.slice(0, 24)]) {
		if (!part.trim()) return;
		const hits = [...chapter.matchAll(new RegExp(pattern(part, "\\s*"), "g"))].map(m => m.index);
		if (hits.length) return hits.reduce((a, b) => (Math.abs(b - near) < Math.abs(a - near) ? b : a));
	}
}

/// A place in the words all devices understand.
function place(o) {
	const f = length ? clamp(o / length, 0, 1) : 0;
	const last = c === spine.length - 1 && (paged() ? page === pages - 1 : win.scrollY + H >= doc.documentElement.scrollHeight - 60);
	return { c, f, q: squeezed(text(o, Math.min(o + 200, length))).slice(0, 64), all: last ? 1 : clamp((before(c) + sizes[c] * f) / all, 0, 1), own: { o }, by: "web" };
}

/// Where a place of any device is: [chapter, place in it].
function placed(p) {
	const n = clamp(p.c ?? 0, 0, spine.length - 1);
	if (p.by === "web" && p.own?.o !== undefined) return [n, { o: p.own.o }];
	if (p.c !== undefined) return [n, { q: p.q, f: p.f }];
	let rest = (p.all || 0) * all, i = 0;
	while (i < spine.length - 1 && rest >= sizes[i]) rest -= sizes[i++];
	return [i, { f: rest / sizes[i] }];
}

function current() {
	if (flows) return doc && !frame.classList.contains("wait") && place(here());
	if (stage) return { p: page, all: pages > 1 ? page / (pages - 1) : 1 };
	return audio.duration && { p: Math.floor(audio.currentTime), all: clamp(audio.currentTime / audio.duration, 0, 1) };
}

/// Keeps the place if it changed since the book was opened: looking is not reading.
let last;
const same = p => JSON.stringify([p.c, p.p, p.own]);
function save() {
	clearTimeout(waiting);
	const now = current();
	if (!now || same(now) === last) return;
	last = same(now);
	keep("place", "", now);
}

function step(by) {
	hide();
	anchor = undefined;
	if (!flows) return leaf(by);
	if (!doc || frame.classList.contains("wait")) return;
	if (paged() && page + by >= 0 && page + by < pages) return (page += by), turned();
	if (!paged() && !book.fixed) {
		const top = win.scrollY, end = doc.documentElement.scrollHeight - H;
		if (by > 0 ? top < end - 4 : top > 4) return win.scrollTo({ top: top + by * (H - 60), behavior: "smooth" });
	}
	if (c + by < 0 || c + by >= spine.length) return;
	open(c + by, by > 0 ? { o: 0 } : { end: true });
}
const chapter = by => c + by >= 0 && c + by < spine.length && open(c + by, { o: 0 });

// ------------------------------------------------------ jumps and their way back

const past = [];
function jump(value) {
	past.push(current());
	return go(value);
}
function go(value) {
	if (flows) open(...placed(value));
	else if (book.how === "comic") leaf(0, value.p ?? Math.round((value.all || 0) * (pages - 1)));
	else audio.currentTime = value.p || 0;
}
function back() {
	if (past.length) go(past.pop());
}

// ------------------------------------------------------------------ comics

const stage = $("#stage");
let zoom = 1, manga = !!local.get("rtl:" + book.id);

function leaf(by, goal) {
	const two = look.view === "spread";
	const move = by * (two && page + (by < 0 ? -1 : 0) > 0 ? 2 : 1);
	const next = clamp(goal ?? page + move, 0, pages - 1);
	// The first page of a spread is an odd one: the cover stands alone.
	page = two && next && next % 2 === 0 ? next - 1 : next;
	if (look.view === "scroll") {
		stage.querySelectorAll("img")[page]?.scrollIntoView();
		return turnedLeaf();
	}
	leaves();
}
const source = n => `${book.base}/${n}`;
function leaves() {
	const picture = n => Object.assign(document.createElement("img"), { src: source(n), alt: `Page ${n + 1}` });
	const box = document.createElement("div");
	const scroll = look.view === "scroll", two = look.view === "spread" && page > 0 && page + 1 < pages;
	const shown = scroll ? [...Array(pages).keys()] : two ? [page, page + 1] : [page];
	if (manga && !scroll) shown.reverse();
	box.append(...shown.map(picture));
	if (scroll) box.childNodes.forEach(i => (i.loading = "lazy"));
	stage.className = [scroll ? "scroll" : look.fit === "page" && zoom === 1 ? "page" : "", two ? "spread" : "", look.ink ? "ink" : ""].join(" ").trim();
	const width = scroll ? Math.min(100, 100 * zoom) : (100 * zoom) / shown.length;
	if (scroll || look.fit !== "page" || zoom !== 1) box.childNodes.forEach(i => ((i.style.width = (look.fit === "width" || !scroll ? width : Math.min(width, 60 * zoom)) + "vw"), (i.style.height = "auto")));
	stage.replaceChildren(box);
	stage.scrollTo(manga ? stage.scrollWidth : 0, 0);
	if (scroll) {
		const here = page;
		box.childNodes[here].scrollIntoView();
		// The others are as high as the first one, until they are here.
		box.childNodes[here].addEventListener("load", e => {
			box.childNodes.forEach(i => (i.style.aspectRatio = `auto ${e.target.naturalWidth} / ${e.target.naturalHeight}`));
			box.childNodes[here].scrollIntoView();
		}, { once: true });
		const watch = new IntersectionObserver(all => {
			const top = all.filter(e => e.isIntersecting).map(e => [...box.childNodes].indexOf(e.target));
			if (top.length) (page = Math.min(...top)), turnedLeaf();
		}, { root: stage, rootMargin: "-40% 0px -59% 0px" });
		box.childNodes.forEach(i => watch.observe(i));
	} else for (let n = 1; n <= 2; n++) if (page + shown.length - 1 + n < pages) new Image().src = source(page + shown.length - 1 + n);
	turnedLeaf();
}
function turnedLeaf() {
	moved++;
	status();
	clearTimeout(waiting);
	waiting = setTimeout(save, 400);
}
function zoomed(by) {
	zoom = by ? clamp(zoom * by, 0.25, 6) : 1;
	leaves();
}

// ------------------------------------------------------- bars and the status

const tools = $("#tools"), slider = $("#slider"), picked = $("#picked");
const hidden = () => document.body.classList.contains("plain-page");
const hide = on => document.body.classList.toggle("plain-page", on ?? true);

/// What a chapter is called.
function called(n) {
	const before = (book.toc || []).filter(t => t[2] <= n);
	return before.length ? before[before.length - 1][0] : spine.length > 1 ? `Part ${n + 1}` : "";
}

function status() {
	const parts = [];
	let done;
	if (flows) {
		const f = paged() ? page / pages : clamp(win.scrollY / Math.max(1, doc.documentElement.scrollHeight - H), 0, 1);
		const end = c === spine.length - 1 && (paged() ? page === pages - 1 : f > 0.99);
		done = end ? 1 : (before(c) + sizes[c] * f) / all;
		if (called(c)) parts.push(called(c));
		if (paged()) parts.push(`Page ${page + 1} of ${pages}`);
		const left = Math.ceil(((1 - f) * length) / 6 / 230);
		if (left && !end) parts.push(`${left} min left${spine.length > 1 ? " in chapter" : ""}`);
	} else {
		done = pages > 1 ? page / (pages - 1) : 1;
		const two = $("#stage.spread");
		parts.push(two ? `Pages ${page + 1}–${page + 2} of ${pages}` : `Page ${page + 1} of ${pages}`);
	}
	parts.push(Math.round(done * 100) + "%");
	$("#status").textContent = parts.join("  ·  ");
	if (document.activeElement !== slider || !slider.matches(":active")) slider.value = done * 1000;
	slider.setAttribute("aria-valuetext", parts.join(", "));
	const on = !!bookmark();
	const b = $("#tool-b");
	if (b) b.setAttribute("aria-pressed", on), b.replaceChildren(icon(on ? "bookmark" : "bookmark-add")), (b.title = on ? "Remove the bookmark" : "Bookmark");
	const undo = $("#tool-undo");
	if (undo) undo.hidden = !past.length;
}
slider.onchange = () => jump({ all: slider.value / 1000 });

const actions = [
	["undo", "undo", "Back to where you were", back],
	flows && ["f", "search", "Search", () => search()],
	flows && ["c", "toc", "Contents", showContents],
	["b", "bookmark-add", "Bookmark", toggle],
	["m", "bookmarks", "Highlights and bookmarks", showMarks],
	book.how === "comic" && ["r", "format-textdirection-r-to-l", "Right to left", turnRound],
	flows ? ["s", "text-format", "Reading settings", settings] : ["s", "tune", "Page settings", settings],
	["w", "fullscreen", "Full screen", full],
].filter(Boolean);

function fill() {
	if (book.how === "audio") return;
	const room = Math.max(1, Math.floor((innerWidth - 48 - 110) / 48));
	const fits = actions.length <= room ? actions.length : room - 1;
	const tool = ([id, name, words, act]) => {
		const b = button("", act, { className: "icon", id: "tool-" + id, title: words });
		b.setAttribute("aria-label", words);
		b.append(icon(name));
		return b;
	};
	const rest = actions.slice(fits);
	tools.replaceChildren(...actions.slice(0, fits).map(tool));
	if (rest.length) tools.append(tool(["more", "more-vert", "More", () => {
		const box = sheet("", rest.map(([, name, words, act]) => {
			const b = button("", () => (box.close(), act()));
			b.append(icon(name), words);
			return [b];
		}));
	}]));
	if (doc || stage) status();
}
function full() {
	(document.fullscreenElement ? document.exitFullscreen() : document.documentElement.requestFullscreen?.())?.catch(() => {});
}

/// A dialog with a title and rows of things.
function sheet(title, rows, ...more) {
	const inside = [];
	if (title) inside.push(make("h2", title));
	if (rows) {
		const list = make("ul", "", { className: "rows" });
		list.append(...rows.map(r => {
			const li = document.createElement("li");
			li.append(...r);
			return li;
		}));
		inside.push(list);
	}
	const box = show(...inside, ...more);
	box.classList.add("sheet");
	return box;
}

function showContents() {
	const toc = book.toc || [];
	if (!toc.length) return sheet("Contents", null, make("p", "This book has no table of contents."));
	let now = -1;
	toc.forEach((t, n) => t[2] <= c && (now = n));
	const box = sheet("Contents", toc.map(([title, deep, n, id], i) => {
		const b = button(title, () => (box.close(), jumpTo(n, { id })));
		b.style.paddingLeft = 8 + deep * 18 + "px";
		if (i === now) b.setAttribute("aria-current", "true");
		return [b];
	}));
	$("[aria-current]", box)?.focus();
}
function jumpTo(n, where) {
	past.push(place(here()));
	open(n, where);
}

// ------------------------------------------------------------------ search

let found = [], hit = -1, texts = [];
async function search(words) {
	const field = Object.assign(make("input"), { type: "search", value: words || "", placeholder: "Search this book", maxLength: 200 });
	field.setAttribute("aria-label", "Search this book");
	const said = make("p", "", { className: "dim" }), list = make("ul", "", { className: "rows" });
	said.setAttribute("role", "status");
	const form = document.createElement("form");
	form.append(field);
	const box = sheet("Search", null, form, said, list);
	let run = 0;
	const row = h => {
		const li = document.createElement("li"), b = button("", () => (box.close(), show_hit(found.indexOf(h))));
		b.append(document.createElement("span"));
		b.firstChild.append("…" + h.a, make("mark", h.m), h.z + "…", make("small", called(h.c)));
		li.append(b);
		return li;
	};
	form.onsubmit = async e => {
		e.preventDefault();
		const mine = ++run, q = field.value.trim();
		found = [];
		list.replaceChildren();
		if (!q) return;
		const look_for = new RegExp(pattern(q, "\\s+"), "giu");
		for (let n = 0; n < spine.length && found.length < 500 && mine === run; n++) {
			said.textContent = `Searching ${n + 1} of ${spine.length}…`;
			try {
				texts[n] ??= fetch(path(n)).then(r => r.text()).then(t => new DOMParser().parseFromString(t, "text/html").body.textContent);
				const chapter = await texts[n];
				const here = [...chapter.matchAll(look_for)].slice(0, 500 - found.length).map(m => ({ c: n, o: m.index, m: m[0], a: squeezed(chapter.slice(Math.max(0, m.index - 40), m.index) + "|").slice(0, -1), z: chapter.slice(m.index + m[0].length, m.index + m[0].length + 60) }));
				if (mine !== run) return;
				found.push(...here);
				list.append(...here.map(row));
			} catch {
				texts[n] = undefined;
			}
		}
		if (mine === run) said.textContent = found.length ? `${found.length}${found.length === 500 ? " or more" : ""} ${found.length === 1 ? "match" : "matches"} for “${q}”` : "No matches.";
	};
	field.focus();
	if (words) form.requestSubmit();
}
function show_hit(n) {
	if (!found.length) return;
	hit = (n + found.length) % found.length;
	const h = found[hit];
	jumpTo(h.c, { o: h.o });
	light = h;
	paint();
	say(`${hit + 1} of ${found.length}`);
}
let light;

// ---------------------------------------------------- bookmarks and highlights

const id = () => Array.from(crypto.getRandomValues(new Uint8Array(12)), b => b.toString(16).padStart(2, "0")).join("");
const may = () => !!book.known || say("Sign in to keep bookmarks and highlights.");

/// From where to where a mark goes in this chapter.
function span(m) {
	const v = m.value;
	if (v.by === "web" && v.own?.o !== undefined) return [v.own.o, v.own.e ?? v.own.o];
	const o = find(v.type === "highlight" ? v.text : v.q || "", (v.f || 0) * length) ?? Math.round((v.f || 0) * length);
	if (v.type !== "highlight") return [o, o];
	const run = new RegExp(pattern(v.text || " ", "\\s*"), "y");
	run.lastIndex = o;
	return [o, run.test(nodes.map(n => n[0].data).join("")) ? run.lastIndex : o];
}

/// Colours the highlights of this chapter.
let spans = [];
function paint() {
	if (!flows || !doc) return;
	spans = marks().filter(m => m.value.c === c).map(m => [m, ...span(m)]);
	const colors = win.CSS?.highlights;
	if (!colors) return;
	const put = (name, list) => colors.set(name, new win.Highlight(...list));
	for (const color of COLORS) put(color, spans.filter(s => s[2] > s[1] && (s[0].value.color || "yellow") === color).map(s => range(s[1], s[2])));
	put("found", light?.c === c ? [range(light.o, light.o + light.m.length)] : []);
	status();
}

/// The bookmark on this page.
function bookmark() {
	const all = marks().filter(m => m.value.type === "bookmark");
	if (!flows) return all.find(m => m.value.p === page);
	const from = doc ? spans.filter(s => s[0].value.type === "bookmark" && s[0].value.c === c) : [];
	return from.find(s => (paged() ? depth(s[1]) === page : Math.abs((depth(s[1]) ?? -1e9) - win.scrollY - H / 2) < H / 2))?.[0];
}
function toggle() {
	if (!may()) return;
	const old = bookmark();
	if (old) keep("mark", old.id, null), say("Bookmark removed");
	else {
		const p = flows ? place(here()) : { p: page, all: pages > 1 ? page / (pages - 1) : 1 };
		keep("mark", id(), { type: "bookmark", text: flows ? p.q : "", note: "", ...p });
		say("Bookmarked");
	}
	flows ? paint() : status();
}

function showMarks() {
	const list = marks().sort((a, b) => (a.value.all ?? 0) - (b.value.all ?? 0));
	if (!list.length) return sheet("Highlights and bookmarks", null, make("p", "No bookmarks or highlights yet."));
	const out = button("Export", () => {
		const lines = list.map(({ value: v }) => `- ${v.type === "highlight" ? "> " + squeezed(v.text || "") : `Bookmark: ${v.p === undefined ? v.text || "" : "page " + (v.p + 1)}`}${v.note ? `\n  ${v.note.replaceAll("\n", "\n  ")}` : ""}`);
		const a = make("a", "", { download: book.title.replace(/[\\/:*?"<>|]/g, "_") + ".md", href: URL.createObjectURL(new Blob([`# ${book.title}\n\n${lines.join("\n")}\n`], { type: "text/markdown" })) });
		a.click();
		setTimeout(() => URL.revokeObjectURL(a.href), 5000);
	});
	const ends = make("div", "", { className: "ends" });
	ends.append(out);
	const box = sheet("Highlights and bookmarks", list.map(m => {
		const v = m.value;
		const go = button("", () => (box.close(), jump(v)));
		const words = document.createElement("span");
		words.append(squeezed(v.text || "").slice(0, 300) || (v.p === undefined ? "Bookmark" : `Page ${v.p + 1}`));
		if (v.note) words.append(make("small", v.note));
		words.append(make("small", v.c === undefined ? "" : called(v.c)));
		go.append(v.type === "highlight" ? make("i", "", { className: "dot " + (v.color || "yellow") }) : icon("bookmark"), words);
		const gone = button("", () => {
			keep("mark", m.id, null);
			gone.closest("li").remove();
			flows ? paint() : status();
		}, { className: "icon", title: "Delete" });
		gone.setAttribute("aria-label", "Delete");
		gone.append(icon("delete"));
		return [go, gone];
	}), ends);
}

/// The selection as letters of the chapter.
function selection() {
	const s = doc?.getSelection();
	if (!s?.rangeCount || s.isCollapsed) return;
	const r = s.getRangeAt(0), a = letters(r.startContainer, r.startOffset), text = r.toString();
	const lead = text.length - text.trimStart().length;
	return text.trim() && { o: a + lead, e: a + text.trimEnd().length, text: text.trim() };
}
function unselect() {
	doc?.getSelection()?.removeAllRanges();
	picked.hidden = true;
}
function highlight(note) {
	const s = selection();
	if (!s || !may()) return;
	const m = { ...place(s.o), type: "highlight", text: s.text.slice(0, 5000), note: "", color: COLORS.includes(look.color) ? look.color : "yellow", own: { o: s.o, e: s.e } };
	const mark = id();
	keep("mark", mark, m);
	unselect();
	paint();
	if (note) edit(mark);
}
const copy = text => navigator.clipboard ? navigator.clipboard.writeText(text).then(() => say("Copied"), () => say("The browser does not allow it.")) : say("The browser does not allow it.");
const lookUp = text => window.open("https://en.wikipedia.org/w/index.php?search=" + encodeURIComponent(squeezed(text).slice(0, 200)), "_blank", "noopener");

/// What can be done with what is selected, close to it.
function pick() {
	const s = selection();
	picked.hidden = !s;
	if (!s) return;
	const does = [["Highlight", () => highlight()], ["Note", () => highlight(true)], ["Copy", () => (copy(s.text), unselect())], ["Look up", () => lookUp(s.text)], ["Cancel", unselect]];
	picked.replaceChildren(...does.map(([words, act]) => button(words, act)));
	const r = doc.getSelection().getRangeAt(0).getBoundingClientRect(), f = frame.getBoundingClientRect();
	const top = r.top + f.top > 116 ? r.top + f.top - 52 : Math.min(r.bottom + f.top + 12, innerHeight - 80);
	picked.style.top = clamp(top, 8, innerHeight - 80) + "px";
	picked.style.left = clamp(f.left + r.left + r.width / 2 - picked.offsetWidth / 2, 8, Math.max(8, innerWidth - picked.offsetWidth - 8)) + "px";
}

/// Colour and note of a highlight.
function edit(id) {
	const m = known.get("mark" + id);
	const change = more => (keep("mark", id, { ...known.get("mark" + id).value, ...more }), paint());
	const colors = make("div", "", { className: "colors" });
	colors.append(...COLORS.map(color => {
		const b = button("", () => {
			change({ color });
			prefer({ color });
			colors.childNodes.forEach(o => o.setAttribute("aria-pressed", o === b));
		}, { className: color, title: color });
		b.setAttribute("aria-label", color);
		b.setAttribute("aria-pressed", color === (m.value.color || "yellow"));
		return b;
	}));
	const label = make("label", "Note"), note = make("textarea", "", { value: m.value.note || "", maxLength: 8000 });
	label.append(note);
	const ends = make("div", "", { className: "ends" });
	const box = sheet("Highlight", null, make("p", squeezed(m.value.text).slice(0, 300), { className: "dim" }), colors, label, ends);
	ends.append(
		button("Remove highlight", () => (box.close(), keep("mark", id, null), paint())),
		button("Copy", () => copy(m.value.text)),
		button("Save", () => box.close(), { className: "main" }),
	);
	box.addEventListener("close", () => known.get("mark" + id).value && note.value !== (known.get("mark" + id).value.note || "") && change({ note: note.value }));
}

// ------------------------------------------------------------------ settings

let kept = 0;
function prefer(more) {
	Object.assign(look, more);
	clearTimeout(kept);
	if (!book.known) return local.set("look", look);
	kept = setTimeout(sendLook, 600);
}
function sendLook() {
	if (!kept) return;
	clearTimeout(kept);
	kept = 0;
	fetch("/read/look", { method: "POST", keepalive: true, body: JSON.stringify(look), headers: { "Content-Type": "application/json" } }).catch(() => {});
}
/// New settings show at once; the place stays.
function again(more) {
	if (flows && ready) to ??= { o: anchor ?? here() };
	prefer(more);
	style();
	if (stage) leaves();
}
function settings() {
	const choice = (words, name, all) => {
		const row = make("div", "", { className: "segments", role: "group" });
		row.setAttribute("aria-label", words);
		row.append(...all.map(([value, label]) => {
			const b = button(label, () => {
				again({ [name]: value });
				row.childNodes.forEach(o => o.setAttribute("aria-pressed", o === b));
			});
			b.setAttribute("aria-pressed", look[name] === value);
			return b;
		}));
		return [make("h3", words), row];
	};
	const amount = (words, name, min, max, step, as) => {
		const label = make("label", words), value = make("output", as(look[name]));
		const field = Object.assign(document.createElement("input"), { type: "range", min, max, step, value: look[name] });
		field.oninput = () => (value.textContent = as(+field.value));
		field.onchange = () => again({ [name]: +field.value });
		label.append(value, field);
		return [label];
	};
	const themes = choice("Theme", "theme", [["dark", "Dark"], ["black", "Black"], ["light", "Light"], ["sepia", "Sepia"]]);
	if (!flows) return sheet("Page settings", null, ...themes,
		...choice("Layout", "view", [["single", "Single"], ["spread", "Spread"], ["scroll", "Scroll"]]),
		...choice("Fit", "fit", [["page", "Page"], ["width", "Width"]]),
		...choice("Page colors", "ink", [[false, "Original"], [true, "Theme"]]));
	sheet("Reading settings", null, ...themes,
		...choice("Font", "font", Object.keys(FONTS).map(f => [f, f])),
		...amount("Text size", "size", 12, 36, 1, x => x),
		...amount("Line spacing", "line", 1, 2.2, 0.1, x => x.toFixed(1)),
		...amount("Margins", "margin", 8, 96, 4, x => x),
		...choice("Reading", "paged", [[true, "Pages"], [false, "Scroll"]]),
		...choice("Alignment", "justify", [[true, "Justified"], [false, "Left"]]));
}
function turnRound() {
	manga = !manga;
	local.set("rtl:" + book.id, manga || null);
	say(manga ? "Pages go from right to left" : "Pages go from left to right");
	leaves();
}

// ------------------------------------------------------- fingers, mouse, keys

/// A tap on the page: the sides turn, the middle shows the bars.
function tap(x) {
	const part = x / innerWidth, turns = flows ? paged() || book.fixed : look.view !== "scroll";
	const side = (part < 0.3 ? -1 : part > 0.7 ? 1 : 0) * (flows ? (book.fixed && book.rtl ? -1 : way) : manga ? -1 : 1);
	turns && side ? step(side) : hide(!hidden());
}

let down, wheeled = 0;
function touch(target, shift) {
	target.addEventListener("pointerdown", e => (down = e.isPrimary && !e.button ? [e.clientX, e.clientY, Date.now(), !!selection()] : null));
	target.addEventListener("pointerup", e => {
		if (!down) return;
		const [x, y, when, had] = down, dx = e.clientX - x, dy = e.clientY - y;
		down = null;
		if (flows && selection()) return setTimeout(pick);
		if (had) return unselect();
		const turns = flows ? paged() || book.fixed : look.view !== "scroll" && zoom === 1;
		if (turns && Math.abs(dx) > 40 && Math.abs(dx) > 2 * Math.abs(dy)) return step((dx < 0 ? 1 : -1) * (flows ? way : manga ? -1 : 1));
		if (Math.hypot(dx, dy) > 10 || Date.now() - when > 600 || e.target.closest?.("a[href], audio, video, button")) return;
		if (flows && doc && e.view === win) {
			const hit = doc.caretPositionFromPoint?.(e.clientX, e.clientY) || doc.caretRangeFromPoint?.(e.clientX, e.clientY);
			const o = hit && letters(hit.offsetNode || hit.startContainer, hit.offset ?? hit.startOffset);
			const on = o && spans.find(s => s[2] > s[1] && o >= s[1] && o <= s[2]);
			if (on && [...range(on[1], on[2]).getClientRects()].some(r => e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom)) return edit(on[0].id);
		}
		tap(e.clientX + shift());
	});
	target.addEventListener("wheel", e => {
		if (e.ctrlKey) return;
		const by = Math.sign(Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY);
		if (flows ? !paged() && !book.fixed : look.view === "scroll" || stage.scrollHeight > stage.clientHeight + 4) return;
		if (Date.now() - wheeled > 200 && by) step(by);
		wheeled = Date.now();
	}, { passive: true });
}

/// Listens to the chapter in the frame.
function listen() {
	touch(doc, () => frame.getBoundingClientRect().left);
	doc.addEventListener("click", follow);
	doc.addEventListener("selectionchange", () => selection() ? !down && pick() : (picked.hidden = true));
	win.addEventListener("scroll", () => paged() ? (win.scrollX || win.scrollY) && win.scrollTo(0, 0) : ((anchor = undefined), turned()), { passive: true });
	doc.addEventListener("keydown", e => {
		const same = new KeyboardEvent("keydown", { key: e.key, shiftKey: e.shiftKey, ctrlKey: e.ctrlKey, altKey: e.altKey, metaKey: e.metaKey, cancelable: true, bubbles: true });
		if (!document.dispatchEvent(same)) e.preventDefault();
	});
	// Some browsers do not let us hear a frame that runs nothing. Then the
	// edges turn, the status line shows the bars, and we look for a selection.
	let heard = false;
	doc.addEventListener("brenreader", () => (heard = true), { once: true });
	doc.dispatchEvent(new Event("brenreader"));
	if (heard || $(".edge")) return;
	const edge = by => Object.assign(document.createElement("div"), { className: "edge", onclick: () => step(by * way) });
	main.append(edge(-1), edge(1));
	setInterval(() => document.hidden || (selection() ? picked.hidden && pick() : (picked.hidden = true)), 500);
}

/// A link in the book: another place in it, a note, or the world outside.
function follow(e) {
	const a = e.target.closest?.("a[href]");
	if (!a) return;
	e.preventDefault();
	const to = new URL(a.getAttribute("href"), doc.baseURI);
	if (to.origin !== location.origin || !to.pathname.startsWith("/read/")) return void window.open(to.href, "_blank", "noopener,noreferrer");
	const n = at(to.pathname), id = decodeURIComponent(to.hash.slice(1));
	if (n < 0) return;
	const type = a.getAttribute("epub:type") || a.getAttribute("type") || a.getAttribute("role") || "";
	const small = /noteref/.test(type) || (id && a.textContent.trim().length <= 5 && (a.closest("sup") || $("sup", a)));
	small && id ? showNote(n, id) : jumpTo(n, { id });
}
async function showNote(n, id) {
	const page = n === c ? doc : new DOMParser().parseFromString(await fetch(path(n)).then(r => r.text()), "text/html");
	let note = page.getElementById(id);
	while (note && note.textContent.trim().length < 6 && note.parentElement !== page.body) note = note.parentElement;
	note = note?.closest("aside, li, p, dd, blockquote, div") || note;
	const text = note && note.textContent.trim();
	if (!text || text.length > 4000) return jumpTo(n, { id });
	const ends = make("div", "", { className: "ends" });
	const box = sheet("Note", null, make("p", squeezed(text)), ends);
	ends.append(button("Go to the note", () => (box.close(), jumpTo(n, { id }))), button("Close", () => box.close(), { className: "main" }));
}

const side = by => step(by * (flows ? (book.fixed && book.rtl ? -1 : way) : manga ? -1 : 1));
const grow = by => again({ size: clamp(by ? look.size + by : 18, 12, 36) });
for (const k of "1234") delete keys[k];
Object.assign(keys, {
	" ": e => step(e.shiftKey ? -1 : 1),
	PageDown: () => step(1),
	PageUp: () => step(-1),
	j: () => step(1),
	k: () => step(-1),
	ArrowRight: () => side(1),
	ArrowLeft: () => side(-1),
	Tab: () => ($(".reading.plain-page") ? hide(false) : document.activeElement === document.body || document.activeElement === frame ? hide() : false),
	f: full,
	s: settings,
	b: toggle,
	m: showMarks,
	Backspace: back,
	q: () => $("#away").click(),
});
if (flows) Object.assign(keys, {
	l: () => step(1),
	ArrowDown: () => paged() ? step(1) : win.scrollBy({ top: 60 }),
	ArrowUp: () => paged() ? step(-1) : win.scrollBy({ top: -60 }),
	"[": () => chapter(-1),
	"]": () => chapter(1),
	Home: () => open(c, { o: 0 }),
	End: () => open(c, { end: true }),
	t: showContents,
	"/": () => search(),
	n: () => show_hit(hit + 1),
	N: () => show_hit(hit - 1),
	h: () => highlight(),
	c: () => selection() && copy(selection().text),
	"+": () => grow(1),
	"=": () => grow(1),
	"-": () => grow(-1),
	0: () => grow(0),
	v: () => (again({ paged: !look.paged }), say(look.paged ? "Pages" : "Scroll")),
});
if (stage) Object.assign(keys, {
	ArrowDown: () => stage.scrollBy({ top: 80 }),
	ArrowUp: () => stage.scrollBy({ top: -80 }),
	Home: () => leaf(0, 0),
	End: () => leaf(0, pages - 1),
	g: () => {
		const form = document.createElement("form"), field = Object.assign(make("input"), { type: "number", min: 1, max: pages, value: page + 1 });
		field.setAttribute("aria-label", "Page");
		const ends = make("div", "", { className: "ends" });
		ends.append(make("button", "Go", { className: "main" }));
		form.append(field, ends);
		const box = sheet("Go to page", null, form);
		form.onsubmit = e => (e.preventDefault(), box.close(), past.push({ p: page }), leaf(0, clamp(field.value - 1, 0, pages - 1)));
		field.select();
	},
	"+": () => zoomed(1.25),
	"=": () => zoomed(1.25),
	"-": () => zoomed(0.8),
	0: () => zoomed(0),
	w: () => again({ fit: "width" }),
	p: () => again({ fit: "page" }),
	d: () => (again({ view: { single: "spread", spread: "scroll", scroll: "single" }[look.view] }), say(look.view[0].toUpperCase() + look.view.slice(1))),
	r: turnRound,
	i: () => again({ ink: !look.ink }),
});
const HELP = flows
	? [["Space  →  PgDn  j", "Forward"], ["Shift+Space  ←  PgUp  k", "Back"], ["[  ]", "Chapter back / forward"], ["Home  End", "Start / end of the chapter"], ["t", "Contents"], ["/  n  N", "Search, next / previous match"], ["b  m", "Bookmark / highlights and bookmarks"], ["Backspace", "Back to where you were before a jump"], ["h  c", "Highlight / copy the selection"], ["+  -  0", "Text size"], ["v", "Pages or scrolling"], ["s", "Reading settings"], ["Tab", "Show or hide the bars"], ["f", "Full screen"], ["Esc  q", "Close"]]
	: [["Space  →  PgDn  j", "Forward"], ["Shift+Space  ←  PgUp  k", "Back"], ["Home  End", "First / last page"], ["g", "Go to a page"], ["+  -  0", "Zoom in / out / reset"], ["w  p", "Fit width / whole page"], ["d", "Single page, spread, scroll"], ["r", "Right-to-left (manga)"], ["i", "Page colors: original or theme"], ["b  m", "Bookmark / bookmarks"], ["Backspace", "Back to the page before a jump"], ["s", "Page settings"], ["Tab", "Show or hide the bars"], ["f", "Full screen"], ["Esc  q", "Close"]];
keys["?"] = () => {
	const list = make("dl", "");
	for (const [k, what] of HELP) list.append(make("dt", k), make("dd", what));
	sheet("Keyboard shortcuts", null, list);
};
document.addEventListener("keydown", e => e.key === "Escape" && !e.defaultPrevented && !$("dialog[open]") && !typing(e) && (picked.hidden ? keys.q() : unselect()));

// -------------------------------------------------------------------- start

const audio = $("#audio");
learn((book.known || []).concat(Object.values(unsent).filter(k => k.doc === book.doc)));
if (Object.keys(unsent).length) send();
const start = book.known ? known.get("place")?.value : local.get(book.doc);
$("#away").onclick = e => {
	// Back to the list as it was, when that is where the reader came from.
	if (document.referrer.startsWith(location.origin) && history.length > 1 && !document.referrer.includes("/read/")) e.preventDefault(), save(), history.back();
};
let size = 0;
addEventListener("resize", () => {
	clearTimeout(size);
	size = setTimeout(() => {
		fill();
		again({});
	}, 100);
});
main.addEventListener("click", e => e.target === main && flows && tap(e.clientX));
$("#status").onclick = () => hide(!hidden());
if (flows) {
	frame.addEventListener("load", loaded);
	$("#next").onclick = () => chapter(1);
	style();
	fill();
	const [n, place] = start ? placed(start) : [0, { o: 0 }];
	open(n, place);
	// The bars show for a moment, so that everybody knows them.
	hide(false);
	setTimeout(() => $("#top:hover, #bottom:hover, #top :focus, #bottom :focus") || hide(), 3000);
} else if (stage) {
	pages = book.pages;
	page = clamp(start?.p || 0, 0, Math.max(0, pages - 1));
	touch(stage, () => 0);
	style();
	fill();
	last = same(current());
	pages ? leaves() : stage.append(make("p", "There are no pictures in this file.", { className: "page" }));
} else {
	style();
	$("#bottom").remove();
	audio.addEventListener("loadedmetadata", () => {
		if (start?.p && start.all < 0.999) audio.currentTime = start.p;
		last = same(current());
	}, { once: true });
	audio.addEventListener("pause", save);
	audio.addEventListener("timeupdate", () => Math.abs(audio.currentTime - (known.get("place")?.value?.p ?? 0)) > 15 && save());
	Object.assign(keys, { " ": () => void (audio.paused ? audio.play() : audio.pause()), ArrowRight: () => (audio.currentTime += 30), ArrowLeft: () => (audio.currentTime -= 15), j: null, k: null, s: null, b: null, m: null, Tab: null });
	keys["?"] = null;
}
}
