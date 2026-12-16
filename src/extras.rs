//! Search, cleanup suggestions and emptying the Recycle Bin.

use super::*;
use std::time::Instant;

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

const MAX_HITS: usize = 2000;

struct Hit {
    path: PathBuf,
    bytes: u64,
    is_dir: bool,
}

enum SearchMsg {
    Hit(Hit),
    Done,
}

#[derive(Default)]
pub struct Search {
    root: PathBuf,
    query: String,
    hits: Vec<Hit>,
    rx: Option<Receiver<SearchMsg>>,
    cancel: Arc<AtomicBool>,
    searched: bool,
}

impl Search {
    pub fn running(&self) -> bool {
        self.rx.is_some()
    }

    /// Drops results that belong to another folder.
    pub fn set_root(&mut self, root: &Path) {
        if self.root != root {
            self.cancel.store(true, Ordering::Relaxed);
            *self = Search {
                root: root.to_path_buf(),
                ..Default::default()
            };
        }
    }

    pub fn drop_missing(&mut self) {
        self.hits.retain(|h| fs::symlink_metadata(&h.path).is_ok());
    }

    fn start(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.hits.clear();
        let needle = self.query.trim().to_lowercase();
        if needle.is_empty() {
            self.rx = None;
            self.searched = false;
            return;
        }
        self.searched = true;
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let (root, cancel) = (self.root.clone(), self.cancel.clone());
        thread::spawn(move || {
            search_tree(&root, &needle, &cancel, |hit| {
                tx.send(SearchMsg::Hit(hit)).is_ok()
            });
            let _ = tx.send(SearchMsg::Done);
        });
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut done = false;
        let before = self.hits.len();
        while let Ok(msg) = rx.try_recv() {
            match msg {
                SearchMsg::Hit(hit) => self.hits.push(hit),
                SearchMsg::Done => done = true,
            }
        }
        if self.hits.len() != before {
            self.hits.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        }
        if done {
            self.rx = None;
        }
    }
}

/// Calls `found` for every file or folder below `root` whose name contains
/// `needle` (lowercase). A matching folder is measured and not searched further.
fn search_tree(root: &Path, needle: &str, cancel: &AtomicBool, mut found: impl FnMut(Hit) -> bool) {
    let mut stack = vec![root.to_path_buf()];
    let mut hits = 0;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) || hits >= MAX_HITS {
                return;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if is_link(&meta) {
                continue;
            }
            let matches = entry.file_name().to_string_lossy().to_lowercase().contains(needle);
            let path = entry.path();
            if matches {
                let is_dir = meta.is_dir();
                let bytes = if is_dir { dir_size(&path, cancel).bytes } else { meta.len() };
                if cancel.load(Ordering::Relaxed) || !found(Hit { path, bytes, is_dir }) {
                    return;
                }
                hits += 1;
            } else if meta.is_dir() {
                stack.push(path);
            }
        }
    }
}

pub(super) fn search_tab(
    ui: &mut egui::Ui,
    search: &mut Search,
    selected: &HashSet<PathBuf>,
    actions: &mut Vec<Action>,
) {
    ui.horizontal(|ui| {
        let edit = ui.add(
            egui::TextEdit::singleline(&mut search.query)
                .hint_text(crate::i18n::t("Name oder Endung, z. B. backup oder .rpf"))
                .margin(egui::Margin::symmetric(10, 7))
                .desired_width((ui.available_width() - 130.0).max(120.0)),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if search.running() {
            if ui.button(crate::i18n::t("Abbrechen")).clicked() {
                search.cancel.store(true, Ordering::Relaxed);
            }
        } else if ui.button(crate::i18n::t("Suchen")).clicked() || enter {
            search.start();
        }
    });
    let status = if search.running() {
        crate::i18n::tf("Suche läuft ... {} Treffer", &[&search.hits.len()])
    } else if search.hits.len() >= MAX_HITS {
        crate::i18n::tf("Die ersten {} Treffer. Such genauer, um alles zu sehen.", &[&search.hits.len()])
    } else if search.searched {
        let sum: u64 = search.hits.iter().map(|h| h.bytes).sum();
        crate::i18n::tf("{} Treffer, zusammen {}", &[&search.hits.len(), &human(sum)])
    } else {
        crate::i18n::tf("Sucht in {} und allen Unterordnern", &[&search.root.display()])
    };
    ui.label(egui::RichText::new(status).size(12.5).color(DIM));

    egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 48.0, search.hits.len(), |ui, range| {
        for hit in &search.hits[range] {
            let is_selected = selected.contains(&hit.path);
            let response = hit_row(ui, hit, is_selected);
            let hovered = ui.rect_contains_pointer(response.rect);
            if trash_button(ui, &response, hovered) {
                actions.push(Action::Trash(if is_selected {
                    selected.iter().cloned().collect()
                } else {
                    vec![hit.path.clone()]
                }));
            } else if response.clicked() && ctrl_held(ui) {
                actions.push(Action::Select(hit.path.clone()));
            } else if hit.is_dir && response.clicked() {
                actions.push(Action::Navigate(hit.path.clone()));
            } else if !hit.is_dir && response.double_clicked() {
                actions.push(Action::Reveal(hit.path.clone()));
            }
            response.context_menu(|ui| row_menu(ui, &hit.path, hit.is_dir, actions));
        }
    });
}

