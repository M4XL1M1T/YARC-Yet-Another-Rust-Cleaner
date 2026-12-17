// Release builds run without a console window on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use eframe::egui;

mod extras;
mod fastbin;
mod i18n;
mod mft;
mod system;
use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

const APP_TITLE: &str = "YARC - Yet Another Rust Cleaner";
/// How many of the largest files are kept per folder and in total.
const TOP_FILES: usize = 100;

// ---------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FileInfo {
    bytes: u64,
    path: PathBuf,
    modified: Option<SystemTime>,
}

/// Result of measuring one folder (everything below it).
#[derive(Default)]
struct Size {
    bytes: u64,
    files: u64,
    /// Entries that could not be read (for example access denied).
    errors: u64,
    /// Some of the paths behind `errors`.
    bad: Vec<PathBuf>,
    /// Newest modification time of any file below the folder.
    newest: Option<SystemTime>,
    /// The largest files below the folder, biggest first.
    top: Vec<FileInfo>,
}

impl Size {
    fn unreadable(&mut self, path: &Path) {
        self.errors += 1;
        if self.bad.len() < system::MAX_BAD {
            self.bad.push(path.to_path_buf());
        }
    }
}

/// Collects the largest files without allocating a path for every file.
struct Top {
    items: Vec<FileInfo>,
    threshold: u64,
}

impl Top {
    fn new() -> Self {
        Top {
            items: Vec::new(),
            threshold: 0,
        }
    }

    fn wants(&self, bytes: u64) -> bool {
        self.items.len() < TOP_FILES || bytes > self.threshold
    }

    fn push(&mut self, bytes: u64, path: PathBuf, modified: Option<SystemTime>) {
        self.items.push(FileInfo {
            bytes,
            path,
            modified,
        });
        if self.items.len() >= TOP_FILES * 4 {
            self.prune();
        }
    }

    fn prune(&mut self) {
        self.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        self.items.truncate(TOP_FILES);
        if self.items.len() >= TOP_FILES {
            self.threshold = self.items[TOP_FILES - 1].bytes;
        }
    }

    fn finish(mut self) -> Vec<FileInfo> {
        self.prune();
        self.items
    }
}

/// True for symlinks and Windows junctions. They are never followed, so a link
/// pointing back into the tree cannot inflate a folder's size. Other reparse
/// points (cloud files of Dropbox or OneDrive) are normal files and are counted.
fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Measures everything below `root`, iteratively to avoid deep recursion.
/// `DirEntry::metadata` does not follow links and on Windows needs no extra
/// system call per entry. Stops early (partial result) when `cancel` is set.
fn dir_size(root: &Path, cancel: &AtomicBool) -> Size {
    let mut size = Size::default();
    let mut top = Top::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                size.unreadable(&dir);
                continue;
            }
        };

        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    size.unreadable(&dir);
                    continue;
                }
            };
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => {
                    size.unreadable(&entry.path());
                    continue;
                }
            };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                system::SCANNED.fetch_add(1, Ordering::Relaxed);
                let len = system::file_size(&entry, &meta);
                let modified = meta.modified().ok();
                size.bytes += len;
                size.files += 1;
                if modified > size.newest {
                    size.newest = modified;
                }
                if top.wants(len) {
                    top.push(len, entry.path(), modified);
                }
            }
        }
    }

    size.top = top.finish();
    size
}

/// What a single folder level contains.
struct Level {
    folders: Vec<(String, PathBuf)>,
    /// Files directly inside the folder.
    loose: Size,
}

fn read_level(dir: &Path) -> std::io::Result<Level> {
    let mut folders = Vec::new();
    let mut loose = Size::default();
    let mut top = Top::new();

    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                loose.unreadable(dir);
                continue;
            }
        };
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => {
                loose.unreadable(&entry.path());
                continue;
            }
        };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() {
            folders.push((entry.file_name().to_string_lossy().into_owned(), entry.path()));
        } else if meta.is_file() {
            let len = system::file_size(&entry, &meta);
            let modified = meta.modified().ok();
            loose.bytes += len;
            loose.files += 1;
            if modified > loose.newest {
                loose.newest = modified;
            }
            if top.wants(len) {
                top.push(len, entry.path(), modified);
            }
        }
    }

    folders.sort_by_key(|(name, _)| name.to_lowercase());
    loose.top = top.finish();
    Ok(Level { folders, loose })
}

/// Messages from background threads to the UI. `gen` identifies the navigation
/// step, so results from an older scan are ignored.
enum Msg {
    Listed { gen: u64, level: Level },
    Sized { gen: u64, path: PathBuf, size: Arc<Size> },
    Failed { gen: u64, text: String },
    Done { gen: u64 },
    TrashDone { text: String, paths: Vec<PathBuf> },
    TurboProgress(u8),
    TurboDone(Result<mft::Index, String>),
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// Formats bytes like Windows Explorer does: base 1024, German decimal comma.
fn human(bytes: u64) -> String {
    let units = crate::i18n::units();
    if bytes < 1024 {
        return format!("{bytes} {}", units[0]);
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let number = if value >= 100.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    };
    format!("{} {}", crate::i18n::decimal(number), units[unit])
}

/// Thousands separator with dots, e.g. 12.345.
fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(crate::i18n::thousands());
        }
        out.push(c);
    }
    out
}

/// Date as DD.MM.YYYY (UTC). Avoids a date-time dependency.
fn format_date(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return "-".into();
    };
    let secs = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => return "-".into(),
    };
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    crate::i18n::date(day, month, year)
}

// ---------------------------------------------------------------------------
// OS helpers
// ---------------------------------------------------------------------------

fn list_drives() -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .filter_map(|letter| {
            let path = PathBuf::from(format!("{}:\\", letter as char));
            fs::metadata(&path).ok().map(|_| path)
        })
        .collect()
}

fn reveal_in_explorer(path: &Path) {
    let mut cmd = Command::new("explorer");
    // Explorer expects /select,"C:\a b\c". Normal argument quoting would wrap
    // the whole argument in quotes, which breaks paths containing spaces.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    #[cfg(not(windows))]
    cmd.arg(path);
    let _ = cmd.spawn();
}

/// Sends all paths to the Recycle Bin in one shell operation. Windows still
/// warns if an item cannot be recycled and would be deleted permanently.
#[cfg(windows)]
fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct FileOp {
        hwnd: isize,
        func: u32,
        from: *const u16,
        to: *const u16,
        flags: u16,
        aborted: i32,
        mappings: *mut std::ffi::c_void,
        title: *const u16,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHFileOperationW(op: *mut FileOp) -> i32;
    }
    const FO_DELETE: u32 = 3;
    const FOF_NOCONFIRMATION: u16 = 0x10;
    const FOF_ALLOWUNDO: u16 = 0x40;
    const FOF_WANTNUKEWARNING: u16 = 0x4000;

    let mut from: Vec<u16> = Vec::new();
    for path in paths {
        // Without a full path the shell does not use the Recycle Bin.
        if !path.is_absolute() || path.parent().is_none() {
            return Err(crate::i18n::tf("Pfad nicht erlaubt: {}", &[&path.display()]));
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.iter().any(|&c| c == 0 || c == '*' as u16 || c == '?' as u16) {
            return Err(crate::i18n::tf("Pfad nicht erlaubt: {}", &[&path.display()]));
        }
        from.extend(wide);
        from.push(0);
    }
    if from.is_empty() {
        return Ok(());
    }
    from.push(0);

    let mut op = FileOp {
        hwnd: 0,
        func: FO_DELETE,
        from: from.as_ptr(),
        to: std::ptr::null(),
        flags: FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING,
        aborted: 0,
        mappings: std::ptr::null_mut(),
        title: std::ptr::null(),
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        Err(crate::i18n::tf("Windows-Fehler 0x{} (Datei evtl. in Benutzung)", &[&format!("{code:X}")]))
    } else if op.aborted != 0 {
        Err(crate::i18n::t("abgebrochen").into())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn recycle(_paths: &[PathBuf]) -> Result<(), String> {
    Err("nur unter Windows".into())
}

fn move_to_recycle_bin(paths: Vec<PathBuf>, method: fastbin::Method, tx: Sender<Msg>) {
    thread::spawn(move || {
        let what = match paths.as_slice() {
            [one] => one.display().to_string(),
            many => crate::i18n::tf("{} Einträge", &[&many.len()]),
        };
        let text = match fastbin::delete(&paths, method) {
            Ok(()) if method == fastbin::Method::Direct => crate::i18n::tf("Endgültig gelöscht: {}", &[&what]),
            Ok(()) => crate::i18n::tf("In den Papierkorb verschoben: {}", &[&what]),
            Err(e) => crate::i18n::tf("Nicht (vollständig) gelöscht, {}: {}", &[&what, &e]),
        };
        let _ = tx.send(Msg::TrashDone { text, paths });
    });
}

/// (total, free) bytes of a drive.
#[cfg(windows)]
fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0 && total > 0).then_some((total, free))
}

