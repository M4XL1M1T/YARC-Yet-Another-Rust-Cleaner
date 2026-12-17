//! Windows integration: size on disk, admin rights, Explorer context menu,
//! and the settings page.

use super::*;

/// Show the space files occupy on disk instead of their logical size.
pub static ON_DISK: AtomicBool = AtomicBool::new(false);
/// Files seen by the running folder scan, for the progress display.
pub static SCANNED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many unreadable paths are kept per measured folder.
pub const MAX_BAD: usize = 300;

/// Size of a file in the currently selected mode.
pub fn file_size(entry: &fs::DirEntry, meta: &fs::Metadata) -> u64 {
    #[cfg(windows)]
    if ON_DISK.load(Ordering::Relaxed) {
        use std::os::windows::fs::MetadataExt;
        // Only these can occupy less than their length: sparse, reparse point
        // (cloud files), compressed, offline, recall on open / data access.
        const SPECIAL: u32 = 0x200 | 0x400 | 0x800 | 0x1000 | 0x40000 | 0x400000;
        if meta.file_attributes() & SPECIAL != 0 {
            if let Some(bytes) = compressed_size(&entry.path()) {
                return bytes.min(meta.len());
            }
        }
    }
    let _ = entry;
    meta.len()
}

#[cfg(windows)]
fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain([0]).collect()
}

#[cfg(windows)]
fn compressed_size(path: &Path) -> Option<u64> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
        fn GetLastError() -> u32;
    }
    let absolute = std::path::absolute(path).ok()?;
    let text = absolute.to_string_lossy();
    let name = if text.len() > 240 && !text.starts_with(r"\\") {
        wide(format!(r"\\?\{text}"))
    } else {
        wide(&absolute)
    };
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
    if low == u32::MAX && unsafe { GetLastError() } != 0 {
        return None;
    }
    Some((high as u64) << 32 | low as u64)
}

#[cfg(windows)]
pub fn is_admin() -> bool {
    #[link(name = "shell32")]
    extern "system" {
        fn IsUserAnAdmin() -> i32;
    }
    unsafe { IsUserAnAdmin() != 0 }
}

#[cfg(not(windows))]
pub fn is_admin() -> bool {
    false
}

/// Starts a second, elevated instance on `path`. True if Windows started it.
#[cfg(windows)]
pub fn restart_as_admin(path: &Path) -> bool {
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            verb: *const u16,
            file: *const u16,
            args: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }
    let Ok(exe) = env::current_exe() else { return false };
    let mut args = String::new();
    if !path.as_os_str().is_empty() {
        let mut text = path.display().to_string();
        // A backslash directly before the closing quote would escape it.
        if text.ends_with('\\') {
            text.push('\\');
        }
        args = format!("\"{text}\"");
    }
    let (verb, file, args) = (wide("runas"), wide(exe), wide(args));
    let code = unsafe {
        ShellExecuteW(0, verb.as_ptr(), file.as_ptr(), args.as_ptr(), std::ptr::null(), 1)
    };
    code > 32
}

#[cfg(not(windows))]
pub fn restart_as_admin(_path: &Path) -> bool {
    false
}

// ---------------------------------------------------------------------------
// Explorer context menu (per user, no admin rights needed)
// ---------------------------------------------------------------------------

const MENU_KEYS: [&str; 2] = [
    r"HKCU\Software\Classes\Directory\shell\OrdnerGroesse",
    r"HKCU\Software\Classes\Drive\shell\OrdnerGroesse",
];

fn reg(args: &[&str]) -> bool {
    let mut cmd = Command::new("reg");
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.output().is_ok_and(|o| o.status.success())
}

fn menu_installed() -> bool {
    MENU_KEYS.iter().all(|key| reg(&["query", key]))
}

fn set_menu(on: bool) -> bool {
    if !on {
        return MENU_KEYS.iter().all(|key| reg(&["delete", key, "/f"]));
    }
    let Ok(exe) = env::current_exe() else { return false };
    let exe = exe.display().to_string();
    let command = format!("\"{exe}\" \"%1\"");
    MENU_KEYS.iter().all(|key| {
        reg(&["add", key, "/ve", "/d", crate::i18n::t("Größe anzeigen"), "/f"])
            && reg(&["add", key, "/v", "Icon", "/d", &exe, "/f"])
            && reg(&["add", &format!(r"{key}\command"), "/ve", "/d", &command, "/f"])
    })
}

