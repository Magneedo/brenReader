// The list of articles: keys, swipes, and more of it while scrolling. All of
// it works without this, one page at a time.
"use strict";

{
	const items = $("#items");
	const rows = () => [...document.querySelectorAll("#items > li")];
	const link = li => $("a", li);
	let on = null;

	/// Asks the server for something without leaving the page.
	const post = (to, body) =>
		fetch(to, { method: "POST", body }).then(r => {
			if (!r.ok) throw r.status;
		});

	/// Changes what the list of feeds says is unread or starred.
	const count = (of, by) => {
		const n = $(`.side [data-of="${of}"]`);
		if (n) n.textContent = Math.max(0, +n.textContent + by) || "";
	};
	const counted = (li, by) => {
		const feed = $(`.side [data-of="f_${li.dataset.feed}"]`);
		count("f_" + li.dataset.feed, by);
		count("a", by);
		let folder = feed?.closest("li");
		while (folder && !$("[data-of^=c_]", folder)) folder = folder.previousElementSibling;
		if (folder) count($("[data-of]", folder).dataset.of, by);
	};
	/// Shows an article as read or not, starred or not; true when that is new.
	const paint = (li, name, yes) => {
		if (li.classList.contains(name) === yes) return false;
		li.classList.toggle(name, yes);
		if (name === "new") {
			counted(li, yes ? 1 : -1);
			const words = $(".name .off", li);
			if (!yes) words?.remove();
			else if (!words) $(".name", li).prepend(make("i", "Unread: ", { className: "off" }));
		} else count("s", yes ? 1 : -1);
		return true;
	};
	const flip = (li, name) => {
		if (!li) return;
		const yes = !li.classList.contains(name);
		const act = name === "new" ? (yes ? "unread" : "read") : yes ? "star" : "unstar";
		paint(li, name, yes);
		post(`/feeds/mark?quiet=1&do=${act}&id=${li.id.slice(1)}`).catch(() => {
			paint(li, name, !yes);
			say("Not changed: the server does not answer.");
		});
	};

	const pick = li => {
		if (!li) return;
		on?.classList.remove("on");
		on = li;
		li.classList.add("on");
		link(li).focus({ preventScroll: true });
		const { top, bottom } = li.getBoundingClientRect();
		const head = $(".top").offsetHeight;
		if (top < head) scrollBy(0, top - head);
		else if (bottom > innerHeight) scrollBy(0, bottom - innerHeight);
	};
	const step = by => () => {
		const all = rows();
		const at = all.indexOf(document.activeElement?.closest("#items > li") || on);
		pick(all[at < 0 ? 0 : Math.max(0, Math.min(all.length - 1, at + by))]);
	};
	const now = () => document.activeElement?.closest("#items > li") || on;
	const press = s => () => $(s)?.click();
	if (items) {
		keys.j = keys.ArrowDown = step(1);
		keys.k = keys.ArrowUp = step(-1);
		keys.o = () => now() && link(now()).click();
		keys.Enter = () => (document.activeElement === document.body && now() ? link(now()).click() : false);
		keys.m = () => flip(now(), "new");
		keys.s = () => flip(now(), "star");
		// The article's page knows the address of its site.
		keys.v = () => now() && open(link(now()).href.replace("?", "/site?").replace(/(\/\d+)$/, "$1/site"), "_blank", "noopener");
	}
	if ($(".list")) {
		keys.r = press("form[action^='/feeds/refresh'] button");
		keys.A = press("form[action^='/feeds/read'] button");
		keys.u = press(".top .segments a:first-child");
		keys.a = press(".top .segments a:last-child");
		keys.f = press(".side [href*='get=s']");
		keys.e = press("#about");
	}
	addEventListener("submit", e => {
		if (!e.defaultPrevented && e.target.action.includes("/feeds/refresh")) say("Fetching…");
	});

	// More of the list, before its end is reached.
	const watch = more =>
		more &&
		new IntersectionObserver((seen, me) => {
			if (!seen.some(s => s.isIntersecting)) return;
			me.disconnect();
			fetch(more.href)
				.then(r => (r.ok ? r.text() : Promise.reject()))
				.then(html => {
					const page = new DOMParser().parseFromString(html, "text/html");
					items.append(...page.querySelectorAll("#items > li"));
					const next = $("#more", page);
					if (next) more.href = next.getAttribute("href"), watch(more);
					else more.parentNode.remove();
				})
				.catch(() => {});
		}, { rootMargin: "1200px" }).observe(more);
	watch($("#more"));

	// What was read or starred in an article shows when one comes back.
	addEventListener("pageshow", () => {
		for (const [key, value] of Object.entries(sessionStorage)) {
			const li = /^a\d+$/.test(key) && document.getElementById(key);
			if (!li) continue;
			paint(li, "new", value[0] === "n");
			paint(li, "star", value[1] === "s");
			sessionStorage.removeItem(key);
			if (location.hash === "#" + key || !on) pick(li);
		}
	});

	// Swiped right for read, left for a star.
	let from = null;
	addEventListener("touchstart", e => {
		const li = e.touches.length === 1 && e.target.closest("#items > li");
		from = li && { li, x: e.touches[0].clientX, y: e.touches[0].clientY, by: 0 };
	}, { passive: true });
	addEventListener("touchmove", e => {
		if (!from) return;
		const x = e.touches[0].clientX - from.x;
		if (!from.by && Math.abs(e.touches[0].clientY - from.y) > Math.abs(x)) return (from = null);
		if (Math.abs(x) < 12 && !from.by) return;
		from.by = x;
		from.li.classList.add("swipe");
		from.li.style.setProperty("--by", x + "px");
	}, { passive: true });
	const end = e => {
		if (from?.by) {
			from.li.classList.remove("swipe");
			from.li.style.removeProperty("--by");
			if (e.type === "touchend" && Math.abs(from.by) > from.li.offsetWidth * 0.3) flip(from.li, from.by > 0 ? "new" : "star");
		}
		from = null;
	};
	addEventListener("touchend", end);
	addEventListener("touchcancel", end);

	// The list of feeds on a small window closes by a click beside it.
	document.addEventListener("click", e => location.hash === "#places" && !e.target.closest(".side, #open") && (e.preventDefault(), (location.hash = "")));
	document.addEventListener("keydown", e => e.key === "Escape" && location.hash === "#places" && (location.hash = ""));

	// Pictures that do not come leave no hole.
	document.addEventListener("error", e => e.target.classList?.contains("thumb") && e.target.remove(), true);

	// Feeds dragged from category to category.
	const folders = document.querySelectorAll(".folder");
	for (const li of document.querySelectorAll(".folder [data-feed]")) {
		li.addEventListener("dragstart", e => e.dataTransfer.setData("text/x-feed", li.dataset.feed));
	}
	for (const folder of folders) {
		const mine = e => e.dataTransfer.types.includes("text/x-feed");
		folder.addEventListener("dragover", e => mine(e) && (e.preventDefault(), folder.classList.add("over")));
		folder.addEventListener("dragleave", () => folder.classList.remove("over"));
		folder.addEventListener("drop", e => {
			folder.classList.remove("over");
			if (!mine(e)) return;
			e.preventDefault();
			const id = e.dataTransfer.getData("text/x-feed");
			const li = $(`.folder [data-feed="${CSS.escape(id)}"]`);
			const body = new URLSearchParams({ category: folder.dataset.category });
			post(`/feeds/edit/${id}/move`, body)
				.then(() => $("ul", folder).append(li))
				.catch(() => say("Not moved: the server does not answer."));
		});
	}
}