#[cfg(not(windows))]
fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn read_drives() -> Vec<(PathBuf, Option<(u64, u64)>)> {
    list_drives()
        .into_iter()
        .map(|d| {
            let space = disk_space(&d);
            (d, space)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

struct Row {
    name: String,
    path: PathBuf,
    size: Option<Arc<Size>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Folders,
    Files,
    Map,
    Search,
    Clean,
}

#[derive(Clone, Copy, PartialEq)]
enum SortKey {
    Name,
    Size,
    Files,
    Modified,
}

/// Requests raised while drawing, applied afterwards (the UI closures only borrow `self` immutably).
enum Action {
    Navigate(PathBuf),
    Back,
    Forward,
    Rescan,
    Reveal(PathBuf),
    Copy(String),
    Trash(Vec<PathBuf>),
    Select(PathBuf),
    ClearSelection,
    CancelScan,
    Turbo,
    Admin,
}

struct App {
    current: PathBuf,
    path_input: String,
    editing_path: bool,
    history: Vec<PathBuf>,
    hist_idx: usize,
    drives: Vec<(PathBuf, Option<(u64, u64)>)>,
    selected: HashSet<PathBuf>,
    search: extras::Search,
    cleaner: extras::Cleaner,
    bin: extras::Bin,
    home_tab: u8,
    settings: system::Settings,
    scan_started: std::time::Instant,
    index: Option<Arc<mft::Index>>,
    /// Paths deleted since the turbo scan; folders touching them are measured normally.
    stale: Vec<PathBuf>,
    turbo: Option<u8>,
    show_bad: bool,
    /// Language the window title was last set for.
    titled: Option<usize>,

    rows: Vec<Row>,
    loose: Size,
    top_files: Vec<FileInfo>,
    loaded: bool,
    busy: bool,
    status: String,
    notice: String,
    pending_trash: Vec<PathBuf>,
    /// Method shown in the confirmation dialog, starts as the saved default.
    trash_method: fastbin::Method,

    tab: Tab,
    sort_key: SortKey,
    sort_asc: bool,

    cache: HashMap<PathBuf, Arc<Size>>,
    gen: u64,
    cancel: Arc<AtomicBool>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl App {
    fn new(start: PathBuf) -> Self {
        let (tx, rx) = channel();
        let mut app = App {
            current: start.clone(),
            path_input: String::new(),
            editing_path: false,
            history: vec![start.clone()],
            hist_idx: 0,
            drives: read_drives(),
            selected: HashSet::new(),
            search: extras::Search::default(),
            cleaner: extras::Cleaner::default(),
            bin: extras::Bin::new(),
            home_tab: 0,
            settings: system::Settings::default(),
            scan_started: std::time::Instant::now(),
            index: None,
            stale: Vec::new(),
            turbo: None,
            show_bad: false,
            titled: None,
            rows: Vec::new(),
            loose: Size::default(),
            top_files: Vec::new(),
            loaded: false,
            busy: false,
            status: String::new(),
            notice: String::new(),
            pending_trash: Vec::new(),
            trash_method: fastbin::Method::Direct,
            tab: Tab::Folders,
            sort_key: SortKey::Size,
            sort_asc: false,
            cache: HashMap::new(),
            gen: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
        };
        app.start_scan(start);
        app
    }

    /// Navigates to `path` and records it in the history.
    fn go(&mut self, path: PathBuf) {
        self.history.truncate(self.hist_idx + 1);
        if self.history.last() != Some(&path) {
            self.history.push(path.clone());
        }
        self.hist_idx = self.history.len() - 1;
        self.start_scan(path);
    }

    /// Starts a new scan of `path` in background threads, cancelling the previous one.
    fn start_scan(&mut self, path: PathBuf) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.gen += 1;

        self.path_input = path.display().to_string();
        self.editing_path = false;
        self.current = path.clone();
        self.rows.clear();
        self.loose = Size::default();
        self.top_files.clear();
        self.loaded = false;
        self.status = crate::i18n::t("Lese Ordner ...").into();
        self.selected.clear();
        self.pending_trash.clear();
        self.search.set_root(&path);
        self.scan_started = std::time::Instant::now();
        system::SCANNED.store(0, Ordering::Relaxed);

        // The empty path is the drive overview.
        if path.as_os_str().is_empty() {
            self.drives = read_drives();
            self.loaded = true;
            self.status.clear();
            return;
        }

        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        let gen = self.gen;
        let known = Arc::new(self.cache.clone());
        let index = self.index.clone();
        let stale = Arc::new(self.stale.clone());

        thread::spawn(move || {
            let level = match read_level(&path) {
                Ok(level) => level,
                Err(e) => {
                    let _ = tx.send(Msg::Failed {
                        gen,
                        text: format!("{}: {e}", path.display()),
                    });
                    return;
                }
            };

            let queue: VecDeque<PathBuf> = level.folders.iter().map(|(_, p)| p.clone()).collect();
            let has_folders = !queue.is_empty();
            let _ = tx.send(Msg::Listed { gen, level });
            if !has_folders {
                let _ = tx.send(Msg::Done { gen });
                return;
            }

            // Several workers measure the subfolders in parallel.
            let queue = Arc::new(Mutex::new(queue));
            let workers = thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .min(8);
            let remaining = Arc::new(AtomicUsize::new(workers));

            for _ in 0..workers {
                let (tx, cancel, known) = (tx.clone(), cancel.clone(), known.clone());
                let (index, stale) = (index.clone(), stale.clone());
                let (queue, remaining) = (queue.clone(), remaining.clone());
                thread::spawn(move || {
                    loop {
                        let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                        let Some(folder) = next else { break };
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let size = match known.get(&folder) {
                            Some(s) => s.clone(),
                            None => {
                                let fresh = !stale.iter().any(|p| p.starts_with(&folder) || folder.starts_with(p));
                                let on_disk = system::ON_DISK.load(Ordering::Relaxed);
                                let indexed = index
                                    .as_ref()
                                    .filter(|_| fresh)
                                    .and_then(|i| i.size_of(&folder, on_disk));
                                Arc::new(indexed.unwrap_or_else(|| dir_size(&folder, &cancel)))
                            }
                        };
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let msg = Msg::Sized {
                            gen,
                            path: folder,
                            size,
                        };
                        if tx.send(msg).is_err() {
                            break;
                        }
                    }
                    if remaining.fetch_sub(1, Ordering::SeqCst) == 1 {
                        let _ = tx.send(Msg::Done { gen });
                    }
                });
            }
        });
    }

    /// Applies pending results. Messages from older navigation steps are dropped.
    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Listed { gen, level } if gen == self.gen => {
                    self.rows = level
                        .folders
                        .into_iter()
                        .map(|(name, path)| Row {
                            name,
                            path,
                            size: None,
                        })
                        .collect();
                    self.top_files = level.loose.top.clone();
                    self.loose = level.loose;
                }
                Msg::Sized { gen, path, size } if gen == self.gen => {
                    self.top_files.extend(size.top.iter().cloned());
                    self.top_files.sort_by(|a, b| b.bytes.cmp(&a.bytes));
                    self.top_files.truncate(TOP_FILES);
                    self.cache.insert(path.clone(), size.clone());
                    if let Some(row) = self.rows.iter_mut().find(|r| r.path == path) {
                        row.size = Some(size);
                    }
                }
                Msg::Failed { gen, text } if gen == self.gen => {
                    self.loaded = true;
                    self.status = crate::i18n::tf("Fehler: {}", &[&text]);
                }
                Msg::Done { gen } if gen == self.gen => {
                    self.loaded = true;
                    let secs = self.scan_started.elapsed().as_secs_f32();
                    self.status = crate::i18n::tf("Fertig in {} s", &[&crate::i18n::decimal(format!("{secs:.1}"))]);
                }
                Msg::TurboProgress(percent) => {
                    if self.turbo.is_some() {
                        self.turbo = Some(percent);
                    }
                }
                Msg::TurboDone(result) => {
                    self.turbo = None;
                    match result {
                        Ok(index) => {
                            self.index = Some(Arc::new(index));
                            self.stale.clear();
                            self.cache.clear();
                            self.notice = crate::i18n::t("Turbo-Scan aktiv. \"Neu scannen\" schaltet zurück auf den normalen Scan.").into();
                            let path = self.current.clone();
                            self.start_scan(path);
                        }
                        Err(e) => self.notice = e,
                    }
                }
                Msg::TrashDone { text, paths } => {
                    self.busy = false;
                    self.notice = text;
                    if self.index.is_some() {
                        self.stale.extend(paths.iter().cloned());
                    }
                    self.search.drop_missing();
                    self.cleaner.drop_missing();
                    self.bin.refresh();
                    // Only folders containing or inside a deleted path need a new measurement.
                    self.cache.retain(|cached, _| {
                        !paths.iter().any(|p| p.starts_with(cached) || cached.starts_with(p))
                    });
                    let path = self.current.clone();
                    self.start_scan(path);
                }
                _ => {}
            }
        }
    }

    fn total_bytes(&self) -> u64 {
        self.rows
            .iter()
            .filter_map(|r| r.size.as_ref())
            .map(|s| s.bytes)
            .sum::<u64>()
            + self.loose.bytes
    }

    fn bad_paths(&self) -> Vec<&PathBuf> {
        self.loose
            .bad
            .iter()
            .chain(self.rows.iter().filter_map(|r| r.size.as_ref()).flat_map(|s| s.bad.iter()))
            .collect()
    }

    fn total_errors(&self) -> u64 {
        self.rows
            .iter()
            .filter_map(|r| r.size.as_ref())
            .map(|s| s.errors)
            .sum::<u64>()
            + self.loose.errors
    }
}