fn hit_row(ui: &mut egui::Ui, hit: &Hit, selected: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width() - 12.0, 48.0), egui::Sense::click());
    let painter = ui.painter();
    let hovered = response.hovered() || response.context_menu_opened();
    painter.rect_filled(rect, 3.0, if hovered { ROW_HOVER } else { ROW });
    if selected {
        painter.rect_stroke(rect, 3.0, egui::Stroke::new(1.5, ACCENT), egui::StrokeKind::Inside);
    }
    let y = rect.center().y;
    let icon = egui::pos2(rect.left() + 29.0, y);
    if hit.is_dir {
        paint_folder_icon(painter, icon);
    } else {
        paint_file_icon(painter, icon, &hit.path);
    }
    let right = rect.right() - 48.0;
    painter.text(
        egui::pos2(right, y),
        egui::Align2::RIGHT_CENTER,
        human(hit.bytes),
        egui::FontId::proportional(14.0),
        TEXT,
    );
    let clip = egui::Rect::from_x_y_ranges(rect.left()..=right - 95.0, rect.y_range());
    let clipped = painter.with_clip_rect(clip.intersect(ui.clip_rect()));
    clipped.text(
        egui::pos2(rect.left() + 56.0, y - 9.0),
        egui::Align2::LEFT_CENTER,
        hit.path.file_name().unwrap_or_default().to_string_lossy(),
        egui::FontId::proportional(14.5),
        TEXT,
    );
    clipped.text(
        egui::pos2(rect.left() + 56.0, y + 10.0),
        egui::Align2::LEFT_CENTER,
        hit.path.parent().map(|p| p.display().to_string()).unwrap_or_default(),
        egui::FontId::proportional(11.5),
        DIM,
    );
    response.on_hover_text(hit.path.display().to_string())
}

// ---------------------------------------------------------------------------
// Cleanup suggestions
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Temp,
    Browser,
    Downloads,
    Rust,
    Node,
}

const KINDS: [(Kind, &str, &str); 5] = [
    (Kind::Temp, "Temporäre Dateien", "Seit über 7 Tagen nicht geändert. In der Regel unbedenklich."),
    (Kind::Browser, "Browser-Cache", "Wird neu aufgebaut. Browser vorher schließen, sonst sind Dateien gesperrt."),
    (Kind::Downloads, "Alte Downloads", "Seit über 90 Tagen nicht geändert. Das können wichtige Dateien sein, erst ansehen."),
    (Kind::Rust, "Rust target/", "Build-Ordner. Kommt beim nächsten Build wieder, aber auch fertige .exe darin sind dann weg."),
    (Kind::Node, "node_modules/", "Kommt mit npm install wieder."),
];

struct Item {
    kind: Kind,
    path: PathBuf,
    bytes: u64,
}

enum CleanMsg {
    Item(Item),
    Done,
}

#[derive(Default)]
pub struct Cleaner {
    items: Vec<Item>,
    checked: HashSet<PathBuf>,
    rx: Option<Receiver<CleanMsg>>,
    cancel: Arc<AtomicBool>,
    analysed: bool,
}

impl Cleaner {
    pub fn running(&self) -> bool {
        self.rx.is_some()
    }

    pub fn drop_missing(&mut self) {
        self.items.retain(|i| fs::symlink_metadata(&i.path).is_ok());
        let items = &self.items;
        self.checked.retain(|p| items.iter().any(|i| &i.path == p));
    }

