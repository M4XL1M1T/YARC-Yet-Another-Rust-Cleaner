<p align="center">
  <img src="assets/icon.png" width="128" alt="YARC icon">
</p>

<h1 align="center">YARC</h1>
<p align="center"><b>Yet Another Rust Cleaner</b><br>
See what is eating your disk space, then get rid of it. A small Windows app written in Rust.</p>

## Features

- **Drive overview** with used and free space for every drive
- **Folder sizes** measured in parallel, with progress and cancel
- **Treemap** of the current folder
- **Largest files** below the current folder
- **Search** by name or extension, with sizes
- **Clean up** suggestions: temp files, browser caches, old downloads, Rust `target/` and `node_modules/`
- **Fast deleting**, including multi selection (`Ctrl`+click, `Del`). Pick the method each time you delete: directly and permanently (default), a fast Recycle Bin that moves a folder in one step, or the normal Windows Recycle Bin
- **Empty the Recycle Bin** from inside the app
- **Turbo scan** that reads the NTFS Master File Table directly (experimental, needs admin rights)
- **Size on disk** mode for compressed, sparse and cloud files
- **Explorer context menu** entry "Show size" (optional)
- **6 languages**: English, Deutsch, Français, Español, Türkçe, Русский. Detected from Windows, changeable in the settings

## Download

Get `yarc.exe` from the [latest release](https://github.com/M4XL1M1T/YARC-Yet-Another-Rust-Cleaner/releases/latest) and run it. No installation needed. The file is not code signed, so Windows may show a SmartScreen warning.

## Build

You need Windows and [Rust](https://rustup.rs) with the MSVC toolchain.

```powershell
git clone https://github.com/M4XL1M1T/YARC-Yet-Another-Rust-Cleaner.git
cd YARC-Yet-Another-Rust-Cleaner
cargo build --release
```

The app is at `target\release\yarc.exe`. It is a single file and needs no installation. The chosen language and default delete method are stored in a `yarc.ini` next to it.

You can also open a folder directly:

```powershell
.\target\release\yarc.exe "D:\Games"
```

## Good to know

- **The default delete method is permanent** and skips the Recycle Bin. You can change the default in the settings. **Emptying the Recycle Bin is permanent** and affects all drives.
- The fast delete method writes Recycle Bin entries itself, in a format Microsoft does not officially document, and does not apply the bin's size limit. It only runs on local NTFS drives and falls back to Windows otherwise.
- Check the clean up suggestions before you delete them. Old downloads can be important, and a `target/` folder can contain an `.exe` you still use.
- Without admin rights some system folders cannot be read, so their sizes are missing. The app lists those paths.
- The turbo scan is read only and still experimental. It is covered by tests against synthetic NTFS images but has seen little testing on real drives. If a number looks off, hit rescan to use the normal scan.

## Development

```powershell
cargo test
```

| File | Content |
|---|---|
| `src/main.rs` | App, UI, folder scanning |
| `src/extras.rs` | Search, clean up, Recycle Bin |
| `src/mft.rs` | Turbo scan (NTFS MFT reader) |
| `src/system.rs` | Settings, admin restart, context menu, size on disk |
| `src/i18n.rs` | Translations |
| `assets/` | Icon and the script that draws it |

Built with [egui](https://github.com/emilk/egui).

## License

[MIT](LICENSE)