// ---------------------------------------------------------------------------
// Look and feel
// ---------------------------------------------------------------------------

const BG: egui::Color32 = egui::Color32::from_rgb(17, 19, 26);
const PANEL: egui::Color32 = egui::Color32::from_rgb(24, 27, 37);
const ROW: egui::Color32 = egui::Color32::from_rgb(27, 31, 42);
const ROW_HOVER: egui::Color32 = egui::Color32::from_rgb(37, 43, 58);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(110, 140, 255);
const TEXT: egui::Color32 = egui::Color32::from_rgb(226, 230, 240);
const DIM: egui::Color32 = egui::Color32::from_rgb(137, 146, 166);
const GREEN: egui::Color32 = egui::Color32::from_rgb(63, 190, 130);
const YELLOW: egui::Color32 = egui::Color32::from_rgb(235, 184, 70);
const RED: egui::Color32 = egui::Color32::from_rgb(238, 94, 100);

fn apply_theme(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        use egui::{FontFamily::Proportional, FontId, TextStyle};
        style.text_styles.insert(TextStyle::Body, FontId::new(14.5, Proportional));
        style.text_styles.insert(TextStyle::Button, FontId::new(14.5, Proportional));
        style.text_styles.insert(TextStyle::Small, FontId::new(12.0, Proportional));
        style.text_styles.insert(TextStyle::Heading, FontId::new(19.0, Proportional));
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        style.interaction.selectable_labels = false;

        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = PANEL;
        v.extreme_bg_color = PANEL;
        v.window_corner_radius = 4.into();
        v.menu_corner_radius = 4.into();
        v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        v.selection.stroke.color = TEXT;
        v.widgets.noninteractive.fg_stroke.color = TEXT;
        v.widgets.noninteractive.bg_stroke.color = ROW_HOVER;
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = 3.into();
            w.fg_stroke.color = TEXT;
        }
        v.widgets.inactive.weak_bg_fill = ROW;
        v.widgets.inactive.bg_fill = ROW;
        v.widgets.hovered.weak_bg_fill = ROW_HOVER;
        v.widgets.hovered.bg_fill = ROW_HOVER;
        v.widgets.hovered.bg_stroke.color = ACCENT.gamma_multiply(0.6);
        v.widgets.active.weak_bg_fill = ACCENT.gamma_multiply(0.35);
    });
}

fn share_color(share: f32) -> egui::Color32 {
    if share >= 0.35 {
        RED
    } else if share >= 0.10 {
        YELLOW
    } else {
        GREEN
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Back,
    Forward,
    Up,
    Refresh,
    Edit,
    Home,
}

/// Square toolbar button with a vector icon, so no icon font is needed.
fn icon_button(ui: &mut egui::Ui, icon: Icon, enabled: bool, tooltip: &str) -> egui::Response {
    let response = ui.add_enabled(
        enabled,
        egui::Button::new("").min_size(egui::vec2(34.0, 32.0)),
    );
    let color = if enabled { TEXT } else { DIM.gamma_multiply(0.45) };
    let stroke = egui::Stroke::new(1.8, color);
    let c = response.rect.center();
    let p = |x: f32, y: f32| c + egui::vec2(x, y);
    let painter = ui.painter();
    let line = |points: Vec<egui::Pos2>| {
        painter.add(egui::Shape::line(points, stroke));
    };
    match icon {
        Icon::Back => {
            line(vec![p(7.0, 0.0), p(-7.0, 0.0)]);
            line(vec![p(-1.0, -6.0), p(-7.0, 0.0), p(-1.0, 6.0)]);
        }
        Icon::Forward => {
            line(vec![p(-7.0, 0.0), p(7.0, 0.0)]);
            line(vec![p(1.0, -6.0), p(7.0, 0.0), p(1.0, 6.0)]);
        }
        Icon::Up => {
            line(vec![p(0.0, 7.0), p(0.0, -7.0)]);
            line(vec![p(-6.0, -1.0), p(0.0, -7.0), p(6.0, -1.0)]);
        }
        Icon::Refresh => {
            let arc: Vec<_> = (0..=28)
                .map(|i| {
                    let a = 0.35 + i as f32 / 28.0 * 5.2;
                    p(a.cos() * 7.0, a.sin() * 7.0)
                })
                .collect();
            let end = arc[28];
            line(arc);
            let a = 5.55_f32;
            let dir = egui::vec2(-a.sin(), a.cos());
            let out = egui::vec2(a.cos(), a.sin());
            painter.add(egui::Shape::convex_polygon(
                vec![end + dir * 5.0, end + out * 3.8, end - out * 3.8],
                color,
                egui::Stroke::NONE,
            ));
        }
        Icon::Home => {
            line(vec![p(-8.0, -1.0), p(0.0, -8.0), p(8.0, -1.0)]);
            line(vec![p(-5.5, -2.5), p(-5.5, 7.0), p(5.5, 7.0), p(5.5, -2.5)]);
        }
        Icon::Edit => {
            line(vec![p(-6.0, 6.0), p(-5.0, 2.0), p(3.5, -6.5), p(6.5, -3.5), p(-2.0, 5.0), p(-6.0, 6.0)]);
            line(vec![p(1.0, -4.0), p(4.0, -1.0)]);
        }
    }
    response.on_hover_text(tooltip)
}

fn paint_folder_icon(painter: &egui::Painter, center: egui::Pos2) {
    let min = center - egui::vec2(10.0, 8.0);
    let tab = egui::Rect::from_min_size(min, egui::vec2(9.0, 6.0));
    let body = egui::Rect::from_min_size(min + egui::vec2(0.0, 3.0), egui::vec2(20.0, 13.0));
    painter.rect_filled(tab, 2.0, YELLOW.gamma_multiply(0.75));
    painter.rect_filled(body, 3.0, YELLOW);
}

fn paint_file_icon(painter: &egui::Painter, center: egui::Pos2, path: &Path) {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let color = match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "webm" => egui::Color32::from_rgb(190, 100, 230),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "psd" | "dds" => GREEN,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => egui::Color32::from_rgb(235, 130, 60),
        "zip" | "rar" | "7z" | "tar" | "gz" | "iso" => egui::Color32::from_rgb(200, 150, 40),
        "exe" | "dll" | "msi" | "sys" => RED,
        _ => ACCENT,
    };
    let rect = egui::Rect::from_center_size(center, egui::vec2(34.0, 30.0));
    painter.rect_filled(rect, 3.0, color.gamma_multiply(0.22));
    let label: String = if ext.is_empty() {
        "?".into()
    } else {
        ext.chars().take(4).collect::<String>().to_uppercase()
    };
    painter.text(
        center,
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(9.5),
        color,
    );
}