    fn start(&mut self, project_root: PathBuf) {
        self.cancel = Arc::new(AtomicBool::new(false));
        self.items.clear();
        self.checked.clear();
        self.analysed = true;
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let cancel = self.cancel.clone();
        thread::spawn(move || {
            let send = |item: Item| {
                if item.bytes > 0 && !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(CleanMsg::Item(item));
                }
            };
            let dir = |var: &str| env::var_os(var).map(PathBuf::from);
            let week = Duration::from_secs(7 * 86_400);
            if let Some(temp) = dir("TEMP") {
                old_entries(&temp, week, Kind::Temp, &cancel, &send);
            }
            if let Some(win) = dir("WINDIR") {
                old_entries(&win.join("Temp"), week, Kind::Temp, &cancel, &send);
            }
            if let Some(local) = dir("LOCALAPPDATA") {
                for path in browser_caches(&local) {
                    let bytes = dir_size(&path, &cancel).bytes;
                    send(Item { kind: Kind::Browser, path, bytes });
                }
            }
            if let Some(user) = dir("USERPROFILE") {
                old_entries(&user.join("Downloads"), week * 13, Kind::Downloads, &cancel, &send);
            }
            if !project_root.as_os_str().is_empty() {
                build_folders(&project_root, &cancel, &send);
            }
            let _ = tx.send(CleanMsg::Done);
        });
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut done = false;
        let before = self.items.len();
        while let Ok(msg) = rx.try_recv() {
            match msg {
                CleanMsg::Item(item) => self.items.push(item),
                CleanMsg::Done => done = true,
            }
        }
        if self.items.len() != before {
            self.items.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        }
        if done {
            self.rx = None;
        }
    }
}

fn subdirs(path: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(path) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.metadata().is_ok_and(|m| m.is_dir() && !is_link(&m)))
        .map(|e| e.path())
        .collect()
}

fn browser_caches(local: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for browser in [
        r"Google\Chrome",
        r"Microsoft\Edge",
        r"BraveSoftware\Brave-Browser",
        r"BraveSoftware\Brave-Browser-Nightly",
    ] {
        for profile in subdirs(&local.join(browser).join("User Data")) {
            for name in ["Cache", "Code Cache", "GPUCache"] {
                let path = profile.join(name);
                if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !is_link(&m)) {
                    out.push(path);
                }
            }
        }
    }
    for profile in subdirs(&local.join(r"Mozilla\Firefox\Profiles")) {
        let path = profile.join("cache2");
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !is_link(&m)) {
            out.push(path);
        }
    }
    out
}

/// Direct children of `dir` in which nothing has changed for at least `age`.
fn old_entries(dir: &Path, age: Duration, kind: Kind, cancel: &AtomicBool, send: &impl Fn(Item)) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if is_link(&meta) || entry.file_name().eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let path = entry.path();
        let (bytes, newest) = if meta.is_dir() {
            let size = dir_size(&path, cancel);
            // If parts could not be read, their age is unknown.
            if size.errors > 0 {
                continue;
            }
            (size.bytes, size.newest.max(meta.modified().ok()))
        } else {
            (meta.len(), meta.modified().ok())
        };
        let old = newest.is_some_and(|t| now.duration_since(t).is_ok_and(|d| d >= age));
        if old {
            send(Item { kind, path, bytes });
        }
    }
}

/// `target` next to a Cargo.toml and `node_modules` next to a package.json.
fn build_folders(root: &Path, cancel: &AtomicBool, send: &impl Fn(Item)) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for path in subdirs(&dir) {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let kind = match path.file_name().and_then(|n| n.to_str()) {
                Some("target") if dir.join("Cargo.toml").is_file() => Some(Kind::Rust),
                Some("node_modules") if dir.join("package.json").is_file() => Some(Kind::Node),
                _ => None,
            };
            match kind {
                Some(kind) => {
                    let bytes = dir_size(&path, cancel).bytes;
                    send(Item { kind, path, bytes });
                }
                None => stack.push(path),
            }
        }
    }
}

