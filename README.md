<img src="assets/icon.svg" width="64" height="64" alt="">

# brenReader

A small, fast reader for feeds, books, PDFs and comics, on Linux, iPhone, iPad and Kobo, and in the browser.

![The library on Linux, iPhone and Kobo](docs/everywhere.png)

## What it is

One program of about 9 MB that starts in a blink and draws its own window. It is written in Rust; on iOS a thin Swift shell puts it on the screen, and on a Kobo it is the only thing on it. It looks and works the same everywhere, and so do the pages of the [server](#server) in the browser.

- **Feeds** come from your [brenReader Server](#server), or another one that speaks Google Reader's interface. Articles are kept for reading offline, and what you read, star or rename there shows up everywhere else.
- **Books** come from the same server, from any other OPDS catalog, or from files on your device.
- **Highlights, notes, bookmarks and positions** stay on the device, or follow you to your other ones through the server. On Linux they can be written out as Markdown.
- **Books go where you want to read them.** Send one of your server's books to your Kobo or phone from any other device; it is there once that one has synced.

It reads EPUB, MOBI and AZW3 without DRM, FB2, HTML, Markdown, plain text, PDF and XPS. Comics can be CBZ, CBR, CB7, CBT or folders of pictures. Fixed-layout EPUBs keep their page layout, except for tables, turned text, letter spacing, line drawings, list bullets and WOFF fonts. Books with DRM, KFX and DjVu are unsupported.

## Install

### Linux

Download the package from [Releases](https://github.com/Magneedo/brenReader/releases), unpack it and run:

```sh
./install.sh
```

It installs to `~/.local`; `PREFIX=/usr/local ./install.sh` installs elsewhere, and `./install.sh --uninstall` removes it again. Your library in `~/.local/share/xyz.brendynmarroquin.breader` stays.

brenReader runs on Wayland and X11. It needs glibc 2.39 or later and uses libcurl, fontconfig and, for CBR, CB7 and CBT, libarchive. Screen readers such as Orca can use it.

#### Arch Linux

With `base-devel` installed, download `PKGBUILD` from [Releases](https://github.com/Magneedo/brenReader/releases) into an empty folder, read it through, and run `makepkg -si` there. It builds brenReader for x86_64 from source and installs it with pacman, along with what it needs.

### iPhone and iPad

Releases have an unsigned IPA for iOS 15 or later. Sign and install it with a tool such as [SideStore](https://sidestore.io).

### Kobo

The package is for the Kobo Libra Colour with Kobo's software 4.46 and for nothing else: do not put it on another model. It takes the place of Kobo's software; the Kobo starts with your book open and needs no account. Books bought from Kobo have DRM and cannot be opened.

1. Connect the Kobo to a computer and copy what you want to keep.
2. Download `brenreader-VERSION-kobo.zip` from [Releases](https://github.com/Magneedo/brenReader/releases) and unpack it onto the Kobo's drive, with the hidden folders `.adds` and `.kobo` in it:

   ```sh
   unzip -o brenreader-*-kobo.zip -d /run/media/$USER/KOBOeReader
   ```

3. Eject the drive and leave the Kobo alone until brenReader greets you. It restarts by itself.

For a new version, choose *Connect to a computer* in Settings and do steps 2 and 3 again.

To go back to Kobo's software, do Kobo's [manual reset](https://help.kobo.com/hc/en-us/articles/18259230340887-Manual-reset-Kobo-Libra-Colour). It erases everything on the Kobo.

### From source

You need Rust, a C compiler, make, libclang and Python. `scripts/package-linux.sh` builds the package into `dist/`; `cargo run --release` just runs the program. On a Mac with Xcode, `scripts/build-ios.sh` builds the IPA. `scripts/package-kobo.sh` builds the Kobo's package and says at its top what else it needs.

## Use

**Feeds.** Sign in to your brenReader Server in Settings. For another server, enter its final address, your user name and the password it has for apps. Open the menu of a feed to rename or move it, to unsubscribe, or to have the full text of its articles loaded from their pages.

**Library.** Enter the address of your OPDS catalog in Settings, or add files yourself. On Linux you can also pass them to the command: `brenreader book.epub`. On iOS, share or open a file with brenReader; it keeps its own copy. On a Kobo, choose *Connect to a computer* in Settings and copy your books onto its drive; fonts go into the folder `fonts` there. The ⋮ below a book shows what it is about, marks it as finished, and sends one of your server's books to another device.

**Reading.** Tap the middle of a page for the controls, and the sides or swipe to turn it. Select text to highlight it, add a note, or look it up. *Look up* sends the selected words to Wiktionary and Wikipedia; on a Kobo it opens the English dictionary that comes with it. Loading pictures and full articles also contacts the sites that host them.

**Keyboard.** Press `?` anywhere for the shortcuts of that page.

**Kobo.** The buttons turn pages, and the cover sleeps and wakes it. The light is among the controls of a page. Wi-Fi comes on only when something needs it; while it sleeps, it fetches your articles and the books you sent once a night.

**Export.** In Settings on Linux, choose a folder to get one Markdown note for each book with highlights. brenReader rewrites and removes only the notes it made, so keep your own beside them.

## Server

`server/` has a server of your own for the same books and feeds: one program with a web reader, OPDS, Kobo sync, and Google Reader's and Fever's interfaces for other apps. See [its README](server/README.md). Sign in to it in Settings, and feeds, books, places, highlights and favorites are the same on every device. The apps do not need it, and work without any server.

## Layout

| Path | Contents |
| --- | --- |
| `src/` | Everything the app does; `main.rs` is the Linux window |
| `src/ui/`, `src/app/` | The interface toolkit, and the pages and readers made with it |
| `src/kobo/`, `kobo/` | The Kobo's screen, buttons, light and Wi-Fi, and what starts brenReader there |
| `ios/` | The Swift shell |
| `linux/` | Installer, desktop entry, and a smaller stand-in for one dependency |
| `assets/` | Icons, and MuPDF's character maps in a packed form |
| `docs/` | The picture above |
| `scripts/` | Packaging, and the making of the Kobo's dictionary |
| `server/` | The server, which builds on its own |

## Related

[brenTV](https://github.com/Magneedo/brenTV) plays live TV. [brenOS](https://github.com/Magneedo/brenOS) installs the desktop brenReader is made for.

## License

GNU Affero General Public License, version 3 or later; see [LICENSE](LICENSE). Copyright (c) 2026 Brendyn Marroquin. PDFs are drawn by [MuPDF](https://mupdf.com). Settings → Licenses lists everything built in.