fn paint_trash_icon(painter: &egui::Painter, c: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.5, color);
    let p = |x: f32, y: f32| c + egui::vec2(x, y);
    for points in [
        vec![p(-7.0, -5.0), p(7.0, -5.0)],
        vec![p(-2.5, -5.0), p(-2.5, -7.5), p(2.5, -7.5), p(2.5, -5.0)],
        vec![p(-5.0, -5.0), p(-4.0, 7.5), p(4.0, 7.5), p(5.0, -5.0)],
        vec![p(-1.5, -1.5), p(-1.5, 4.0)],
        vec![p(1.5, -1.5), p(1.5, 4.0)],
    ] {
        painter.add(egui::Shape::line(points, stroke));
    }
}

/// Recycle Bin button at the right end of a row, visible while the row is hovered.
fn trash_button(ui: &mut egui::Ui, row: &egui::Response, visible: bool) -> bool {
    let rect = egui::Rect::from_center_size(
        egui::pos2(row.rect.right() - 22.0, row.rect.center().y),
        egui::vec2(30.0, 30.0),
    );
    let response = ui.interact(rect, row.id.with("trash"), egui::Sense::click());
    if visible {
        let hot = response.hovered();
        if hot {
            ui.painter().rect_filled(rect, 3.0, RED.gamma_multiply(0.22));
        }
        paint_trash_icon(ui.painter(), rect.center(), if hot { RED } else { DIM });
    }
    response.on_hover_text(crate::i18n::t("Löschen (Entf)")).clicked()
}

/// Right edges of the numeric columns, shared by the header and the rows.
struct Columns {
    date: f32,
    files: f32,
    size: f32,
    share: f32,
    name_end: f32,
}

impl Columns {
    fn of(rect: egui::Rect) -> Self {
        let date = rect.right() - 48.0;
        let files = date - 110.0;
        let size = files - 90.0;
        let share = size - 100.0;
        Columns {
            date,
            files,
            size,
            share,
            name_end: share - 60.0,
        }
    }
}

/// Clickable column headers that toggle the sort order.
fn folder_header(ui: &mut egui::Ui, current: &mut SortKey, ascending: &mut bool) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width() - 12.0, 24.0), egui::Sense::hover());
    let c = Columns::of(rect);
    let span = |left: f32, right: f32| {
        egui::Rect::from_x_y_ranges(left..=right, rect.y_range())
    };
    let cells = [
        ("Ordner", Some(SortKey::Name), span(rect.left(), c.name_end), false),
        ("Anteil", None, span(c.name_end, c.share), true),
        ("Größe", Some(SortKey::Size), span(c.share, c.size), true),
        ("Dateien", Some(SortKey::Files), span(c.size, c.files), true),
        ("Geändert", Some(SortKey::Modified), span(c.files, c.date), true),
    ];
    for (label, key, cell, right) in cells {
        let mut color = DIM;
        let mut text = crate::i18n::t(label).to_string();
        if let Some(key) = key {
            let response = ui
                .interact(cell, ui.scope_id().with(label), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.hovered() {
                color = TEXT;
            }
            if *current == key {
                color = ACCENT;
                text.push_str(if *ascending { " ^" } else { " v" });
            }
            if response.clicked() {
                if *current == key {
                    *ascending = !*ascending;
                } else {
                    *current = key;
                    *ascending = key == SortKey::Name;
                }
            }
        }
        let (pos, align) = if right {
            (egui::pos2(cell.right(), cell.center().y), egui::Align2::RIGHT_CENTER)
        } else {
            (egui::pos2(cell.left() + 14.0, cell.center().y), egui::Align2::LEFT_CENTER)
        };
        ui.painter()
            .text(pos, align, text, egui::FontId::proportional(12.5), color);
    }
}

/// One folder as a full-width clickable row; its share is drawn as the background.
fn folder_row(ui: &mut egui::Ui, row: &Row, denominator: f64, selected: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width() - 12.0, 38.0), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter();
    let hovered = response.hovered() || response.context_menu_opened();
    painter.rect_filled(rect, 3.0, if hovered { ROW_HOVER } else { ROW });
    if selected {
        painter.rect_stroke(rect, 3.0, egui::Stroke::new(1.5, ACCENT), egui::StrokeKind::Inside);
    }

    let c = Columns::of(rect);
    let y = rect.center().y;
    let font = egui::FontId::proportional(14.0);
    let right = |x: f32, text: String, color: egui::Color32| {
        painter.text(egui::pos2(x, y), egui::Align2::RIGHT_CENTER, text, font.clone(), color);
    };
    match &row.size {
        Some(size) => {
            let share = (size.bytes as f64 / denominator) as f32;
            let color = share_color(share);
            if size.bytes > 0 {
                let mut bar = rect;
                bar.set_width((rect.width() * share).max(4.0));
                painter
                    .with_clip_rect(bar.intersect(ui.clip_rect()))
                    .rect_filled(rect, 3.0, color.gamma_multiply(if hovered { 0.28 } else { 0.19 }));
            }
            right(c.share, format!("{:.0} %", share * 100.0), color);
            right(c.size, human(size.bytes), TEXT);
            right(c.files, count(size.files), DIM);
            right(c.date, format_date(size.newest), DIM);
        }
        None => right(c.size, "...".into(), DIM),
    }

    paint_folder_icon(painter, egui::pos2(rect.left() + 26.0, y));
    let clip = egui::Rect::from_x_y_ranges(rect.left()..=c.name_end, rect.y_range());
    painter.with_clip_rect(clip.intersect(ui.clip_rect())).text(
        egui::pos2(rect.left() + 48.0, y),
        egui::Align2::LEFT_CENTER,
        &row.name,
        egui::FontId::proportional(14.5),
        TEXT,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(&row.name)
}