pub(super) fn clean_tab(
    ui: &mut egui::Ui,
    cleaner: &mut Cleaner,
    current: &Path,
    actions: &mut Vec<Action>,
) {
    ui.horizontal(|ui| {
        if cleaner.running() {
            if ui.button(crate::i18n::t("Abbrechen")).clicked() {
                cleaner.cancel.store(true, Ordering::Relaxed);
            }
            ui.spinner();
            ui.label(crate::i18n::t("Analysiere ..."));
        } else if ui.button(crate::i18n::t("Analysieren")).clicked() {
            cleaner.start(current.to_path_buf());
        }
        let total: u64 = cleaner.items.iter().map(|i| i.bytes).sum();
        if total > 0 {
            ui.label(crate::i18n::tf("{} gefunden", &[&human(total)]));
        }
        let chosen: u64 = cleaner
            .items
            .iter()
            .filter(|i| cleaner.checked.contains(&i.path))
            .map(|i| i.bytes)
            .sum();
        if !cleaner.checked.is_empty() && !cleaner.running() {
            let label = crate::i18n::tf("{} in den Papierkorb", &[&human(chosen)]);
            if ui.button(egui::RichText::new(label).color(RED)).clicked() {
                actions.push(Action::Trash(cleaner.checked.iter().cloned().collect()));
            }
        }
    });
    let hint = if current.as_os_str().is_empty() {
        crate::i18n::t("Prüft Temp, Browser-Cache und Downloads. Für target/ und node_modules erst einen Ordner öffnen.").to_string()
    } else {
        crate::i18n::tf("Prüft Temp, Browser-Cache, Downloads und sucht target/ und node_modules in {}", &[&current.display()])
    };
    ui.label(egui::RichText::new(hint).size(12.5).color(DIM));
    if cleaner.analysed && !cleaner.running() && cleaner.items.is_empty() {
        ui.add_space(8.0);
        ui.label(crate::i18n::t("Nichts zum Aufräumen gefunden."));
    }

    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        // Checkboxes would otherwise have the same color as the cards they sit on.
        ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::new(1.0, DIM);
        for (kind, title, description) in KINDS {
            let items: Vec<&Item> = cleaner.items.iter().filter(|i| i.kind == kind).collect();
            if items.is_empty() {
                continue;
            }
            let sum: u64 = items.iter().map(|i| i.bytes).sum();
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(ROW)
                .corner_radius(3)
                .inner_margin(10)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 14.0);
                    ui.horizontal(|ui| {
                        let mut all = items.iter().all(|i| cleaner.checked.contains(&i.path));
                        let label = format!("{}   {}   ({})", crate::i18n::t(title), human(sum), items.len());
                        if ui.checkbox(&mut all, egui::RichText::new(label).strong()).changed() {
                            for item in &items {
                                if all {
                                    cleaner.checked.insert(item.path.clone());
                                } else {
                                    cleaner.checked.remove(&item.path);
                                }
                            }
                        }
                    });
                    ui.label(egui::RichText::new(crate::i18n::t(description)).size(12.0).color(DIM));
                    egui::CollapsingHeader::new(crate::i18n::t("Einträge"))
                        .id_salt(title)
                        .show(ui, |ui| {
                            for item in &items {
                                let mut on = cleaner.checked.contains(&item.path);
                                let label = format!("{}   {}", human(item.bytes), item.path.display());
                                let response = ui.checkbox(&mut on, egui::RichText::new(label).size(12.5));
                                if response.changed() {
                                    if on {
                                        cleaner.checked.insert(item.path.clone());
                                    } else {
                                        cleaner.checked.remove(&item.path);
                                    }
                                }
                                response.context_menu(|ui| {
                                    if ui.button(crate::i18n::t("Im Explorer anzeigen")).clicked() {
                                        actions.push(Action::Reveal(item.path.clone()));
                                        ui.close();
                                    }
                                });
                            }
                        });
                });
        }
    });
}

// ---------------------------------------------------------------------------
// Emptying the Recycle Bin
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn query_bin() -> Option<(u64, u64)> {
    #[repr(C)]
    struct Info {
        size_of: u32,
        bytes: i64,
        items: i64,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHQueryRecycleBinW(root: *const u16, info: *mut Info) -> i32;
    }
    let mut info = Info {
        size_of: std::mem::size_of::<Info>() as u32,
        bytes: 0,
        items: 0,
    };
    let code = unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) };
    (code == 0).then_some((info.bytes.max(0) as u64, info.items.max(0) as u64))
}

#[cfg(windows)]
fn empty_bin() -> Result<(), String> {
    #[link(name = "shell32")]
    extern "system" {
        fn SHEmptyRecycleBinW(hwnd: isize, root: *const u16, flags: u32) -> i32;
    }
    // No second dialog from Windows (we ask ourselves), no sound.
    let code = unsafe { SHEmptyRecycleBinW(0, std::ptr::null(), 0x1 | 0x4) };
    if code == 0 {
        Ok(())
    } else {
        Err(crate::i18n::tf("Windows-Fehler 0x{}", &[&format!("{code:X}")]))
    }
}

#[cfg(not(windows))]
fn query_bin() -> Option<(u64, u64)> {
    None
}

#[cfg(not(windows))]
fn empty_bin() -> Result<(), String> {
    Err("nur unter Windows".into())
}

enum BinMsg {
    State(Option<(u64, u64)>),
    Emptied(Result<(), String>),
}

pub struct Bin {
    /// (bytes, items) over all drives.
    state: Option<(u64, u64)>,
    asking: bool,
    emptying: bool,
    checked_at: Instant,
    tx: Sender<BinMsg>,
    rx: Receiver<BinMsg>,
}

