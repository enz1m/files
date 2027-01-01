# Files

Browse folders, mounted volumes and remote locations. Built with [enzUI](https://github.com/enz1m/enzui).

[Files on enzim.dev](https://enzim.dev/apps/files)

<table>
  <tr>
    <td align="center"><a href="docs/screenshots/window-light.png"><img src="docs/screenshots/window-light.png" width="390" alt="Files showing a folder of pictures, light"></a><br><sub>Light</sub></td>
    <td align="center"><a href="docs/screenshots/window-dark.png"><img src="docs/screenshots/window-dark.png" width="390" alt="Files showing a folder of pictures, dark"></a><br><sub>Dark</sub></td>
  </tr>
  <tr>
    <td align="center"><a href="docs/screenshots/desktop-harbour.webp"><img src="docs/screenshots/desktop-harbour.webp" width="390" alt="Files over Photos, harbour colours"></a><br><sub>Files over Photos, harbour colours</sub></td>
    <td align="center"><a href="docs/screenshots/desktop-lavender.webp"><img src="docs/screenshots/desktop-lavender.webp" width="390" alt="Files over Photos, lavender colours"></a><br><sub>Files over Photos, lavender colours</sub></td>
  </tr>
</table>

Click a screenshot to enlarge. The screenshots show example data. Photographs are CC0 pictures from StockSnap and Wikimedia Commons.

## Features

- Tabs, search, bookmarks, file properties and Space previews for images, text, audio, video and PDFs.
- Copy, move, rename, trash and restore with conflict handling.
- Archives, downloads, mounted storage and native drag and drop.
- On enzimOS, right-click empty space in a folder and choose **Scan…** to open the desktop scan dialog.

## Install with Flatpak

Run these commands on an x86-64 Linux desktop with Flatpak.

```sh
flatpak remote-add --user --if-not-exists enzim https://flatpak.enzim.dev/enzim.flatpakrepo
flatpak install --user enzim dev.enzim.Files
```

If the launcher opens an older build, see [Flatpak troubleshooting](https://enzim.dev/docs/apps#install-with-flatpak).

## Build and run

Use Rust **1.99.1** (minimum **1.95**), a C/C++ toolchain and pkg-config.
Linux UI builds need Wayland/XKB, GLib/GIO, fontconfig and Vulkan/EGL development support.
PDF previews require Poppler GLib and Cairo development libraries. Audio/video previews
use GStreamer with the base, good, bad and libav plugin sets.

```sh
git clone https://github.com/enz1m/files.git
cd files
cargo build --locked
cargo run --locked
```

Dependencies pin public [enzUI source](https://github.com/enz1m/enzui)
and its matching public foundation forks. No sibling framework checkout is needed.
Wayland is enabled by default; use `--features x11` when X11 support is needed.
Use `cargo build --release --locked` for an optimized binary.

## Files and desktop integration

Open folders, supported archives and Files extension packages. The desktop entry lists the supported archive MIME types. Native file drops accept local files and offered content; text drops can be saved as text files.

## Requirements and limits

Storage uses the enzimOS mount service when available and GIO/GVfs on other desktops. Encrypted devices require a host volume service such as UDisks2. Archive operations require the corresponding system tools. Conflicting destinations require an explicit choice.

Shared enzUI theme settings apply live. Translations are under `assets/locales`;
locale coverage varies.

## Development

```sh
cargo fmt --all -- --check
ICED_TEST_BACKEND=software cargo test --locked --all-targets -- --test-threads=1
cargo clippy --locked --all-targets -- -D warnings
```

Keep tests for durable workflows, data integrity, resource ownership and security
boundaries. See [contributing](CONTRIBUTING.md).

Licensed under [MIT](LICENSE); retained dependency notices and licenses apply to
third-party code and assets.

## Community

Questions, ideas or something to show? Join the [enzimOS forum](https://forum.enzim.dev).