/// One of the largest files: name on top, its folder below.
fn file_row(ui: &mut egui::Ui, file: &FileInfo, selected: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width() - 12.0, 48.0), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter();
    let hovered = response.hovered() || response.context_menu_opened();
    painter.rect_filled(rect, 3.0, if hovered { ROW_HOVER } else { ROW });
    if selected {
        painter.rect_stroke(rect, 3.0, egui::Stroke::new(1.5, ACCENT), egui::StrokeKind::Inside);
    }
    paint_file_icon(painter, egui::pos2(rect.left() + 29.0, rect.center().y), &file.path);

    let right = rect.right() - 48.0;
    let y = rect.center().y;
    painter.text(
        egui::pos2(right, y),
        egui::Align2::RIGHT_CENTER,
        format_date(file.modified),
        egui::FontId::proportional(14.0),
        DIM,
    );
    painter.text(
        egui::pos2(right - 110.0, y),
        egui::Align2::RIGHT_CENTER,
        human(file.bytes),
        egui::FontId::proportional(14.0),
        TEXT,
    );

    let clip = egui::Rect::from_x_y_ranges(rect.left()..=right - 205.0, rect.y_range());
    let clipped = painter.with_clip_rect(clip.intersect(ui.clip_rect()));
    let name = file.path.file_name().unwrap_or_default().to_string_lossy();
    let parent = file.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
    clipped.text(
        egui::pos2(rect.left() + 56.0, y - 9.0),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(14.5),
        TEXT,
    );
    clipped.text(
        egui::pos2(rect.left() + 56.0, y + 10.0),
        egui::Align2::LEFT_CENTER,
        parent,
        egui::FontId::proportional(11.5),
        DIM,
    );
    response.on_hover_text(crate::i18n::tf("{}\nDoppelklick: im Explorer anzeigen", &[&file.path.display()]))
}

/// The current path as clickable segments.
fn breadcrumbs(ui: &mut egui::Ui, current: &Path, actions: &mut Vec<Action>) {
    let mut parts: Vec<&Path> = current
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    parts.reverse();
    egui::ScrollArea::horizontal()
        .stick_to_right(true)
        .max_width(ui.available_width() - 44.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                ui.spacing_mut().button_padding.x = 7.0;
                for (i, part) in parts.iter().enumerate() {
                    if i > 0 {
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(10.0, 30.0), egui::Sense::hover());
                        let c = r.center();
                        ui.painter().add(egui::Shape::line(
                            vec![
                                c + egui::vec2(-2.0, -4.5),
                                c + egui::vec2(2.5, 0.0),
                                c + egui::vec2(-2.0, 4.5),
                            ],
                            egui::Stroke::new(1.4, DIM),
                        ));
                    }
                    let label = match part.file_name() {
                        Some(name) => name.to_string_lossy().into_owned(),
                        None => part.display().to_string().trim_end_matches('\\').to_string(),
                    };
                    let last = i + 1 == parts.len();
                    let text = egui::RichText::new(label).color(if last { TEXT } else { DIM });
                    let button = egui::Button::new(if last { text.strong() } else { text })
                        .frame_when_inactive(last);
                    if ui.add(button).clicked() && !last {
                        actions.push(Action::Navigate(part.to_path_buf()));
                    }
                }
            });
        });
}

/// True if Ctrl was down for the click. The modifier stored in the click event
/// is checked too, because Ctrl may already be released when the frame runs.
fn ctrl_held(ui: &egui::Ui) -> bool {
    ui.input(|i| {
        i.modifiers.command
            || i.events.iter().any(|e| {
                matches!(e, egui::Event::PointerButton { modifiers, .. } if modifiers.command)
            })
    })
}

/// Right-click menu shared by folder rows and file rows.
fn row_menu(ui: &mut egui::Ui, path: &Path, is_dir: bool, actions: &mut Vec<Action>) {
    if is_dir && ui.button(crate::i18n::t("Öffnen")).clicked() {
        actions.push(Action::Navigate(path.to_path_buf()));
        ui.close();
    }
    if ui.button(crate::i18n::t("Im Explorer anzeigen")).clicked() {
        actions.push(Action::Reveal(path.to_path_buf()));
        ui.close();
    }
    if ui.button(crate::i18n::t("Pfad kopieren")).clicked() {
        actions.push(Action::Copy(path.display().to_string()));
        ui.close();
    }
    ui.separator();
    if ui.button(crate::i18n::t("Löschen ...")).clicked() {
        actions.push(Action::Trash(vec![path.to_path_buf()]));
        ui.close();
    }
}

/// Start page: one card per drive with its usage.
fn drive_overview(
    ui: &mut egui::Ui,
    drives: &[(PathBuf, Option<(u64, u64)>)],
    actions: &mut Vec<Action>,
) {
    ui.add_space(8.0);
    ui.heading(crate::i18n::t("Dieser PC"));
    ui.add_space(8.0);
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let width = ui.available_width() - 12.0;
        let columns = ((width / 310.0).floor() as usize).max(1);
        let card_w = (width - 10.0 * (columns - 1) as f32) / columns as f32;
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
        for chunk in drives.chunks(columns) {
            ui.horizontal(|ui| {
                for (path, space) in chunk {
                    let (rect, response) =
                        ui.allocate_exact_size(egui::vec2(card_w, 112.0), egui::Sense::click());
                    let painter = ui.painter();
                    painter.rect_filled(rect, 3.0, if response.hovered() { ROW_HOVER } else { ROW });
                    let inner = rect.shrink(18.0);
                    let name = path.display().to_string().trim_end_matches('\\').to_string();
                    painter.text(inner.left_top(), egui::Align2::LEFT_TOP, name, egui::FontId::proportional(22.0), TEXT);
                    let bar = egui::Rect::from_min_size(inner.left_top() + egui::vec2(0.0, 39.0), egui::vec2(inner.width(), 9.0));
                    painter.rect_filled(bar, 2.0, BG);
                    let text = if let Some((total, free)) = space {
                        let used = total.saturating_sub(*free);
                        let share = used as f32 / *total as f32;
                        let color = if share >= 0.9 { RED } else if share >= 0.75 { YELLOW } else { GREEN };
                        let mut fill = bar;
                        fill.set_width((bar.width() * share).max(6.0));
                        painter.rect_filled(fill, 2.0, color);
                        painter.text(inner.right_top(), egui::Align2::RIGHT_TOP, format!("{:.0} %", share * 100.0), egui::FontId::proportional(16.0), color);
                        crate::i18n::tf("{} von {} belegt, {} frei", &[&human(used), &human(*total), &human(*free)])
                    } else {
                        crate::i18n::t("Nicht verfügbar").to_string()
                    };
                    painter.text(inner.left_bottom(), egui::Align2::LEFT_BOTTOM, text, egui::FontId::proportional(12.5), DIM);
                    if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        actions.push(Action::Navigate(path.clone()));
                    }
                }
            });
        }
    });
}