impl Bin {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        let bin = Bin {
            state: None,
            asking: false,
            emptying: false,
            checked_at: Instant::now(),
            tx,
            rx,
        };
        bin.refresh();
        bin
    }

    pub fn refresh(&self) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(BinMsg::State(query_bin()));
        });
    }

    pub fn poll(&mut self, notice: &mut String) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                BinMsg::State(state) => self.state = state,
                BinMsg::Emptied(result) => {
                    self.emptying = false;
                    *notice = match result {
                        Ok(()) => crate::i18n::t("Papierkorb geleert").into(),
                        Err(e) => crate::i18n::tf("Papierkorb nicht geleert: {}", &[&e]),
                    };
                    self.refresh();
                }
            }
        }
        // Things can also land in the bin from outside the app.
        if self.checked_at.elapsed() > Duration::from_secs(5) {
            self.checked_at = Instant::now();
            self.refresh();
        }
    }

    pub fn button(&mut self, ui: &mut egui::Ui) {
        let (bytes, items) = self.state.unwrap_or_default();
        let label = if self.emptying {
            crate::i18n::t("Leere Papierkorb ...").to_string()
        } else if items == 0 {
            crate::i18n::t("Papierkorb ist leer").to_string()
        } else {
            crate::i18n::tf("Papierkorb leeren ({})", &[&human(bytes)])
        };
        if ui
            .add_enabled(items > 0 && !self.emptying, egui::Button::new(label))
            .clicked()
        {
            self.asking = true;
        }
    }

    /// Confirmation dialog. Deliberately has no Enter shortcut: this cannot be undone.
    pub fn dialog(&mut self, ctx: &egui::Context) {
        if !self.asking {
            return;
        }
        let (bytes, items) = self.state.unwrap_or_default();
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut go = false;
        egui::Window::new(crate::i18n::t("Papierkorb leeren?"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(crate::i18n::tf("{} Einträge, {}, auf allen Laufwerken.", &[&count(items), &human(bytes)]));
                ui.colored_label(RED, crate::i18n::t("Das ist endgültig und kann nicht rückgängig gemacht werden."));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(egui::RichText::new(crate::i18n::t("Endgültig leeren")).color(RED)).clicked() {
                        go = true;
                    }
                    if ui.button(crate::i18n::t("Abbrechen (Esc)")).clicked() {
                        close = true;
                    }
                });
            });
        if close {
            self.asking = false;
        } else if go {
            self.asking = false;
            self.emptying = true;
            let tx = self.tx.clone();
            thread::spawn(move || {
                let _ = tx.send(BinMsg::Emptied(empty_bin()));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, [0u8; 100]).unwrap();
    }

    fn root(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(name);
        let _ = fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn finds_files_and_folders_by_name() {
        let root = root("test-tmp-search");
        write(&root.join("a").join("Mein BACKUP.zip"));
        write(&root.join("backup alt").join("inside backup.txt"));
        write(&root.join("other.txt"));
        let mut hits = Vec::new();
        search_tree(&root, "backup", &AtomicBool::new(false), |h| {
            hits.push((h.path.file_name().unwrap().to_string_lossy().into_owned(), h.is_dir));
            true
        });
        hits.sort();
        assert_eq!(hits, [("Mein BACKUP.zip".to_string(), false), ("backup alt".to_string(), true)]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_folders_need_their_manifest() {
        let root = root("test-tmp-build");
        write(&root.join("rs").join("Cargo.toml"));
        write(&root.join("rs").join("target").join("x.bin"));
        write(&root.join("js").join("package.json"));
        write(&root.join("js").join("node_modules").join("x.js"));
        write(&root.join("photos").join("target").join("keep.png"));
        let found = std::cell::RefCell::new(Vec::new());
        build_folders(&root, &AtomicBool::new(false), &|i: Item| found.borrow_mut().push(i.path));
        let mut found = found.into_inner();
        found.sort();
        assert_eq!(found, [root.join("js").join("node_modules"), root.join("rs").join("target")]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fresh_files_are_not_suggested() {
        let root = root("test-tmp-age");
        write(&root.join("new.tmp"));
        write(&root.join("old.tmp"));
        fs::File::options()
            .write(true)
            .open(root.join("old.tmp"))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(30 * 86_400))
            .unwrap();
        let found = std::cell::RefCell::new(Vec::new());
        old_entries(&root, Duration::from_secs(7 * 86_400), Kind::Temp, &AtomicBool::new(false), &|i: Item| {
            found.borrow_mut().push(i.path)
        });
        assert_eq!(found.into_inner(), [root.join("old.tmp")]);
        let _ = fs::remove_dir_all(&root);
    }
}