/// Explorer passes a drive as "C:\", which argument parsing turns into `C:"`.
pub fn clean_argument(arg: std::ffi::OsString) -> PathBuf {
    match arg.to_str() {
        Some(text) if text.ends_with('"') => PathBuf::from(format!("{}\\", text.trim_end_matches('"'))),
        _ => PathBuf::from(arg),
    }
}

#[derive(Default)]
pub struct Settings {
    menu: Option<bool>,
}

impl Settings {
    /// Draws the settings page. Returns true if sizes have to be measured again.
    pub(super) fn page(&mut self, ui: &mut egui::Ui, notice: &mut String) -> bool {
        let mut remeasure = false;
        ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::new(1.0, DIM);
        let menu = *self.menu.get_or_insert_with(menu_installed);
        let hint = |ui: &mut egui::Ui, text: &str| {
            ui.label(egui::RichText::new(text).size(12.5).color(DIM));
            ui.add_space(14.0);
        };

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(crate::i18n::t("Sprache"));
            let auto = crate::i18n::t("Automatisch (Windows)");
            let current = if i18n::is_auto() { auto } else { i18n::LANGUAGES[i18n::lang()].1 };
            let mut picked = None;
            egui::ComboBox::from_id_salt("language")
                .selected_text(current)
                .width(210.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(i18n::is_auto(), auto).clicked() {
                        picked = Some("auto");
                    }
                    for (i, (code, name)) in i18n::LANGUAGES.iter().enumerate() {
                        if ui.selectable_label(!i18n::is_auto() && i18n::lang() == i, *name).clicked() {
                            picked = Some(*code);
                        }
                    }
                });
            if let Some(code) = picked {
                *notice = match i18n::choose(code) {
                    Ok(()) => String::new(),
                    Err(e) => e.to_string(),
                };
                // The Explorer entry carries a translated label.
                if menu {
                    set_menu(true);
                }
            }
        });
        ui.add_space(14.0);
        let mut on_disk = ON_DISK.load(Ordering::Relaxed);
        if ui.checkbox(&mut on_disk, crate::i18n::t("Größe auf Datenträger anzeigen")).changed() {
            ON_DISK.store(on_disk, Ordering::Relaxed);
            remeasure = true;
        }
        hint(ui, crate::i18n::t("Zählt bei komprimierten Dateien und Cloud-Dateien (Dropbox, OneDrive) nur, was wirklich Platz belegt."));

        let mut wanted = menu;
        if ui.checkbox(&mut wanted, crate::i18n::t("\"Größe anzeigen\" im Explorer-Rechtsklick")).changed() {
            if set_menu(wanted) {
                *notice = if wanted { crate::i18n::t("Rechtsklick-Eintrag hinzugefügt") } else { crate::i18n::t("Rechtsklick-Eintrag entfernt") }.into();
            } else {
                *notice = crate::i18n::t("Rechtsklick-Eintrag konnte nicht geändert werden").into();
            }
            self.menu = Some(menu_installed());
        }
        hint(ui, crate::i18n::t("Rechtsklick auf Ordner oder Laufwerk. Bei Windows 11 unter \"Weitere Optionen anzeigen\". Wenn du die .exe verschiebst, einmal aus- und wieder anhaken."));

        ui.label(crate::i18n::t("Löschmethode"));
        let saved = fastbin::Method::saved();
        let mut method = saved;
        for option in fastbin::Method::ALL {
            ui.radio_value(&mut method, option, option.name()).on_hover_text(option.hint());
        }
        if method != saved {
            *notice = match i18n::save_setting("delete", method.code()) {
                Ok(()) => String::new(),
                Err(e) => e.to_string(),
            };
        }
        hint(ui, crate::i18n::t("Vorauswahl beim Löschen. Du kannst sie bei jedem Löschen noch ändern."));

        remeasure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_argument_from_explorer() {
        assert_eq!(clean_argument("C:\"".into()), PathBuf::from("C:\\"));
        assert_eq!(clean_argument(r"L:\a b".into()), PathBuf::from(r"L:\a b"));
    }
}