/// Squarified treemap: one rectangle per value, areas proportional to the
/// values. `values` must be positive and sorted in descending order.
fn squarify(values: &[f64], mut free: egui::Rect) -> Vec<egui::Rect> {
    let total: f64 = values.iter().sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let scale = free.width() as f64 * free.height() as f64 / total;
    let areas: Vec<f64> = values.iter().map(|v| v * scale).collect();
    let worst = |row: &[f64], side: f64| {
        let sum: f64 = row.iter().sum();
        row.iter()
            .map(|a| (side * side * a / (sum * sum)).max(sum * sum / (side * side * a)))
            .fold(0.0, f64::max)
    };
    let mut out = Vec::with_capacity(areas.len());
    let mut start = 0;
    while start < areas.len() {
        let side = free.width().min(free.height()).max(0.001) as f64;
        let mut end = start + 1;
        while end < areas.len() && worst(&areas[start..end + 1], side) <= worst(&areas[start..end], side) {
            end += 1;
        }
        let sum: f64 = areas[start..end].iter().sum();
        let thick = (sum / side) as f32;
        let wide = free.width() >= free.height();
        let mut offset = 0.0f32;
        for a in &areas[start..end] {
            let len = (a / sum * side) as f32;
            out.push(if wide {
                egui::Rect::from_min_size(free.min + egui::vec2(0.0, offset), egui::vec2(thick, len))
            } else {
                egui::Rect::from_min_size(free.min + egui::vec2(offset, 0.0), egui::vec2(len, thick))
            });
            offset += len;
        }
        if wide {
            free.min.x += thick;
        } else {
            free.min.y += thick;
        }
        start = end;
    }
    out
}

fn treemap(ui: &mut egui::Ui, rows: &[Row], loose: &Size, total: u64, actions: &mut Vec<Action>) {
    const COLORS: [egui::Color32; 8] = [
        egui::Color32::from_rgb(82, 110, 220),
        egui::Color32::from_rgb(150, 88, 205),
        egui::Color32::from_rgb(42, 150, 140),
        egui::Color32::from_rgb(200, 100, 70),
        egui::Color32::from_rgb(190, 75, 125),
        egui::Color32::from_rgb(70, 140, 80),
        egui::Color32::from_rgb(175, 135, 40),
        egui::Color32::from_rgb(55, 135, 185),
    ];
    let mut items: Vec<(String, u64, Option<&Path>)> = rows
        .iter()
        .filter_map(|r| {
            let bytes = r.size.as_ref()?.bytes;
            (bytes > 0).then(|| (r.name.clone(), bytes, Some(r.path.as_path())))
        })
        .collect();
    if loose.bytes > 0 {
        items.push((crate::i18n::t("Dateien direkt hier").into(), loose.bytes, None));
    }
    items.sort_by(|a, b| b.1.cmp(&a.1));
    let (area, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
    if items.is_empty() {
        ui.painter().text(area.center(), egui::Align2::CENTER_CENTER, crate::i18n::t("Noch nichts anzuzeigen."), egui::FontId::proportional(14.5), DIM);
        return;
    }
    let values: Vec<f64> = items.iter().map(|i| i.1 as f64).collect();
    let rects = squarify(&values, area);
    for (n, ((name, bytes, path), raw)) in items.iter().zip(rects).enumerate() {
        let rect = if raw.width() > 4.0 && raw.height() > 4.0 { raw.shrink(1.5) } else { raw };
        let response = ui.interact(rect, ui.scope_id().with(("tile", n)), egui::Sense::click());
        let base = if path.is_some() { COLORS[n % COLORS.len()] } else { ROW_HOVER };
        let fill = if response.hovered() { base } else { base.gamma_multiply(0.72) };
        ui.painter().rect_filled(rect, 3.0, fill);
        let share = *bytes as f64 / total.max(1) as f64 * 100.0;
        if rect.width() > 58.0 && rect.height() > 24.0 {
            let painter = ui.painter().with_clip_rect(rect.shrink(4.0).intersect(ui.clip_rect()));
            painter.text(rect.min + egui::vec2(9.0, 7.0), egui::Align2::LEFT_TOP, name, egui::FontId::proportional(13.5), TEXT);
            if rect.height() > 46.0 {
                painter.text(rect.min + egui::vec2(9.0, 26.0), egui::Align2::LEFT_TOP, human(*bytes), egui::FontId::proportional(12.0), TEXT.gamma_multiply(0.75));
            }
        }
        let response = response.on_hover_text(format!("{name}\n{}  ({share:.1} %)", human(*bytes)));
        if let Some(path) = path {
            if response.clicked() {
                actions.push(Action::Navigate(path.to_path_buf()));
            }
            response.context_menu(|ui| row_menu(ui, path, true, actions));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.titled != Some(i18n::lang()) {
            self.titled = Some(i18n::lang());
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(APP_TITLE.into()));
        }
        self.poll();
        self.search.poll();
        self.cleaner.poll();
        self.bin.poll(&mut self.notice);
        ctx.request_repaint_after(Duration::from_secs(5));
        if !self.loaded || self.busy || self.turbo.is_some() || self.search.running() || self.cleaner.running() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        let mut actions: Vec<Action> = Vec::new();
        let mut tab = self.tab;
        let mut sort_key = self.sort_key;
        let mut sort_asc = self.sort_asc;
        let can_back = self.hist_idx > 0;
        let can_forward = self.hist_idx + 1 < self.history.len();
        let home = self.current.as_os_str().is_empty();
        let can_up = !home;
        let total = self.total_bytes();
        let errors = self.total_errors();

        let bar_frame = egui::Frame::new()
            .fill(PANEL)
            .inner_margin(egui::Margin::symmetric(12, 8));
        egui::Panel::top("top").frame(bar_frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                if icon_button(ui, Icon::Home, true, crate::i18n::t("Laufwerke")).clicked() {
                    actions.push(Action::Navigate(PathBuf::new()));
                }
                if icon_button(ui, Icon::Back, can_back, crate::i18n::t("Zurück")).clicked() {
                    actions.push(Action::Back);
                }
                if icon_button(ui, Icon::Forward, can_forward, crate::i18n::t("Vor")).clicked() {
                    actions.push(Action::Forward);
                }
                if icon_button(ui, Icon::Up, can_up, crate::i18n::t("Hoch")).clicked() {
                    if let Some(parent) = self.current.parent() {
                        actions.push(Action::Navigate(parent.to_path_buf()));
                    } else {
                        actions.push(Action::Navigate(PathBuf::new()));
                    }
                }
                if icon_button(ui, Icon::Refresh, true, crate::i18n::t("Neu scannen")).clicked() {
                    actions.push(Action::Rescan);
                }
                if self.editing_path {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.path_input)
                            .margin(egui::Margin::symmetric(10, 7))
                            .desired_width(ui.available_width()),
                    );
                    if edit.lost_focus() {
                        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            let typed = PathBuf::from(self.path_input.trim());
                            if typed.is_dir() {
                                actions.push(Action::Navigate(typed));
                            } else {
                                self.notice = crate::i18n::tf("Kein Ordner: {}", &[&self.path_input.trim()]);
                            }
                        }
                        self.editing_path = false;
                    } else if !edit.has_focus() {
                        edit.request_focus();
                    }
                } else {
                    breadcrumbs(ui, &self.current, &mut actions);
                    if icon_button(ui, Icon::Edit, true, crate::i18n::t("Pfad eingeben")).clicked() {
                        self.path_input = self.current.display().to_string();
                        self.editing_path = true;
                    }
                }
            });
        });

        egui::Panel::bottom("bottom").frame(bar_frame).show(ui, |ui| {
            ui.add_space(4.0);
            if !self.selected.is_empty() {
                ui.horizontal(|ui| {
                    ui.colored_label(ACCENT, crate::i18n::tf("{} ausgewählt", &[&self.selected.len()]));
                    if ui.button(crate::i18n::t("Löschen (Entf)")).clicked() {
                        actions.push(Action::Trash(self.selected.iter().cloned().collect()));
                    }
                    if ui.button(crate::i18n::t("Auswahl aufheben")).clicked() {
                        actions.push(Action::ClearSelection);
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
            self.bin.button(ui);
            if !system::is_admin() && ui.button(crate::i18n::t("Als Admin neu starten")).clicked() {
                actions.push(Action::Admin);
            }
            if home {
                ui.label(crate::i18n::t("Laufwerk anklicken zum Scannen"));
            } else {
            if self.loaded {
                ui.label(crate::i18n::tf("Gesamt: {}   |   Dateien direkt in diesem Ordner: {} ({})   |   {}", &[&human(total), &human(self.loose.bytes), &count(self.loose.files), &self.status]));
            } else {
                let done = self.rows.iter().filter(|r| r.size.is_some()).count();
                ui.spinner();
                ui.label(crate::i18n::tf("{} von {} Ordnern   |   {} Dateien   |   {} s", &[&done, &self.rows.len(), &count(system::SCANNED.load(Ordering::Relaxed)), &self.scan_started.elapsed().as_secs()]));
                if ui.button(crate::i18n::t("Abbrechen")).clicked() {
                    actions.push(Action::CancelScan);
                }
            }
            if let Some(percent) = self.turbo {
                ui.label(crate::i18n::tf("Lese MFT ... {} %", &[&percent]));
            } else if self.index.is_none() {
                let hint = crate::i18n::t("Liest das ganze Laufwerk über die MFT, so wie WizTree. Nur NTFS, braucht Adminrechte.");
                if ui.button(crate::i18n::t("Turbo-Scan")).on_hover_text(hint).clicked() {
                    actions.push(Action::Turbo);
                }
            } else {
                ui.colored_label(GREEN, crate::i18n::t("Turbo"));
            }
            }
            });
            if !self.notice.is_empty() {
                ui.label(&self.notice);
            }
            if errors > 0 {
                let text = egui::RichText::new(crate::i18n::tf("{} Einträge konnten nicht gelesen werden (z. B. Zugriff verweigert). Größen können zu klein sein. Klicken für Details.", &[&errors]))
                .color(egui::Color32::from_rgb(220, 140, 40));
                if ui
                    .add(egui::Label::new(text).sense(egui::Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.show_bad = true;
                }
            }
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            if home {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.home_tab, 0, crate::i18n::t("Laufwerke"));
                    ui.selectable_value(&mut self.home_tab, 1, crate::i18n::t("Aufräumen"));
                    ui.selectable_value(&mut self.home_tab, 2, crate::i18n::t("Einstellungen"));
                });
                ui.separator();
                match self.home_tab {
                    1 => extras::clean_tab(ui, &mut self.cleaner, &self.current, &mut actions),
                    2 => {
                        if self.settings.page(ui, &mut self.notice) {
                            self.cache.clear();
                        }
                    }
                    _ => drive_overview(ui, &self.drives, &mut actions),
                }
                return;
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut tab, Tab::Folders, crate::i18n::t("Ordner"));
                ui.selectable_value(&mut tab, Tab::Files, crate::i18n::t("Größte Dateien"));
                ui.selectable_value(&mut tab, Tab::Map, crate::i18n::t("Treemap"));
                ui.selectable_value(&mut tab, Tab::Search, crate::i18n::t("Suche"));
                ui.selectable_value(&mut tab, Tab::Clean, crate::i18n::t("Aufräumen"));
                if matches!(tab, Tab::Folders | Tab::Files | Tab::Search) {
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new(crate::i18n::t("Strg+Klick: mehrere auswählen")).size(12.0).color(DIM));
                }
            });
            ui.separator();

            match tab {
                Tab::Folders => {
                    let mut order: Vec<usize> = (0..self.rows.len()).collect();
                    order.sort_by(|&a, &b| {
                        let (ra, rb) = (&self.rows[a], &self.rows[b]);
                        let ordering = match sort_key {
                            SortKey::Name => ra.name.to_lowercase().cmp(&rb.name.to_lowercase()),
                            SortKey::Size => ra
                                .size
                                .as_ref()
                                .map(|s| s.bytes)
                                .cmp(&rb.size.as_ref().map(|s| s.bytes)),
                            SortKey::Files => ra
                                .size
                                .as_ref()
                                .map(|s| s.files)
                                .cmp(&rb.size.as_ref().map(|s| s.files)),
                            SortKey::Modified => ra
                                .size
                                .as_ref()
                                .and_then(|s| s.newest)
                                .cmp(&rb.size.as_ref().and_then(|s| s.newest)),
                        };
                        if sort_asc {
                            ordering
                        } else {
                            ordering.reverse()
                        }
                    });

                    let denominator = total.max(1) as f64;

                    folder_header(ui, &mut sort_key, &mut sort_asc);
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for &i in &order {
                            let row = &self.rows[i];
                            let selected = self.selected.contains(&row.path);
                            let response = folder_row(ui, row, denominator, selected);
                            let hovered = ui.rect_contains_pointer(response.rect);
                            if trash_button(ui, &response, hovered) {
                                actions.push(Action::Trash(if selected {
                                    self.selected.iter().cloned().collect()
                                } else {
                                    vec![row.path.clone()]
                                }));
                            } else if response.clicked() {
                                if ctrl_held(ui) {
                                    actions.push(Action::Select(row.path.clone()));
                                } else {
                                    actions.push(Action::Navigate(row.path.clone()));
                                }
                            }
                            response.context_menu(|ui| row_menu(ui, &row.path, true, &mut actions));
                        }
                    });
                }
                Tab::Files => {
                    if self.top_files.is_empty() && self.loaded {
                        ui.label(crate::i18n::t("Keine Dateien gefunden."));
                    }
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for file in &self.top_files {
                            let selected = self.selected.contains(&file.path);
                            let response = file_row(ui, file, selected);
                            let hovered = ui.rect_contains_pointer(response.rect);
                            if trash_button(ui, &response, hovered) {
                                actions.push(Action::Trash(if selected {
                                    self.selected.iter().cloned().collect()
                                } else {
                                    vec![file.path.clone()]
                                }));
                            } else if response.double_clicked() {
                                actions.push(Action::Reveal(file.path.clone()));
                            } else if response.clicked() && ctrl_held(ui) {
                                actions.push(Action::Select(file.path.clone()));
                            }
                            response.context_menu(|ui| row_menu(ui, &file.path, false, &mut actions));
                        }
                    });
                }
                Tab::Map => treemap(ui, &self.rows, &self.loose, total, &mut actions),
                Tab::Search => extras::search_tab(ui, &mut self.search, &self.selected, &mut actions),
                Tab::Clean => extras::clean_tab(ui, &mut self.cleaner, &self.current, &mut actions),
            }
        });

        // One confirmation before moving anything to the Recycle Bin.
        let mut confirm_trash = false;
        let mut cancel_trash = false;
        if !self.pending_trash.is_empty() {
            egui::Window::new(crate::i18n::t("Löschen?"))
                .id(egui::Id::unique("confirm delete"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    for path in self.pending_trash.iter().take(5) {
                        ui.label(path.display().to_string());
                    }
                    if self.pending_trash.len() > 5 {
                        ui.label(crate::i18n::tf("... und {} weitere", &[&(self.pending_trash.len() - 5)]));
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        for method in fastbin::Method::ALL {
                            let button = egui::Button::new(method.name()).selected(self.trash_method == method);
                            if ui.add(button).on_hover_text(method.hint()).clicked() {
                                self.trash_method = method;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    let direct = self.trash_method == fastbin::Method::Direct;
                    ui.horizontal(|ui| {
                        let mut label = egui::RichText::new(crate::i18n::t("Löschen (Enter)"));
                        if direct {
                            label = label.color(RED);
                        }
                        if ui.button(label).clicked() {
                            confirm_trash = true;
                        }
                        if ui.button(crate::i18n::t("Abbrechen (Esc)")).clicked() {
                            cancel_trash = true;
                        }
                    });
                });
            ctx.input(|i| {
                confirm_trash |= i.key_pressed(egui::Key::Enter);
                cancel_trash |= i.key_pressed(egui::Key::Escape);
            });
        } else if !self.selected.is_empty() && !self.editing_path && !self.busy && !ctx.text_edit_focused() {
            if ctx.input(|i| i.key_pressed(egui::Key::Delete)) {
                actions.push(Action::Trash(self.selected.iter().cloned().collect()));
            }
        }
        if cancel_trash {
            self.pending_trash.clear();
        } else if confirm_trash && !self.busy {
            let paths = std::mem::take(&mut self.pending_trash);
            self.selected.clear();
            self.busy = true;
            self.notice = crate::i18n::t(if self.trash_method == fastbin::Method::Direct { "Lösche ..." } else { "Verschiebe in den Papierkorb ..." }).into();
            move_to_recycle_bin(paths, self.trash_method, self.tx.clone());
        }

        self.bin.dialog(&ctx);

        if self.show_bad {
            let mut open = true;
            let paths = self.bad_paths();
            egui::Window::new(crate::i18n::t("Nicht lesbar"))
                .open(&mut open)
                .collapsible(false)
                .default_size([640.0, 360.0])
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button(crate::i18n::t("Liste kopieren")).clicked() {
                            let text: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                            actions.push(Action::Copy(text.join("\r\n")));
                        }
                        if !system::is_admin() && ui.button(crate::i18n::t("Als Admin neu starten")).clicked() {
                            actions.push(Action::Admin);
                        }
                    });
                    if (paths.len() as u64) < errors {
                        ui.label(egui::RichText::new(crate::i18n::tf("{} von {} Pfaden:", &[&paths.len(), &errors])).color(DIM));
                    }
                    egui::ScrollArea::both().auto_shrink(false).show_rows(ui, 18.0, paths.len(), |ui, range| {
                        for path in &paths[range] {
                            ui.add(egui::Label::new(path.display().to_string()).extend());
                        }
                    });
                });
            self.show_bad = open;
        }

        if tab != self.tab {
            self.selected.clear();
        }
        self.tab = tab;
        self.sort_key = sort_key;
        self.sort_asc = sort_asc;

        for action in actions {
            match action {
                Action::Navigate(path) => self.go(path),
                Action::Back => {
                    if self.hist_idx > 0 {
                        self.hist_idx -= 1;
                        let path = self.history[self.hist_idx].clone();
                        self.start_scan(path);
                    }
                }
                Action::Forward => {
                    if self.hist_idx + 1 < self.history.len() {
                        self.hist_idx += 1;
                        let path = self.history[self.hist_idx].clone();
                        self.start_scan(path);
                    }
                }
                Action::CancelScan => {
                    self.cancel.store(true, Ordering::Relaxed);
                    self.gen += 1;
                    self.loaded = true;
                    self.status = crate::i18n::t("Abgebrochen, Größen unvollständig").into();
                }
                Action::Admin => {
                    if system::restart_as_admin(&self.current) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        self.notice = crate::i18n::t("Nicht als Administrator gestartet").into();
                    }
                }
                Action::Turbo => {
                    let text = self.current.display().to_string();
                    let drive = text.get(..2).filter(|d| d.ends_with(':')).map(str::to_string);
                    match drive {
                        _ if !system::is_admin() => {
                            self.notice = crate::i18n::t("Der Turbo-Scan braucht Adminrechte: unten auf \"Als Admin neu starten\" klicken.").into();
                        }
                        Some(drive) if self.turbo.is_none() => {
                            self.turbo = Some(0);
                            let tx = self.tx.clone();
                            thread::spawn(move || {
                                let last = std::sync::atomic::AtomicU8::new(0);
                                let report = tx.clone();
                                let result = mft::Index::scan(&drive, &move |p: u8| {
                                    if last.swap(p, Ordering::Relaxed) != p {
                                        let _ = report.send(Msg::TurboProgress(p));
                                    }
                                });
                                let _ = tx.send(Msg::TurboDone(result));
                            });
                        }
                        _ => {}
                    }
                }
                Action::Rescan => {
                    self.index = None;
                    self.stale.clear();
                    self.cache.clear();
                    let path = self.current.clone();
                    self.start_scan(path);
                }
                Action::Reveal(path) => reveal_in_explorer(&path),
                Action::Copy(text) => ctx.copy_text(text),
                Action::Trash(paths) => {
                    if !self.busy {
                        self.trash_method = fastbin::Method::saved();
                        self.pending_trash = paths
                            .iter()
                            .filter_map(|p| std::path::absolute(p).ok())
                            .collect();
                    }
                }
                Action::Select(path) => {
                    if !self.selected.remove(&path) {
                        self.selected.insert(path);
                    }
                }
                Action::ClearSelection => self.selected.clear(),
            }
        }
    }
}

fn main() -> eframe::Result {
    i18n::load();
    let start = env::args_os()
        .nth(1)
        .map(system::clean_argument)
        .unwrap_or_default();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_TITLE)
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon.rgba").to_vec(),
                width: 256,
                height: 256,
            })
            .with_inner_size([1040.0, 660.0]),
        ..Default::default()
    };

    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx);
            Ok(Box::new(App::new(start)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, len: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; len]).unwrap();
    }

    #[test]
    fn sums_counts_and_ranks_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("test-tmp-sizes");
        let _ = fs::remove_dir_all(&root);
        write(&root.join("a.bin"), 1000);
        write(&root.join("sub").join("b.bin"), 5000);
        write(&root.join("sub").join("deep").join("c.bin"), 300);

        let cancel = AtomicBool::new(false);
        let size = dir_size(&root, &cancel);
        assert_eq!(size.bytes, 6300);
        assert_eq!(size.files, 3);
        assert_eq!(size.errors, 0);
        assert_eq!(size.top.len(), 3);
        assert_eq!(size.top[0].bytes, 5000);
        assert_eq!(size.top[2].bytes, 300);

        let level = read_level(&root).unwrap();
        assert_eq!(level.loose.bytes, 1000);
        assert_eq!(level.loose.files, 1);
        assert_eq!(level.folders.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn junction_is_not_followed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("test-tmp-junction");
        let _ = fs::remove_dir_all(&root);
        write(&root.join("real").join("x.bin"), 2000);
        let link = root.join("link");
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(root.join("real"))
            .output()
            .unwrap();
        assert!(status.status.success(), "mklink failed");

        let cancel = AtomicBool::new(false);
        let size = dir_size(&root, &cancel);
        // Counted once through "real", not a second time through the junction.
        assert_eq!(size.bytes, 2000);
        assert_eq!(size.files, 1);

        let _ = Command::new("cmd").args(["/C", "rmdir"]).arg(&link).output();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn treemap_areas_match_values() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let values = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
        let rects = squarify(&values, area);
        assert_eq!(rects.len(), values.len());
        for (rect, value) in rects.iter().zip(values) {
            assert!((rect.area() - value as f32 * 10_000.0).abs() < 50.0);
            assert!(area.expand(0.1).contains_rect(*rect));
        }
    }

    /// Leaves two tiny files in the real Recycle Bin, so it only runs on request.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn recycles_several_paths_with_spaces() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("test tmp trash");
        let paths = vec![root.join("ordner groesse test 1.txt"), root.join("sub ordner")];
        write(&paths[0], 10);
        write(&paths[1].join("ordner groesse test 2.txt"), 10);
        recycle(&paths).unwrap();
        assert!(!paths[0].exists() && !paths[1].exists());
        let _ = fs::remove_dir(&root);
    }

    #[test]
    fn formats_sizes_and_dates() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(1536), "1,5 KB");
        assert_eq!(human(1024 * 1024 * 1024), "1,0 GB");
        assert_eq!(human(150 * 1024 * 1024), "150 MB");
        assert_eq!(count(1234567), "1.234.567");
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(format_date(Some(t)), "14.11.2023");
    }
}
