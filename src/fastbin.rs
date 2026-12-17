//! Delete methods: permanent, fast Recycle Bin, Windows Recycle Bin.
//!
//! Fast Recycle Bin: The bin is a hidden folder on each drive, so an item can
//! be put there with one rename, however many files it contains. The shell
//! instead walks through every file first.
//!
//! An item in the bin is a pair: `$R<id>` is the item itself and `$I<id>` holds
//! its original path, size and deletion time.

use super::*;

/// How items are deleted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Direct,
    Fast,
    Windows,
}

impl Method {
    pub const ALL: [Method; 3] = [Method::Direct, Method::Fast, Method::Windows];

    pub fn code(self) -> &'static str {
        match self {
            Method::Direct => "direct",
            Method::Fast => "fast",
            Method::Windows => "windows",
        }
    }

    pub fn from_code(code: Option<&str>) -> Self {
        match code {
            Some("fast") => Method::Fast,
            Some("windows") => Method::Windows,
            _ => Method::Direct,
        }
    }

    pub fn saved() -> Self {
        Self::from_code(i18n::setting("delete").as_deref())
    }

    pub fn name(self) -> &'static str {
        match self {
            Method::Direct => i18n::t("Direkt"),
            Method::Fast => i18n::t("Papierkorb (schnell)"),
            Method::Windows => i18n::t("Papierkorb"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Method::Direct => i18n::t("Löscht sofort und endgültig, ohne Papierkorb. Kann nicht rückgängig gemacht werden."),
            Method::Fast => i18n::t("Verschiebt Ordner in einem Schritt, ohne vorher alle Dateien zu zählen. Ignoriert das Größenlimit des Papierkorbs. Wo das nicht geht, übernimmt Windows."),
            Method::Windows => i18n::t("Wie im Explorer. Windows geht zuerst alle Dateien durch, bei vielen Dateien dauert das."),
        }
    }
}

/// Moves `paths` to the Recycle Bin. Items the fast way cannot handle are
/// handed to the shell, which also shows its usual warnings and errors.
pub fn delete(paths: &[PathBuf], method: Method) -> Result<(), String> {
    match method {
        Method::Direct => return delete_permanently(paths),
        Method::Windows => return recycle(paths),
        Method::Fast => {}
    }
    let mut rest = Vec::new();
    let mut folders = Vec::new();
    for path in paths {
        // A selected child goes along with its selected parent.
        if paths.iter().any(|other| other != path && path.starts_with(other)) {
            continue;
        }
        match move_one(path) {
            Some(folder) => folders.extend(folder),
            None => rest.push(path.clone()),
        }
    }
    if !folders.is_empty() {
        // Only the size shown in the bin needs a walk, so nobody waits for it.
        thread::spawn(move || {
            for (info, item) in folders {
                store_size(&info, &item);
            }
        });
    }
    recycle(&rest)
}

/// There is no shell in between that could warn, so the worst targets are refused.
fn may_delete(path: &Path) -> bool {
    use std::path::Component;
    if !path.is_absolute() || path.parent().is_none() || path.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let target = lower(path);
    !["SystemRoot", "USERPROFILE", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"]
        .iter()
        .filter_map(env::var_os)
        .any(|protected| lower(Path::new(&protected)).starts_with(&target))
}

/// Deletes without the Recycle Bin, several subtrees at a time. Links and
/// junctions are removed themselves, their targets are never touched.
fn delete_permanently(paths: &[PathBuf]) -> Result<(), String> {
    if let Some(path) = paths.iter().find(|p| !may_delete(p)) {
        return Err(i18n::tf("Pfad nicht erlaubt: {}", &[&path.display()]));
    }
    // Split two levels deep, so one big folder still keeps all threads busy.
    let mut units = paths.to_vec();
    for _ in 0..2 {
        units = units
            .into_iter()
            .flat_map(|unit| {
                let is_real_dir = fs::symlink_metadata(&unit).is_ok_and(|m| m.is_dir());
                let children: Vec<PathBuf> = match fs::read_dir(&unit) {
                    Ok(entries) if is_real_dir => entries.flatten().map(|e| e.path()).collect(),
                    _ => Vec::new(),
                };
                if children.is_empty() { vec![unit] } else { children }
            })
            .collect();
    }
    let next = AtomicUsize::new(0);
    let threads = thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(unit) = units.get(next.fetch_add(1, Ordering::Relaxed)) {
                    // Failures show up in the final pass below.
                    let _ = remove(unit);
                }
            });
        }
    });
    // Removes the now empty upper levels and retries whatever failed.
    let mut error = None;
    for path in paths {
        if let Err(e) = remove(path) {
            error.get_or_insert(e.to_string());
        }
    }
    error.map_or(Ok(()), Err)
}

fn remove(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else if meta.is_symlink() {
        // Junctions and directory links need remove_dir.
        fs::remove_file(path).or_else(|_| fs::remove_dir(path))
    } else {
        fs::remove_file(path)
    }
}

fn info_bytes(original: &[u16], size: u64, filetime: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(30 + original.len() * 2);
    out.extend(2u64.to_le_bytes());
    out.extend(size.to_le_bytes());
    out.extend(filetime.to_le_bytes());
    out.extend((original.len() as u32 + 1).to_le_bytes());
    for unit in original.iter().chain([&0]) {
        out.extend(unit.to_le_bytes());
    }
    out
}

fn store_size(info: &Path, item: &Path) {
    use std::io::{Seek, SeekFrom, Write};
    let size = dir_size(item, &AtomicBool::new(false)).bytes;
    // No `create`: if the item was restored or purged meanwhile, do nothing.
    if let Ok(mut file) = fs::OpenOptions::new().write(true).open(info) {
        if file.seek(SeekFrom::Start(8)).is_ok() {
            let _ = file.write_all(&size.to_le_bytes());
        }
    }
}

/// None: not moved, use the shell. Some(Some(..)): a folder was moved and its
/// size still has to be stored.
#[cfg(windows)]
fn move_one(path: &Path) -> Option<Option<(PathBuf, PathBuf)>> {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};

    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else { return None };
    let Prefix::Disk(letter) = prefix.kind() else { return None };
    if parts.next() != Some(Component::RootDir) {
        return None;
    }
    let names: Vec<_> = parts.collect();
    let Some(Component::Normal(first)) = names.first() else { return None };
    if first.eq_ignore_ascii_case("$Recycle.Bin") || !names.iter().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let root = format!("{}:\\", letter as char);
    if !is_fixed_ntfs(&root) {
        return None;
    }
    // Windows creates this folder on the first normal deletion on a drive.
    let bin = Path::new(&root).join("$Recycle.Bin").join(user_sid()?);
    if !bin.is_dir() {
        return None;
    }

    let meta = fs::symlink_metadata(path).ok()?;
    let is_folder = meta.is_dir();
    let size = if meta.is_file() { meta.len() } else { 0 };
    let unix = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?;
    let filetime = (unix.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    let original: Vec<u16> = path.as_os_str().encode_wide().collect();

    for _ in 0..20 {
        let mut name = random_id();
        if let Some(ext) = path.extension() {
            name.push('.');
            name.push_str(ext.to_str()?);
        }
        let info = bin.join(format!("$I{name}"));
        let item = bin.join(format!("$R{name}"));
        if fs::symlink_metadata(&item).is_ok() {
            continue;
        }
        let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(&info) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        };
        let written = file.write_all(&info_bytes(&original, size, filetime));
        drop(file);
        // The info file comes first: a moved item without it could not be restored.
        if written.is_err() || fs::rename(path, &item).is_err() {
            let _ = fs::remove_file(&info);
            return None;
        }
        notify(path, is_folder, &bin);
        return Some(is_folder.then_some((info, item)));
    }
    None
}

#[cfg(not(windows))]
fn move_one(_path: &Path) -> Option<Option<(PathBuf, PathBuf)>> {
    None
}

/// Six characters like the ones Windows uses.
fn random_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut n = std::collections::hash_map::RandomState::new().build_hasher().finish();
    (0..6)
        .map(|_| {
            let c = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"[(n % 36) as usize] as char;
            n /= 36;
            c
        })
        .collect()
}

#[cfg(windows)]
fn is_fixed_ntfs(root: &str) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
    }
    const DRIVE_FIXED: u32 = 3;
    let root: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let mut fs_name = [0u16; 32];
    let null = std::ptr::null_mut();
    unsafe {
        GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED
            && GetVolumeInformationW(root.as_ptr(), std::ptr::null_mut(), 0, null, null, null, fs_name.as_mut_ptr(), 32) != 0
            && fs_name.starts_with(&[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0])
    }
}

#[cfg(windows)]
fn user_sid() -> Option<String> {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
        fn GetTokenInformation(token: isize, class: i32, info: *mut c_void, len: u32, needed: *mut u32) -> i32;
        fn ConvertSidToStringSidW(sid: *const c_void, text: *mut *mut u16) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }
    const TOKEN_QUERY: u32 = 8;
    const TOKEN_USER: i32 = 1;
    unsafe {
        let mut token = 0;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        // TOKEN_USER starts with the pointer to the SID, which lies in the same buffer.
        let mut buffer = [0u64; 32];
        let mut needed = 0;
        let ok = GetTokenInformation(token, TOKEN_USER, buffer.as_mut_ptr().cast(), 256, &mut needed);
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let sid = *buffer.as_ptr().cast::<*const c_void>();
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return None;
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let out = String::from_utf16(std::slice::from_raw_parts(text, len)).ok();
        LocalFree(text.cast());
        out
    }
}

/// Tells Explorer about the change, so open windows update.
#[cfg(windows)]
fn notify(path: &Path, is_folder: bool, bin: &Path) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(event: i32, flags: u32, item1: *const u16, item2: *const u16);
    }
    const SHCNE_DELETE: i32 = 0x4;
    const SHCNE_RMDIR: i32 = 0x10;
    const SHCNE_UPDATEDIR: i32 = 0x1000;
    const SHCNF_PATHW: u32 = 0x5;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let event = if is_folder { SHCNE_RMDIR } else { SHCNE_DELETE };
    unsafe {
        SHChangeNotify(event, SHCNF_PATHW, wide(path).as_ptr(), std::ptr::null());
        SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW, wide(bin).as_ptr(), std::ptr::null());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_file_layout() {
        let path: Vec<u16> = r"L:\ä b".encode_utf16().collect();
        let bytes = info_bytes(&path, 1234, 99);
        assert_eq!(bytes[..8], 2u64.to_le_bytes());
        assert_eq!(bytes[8..16], 1234u64.to_le_bytes());
        assert_eq!(bytes[16..24], 99u64.to_le_bytes());
        assert_eq!(bytes[24..28], 7u32.to_le_bytes());
        assert_eq!(bytes.len(), 28 + 7 * 2);
        assert_eq!(bytes[bytes.len() - 2..], [0, 0]);
    }

    #[test]
    fn default_is_direct() {
        assert_eq!(Method::from_code(None), Method::Direct);
        for method in Method::ALL {
            assert_eq!(Method::from_code(Some(method.code())), method);
        }
    }

    #[cfg(windows)]
    #[test]
    fn deletes_directly_but_not_through_junctions() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("test-tmp-direct");
        let _ = fs::remove_dir_all(&root);
        let (target, outside) = (root.join("delete me"), root.join("outside"));
        fs::create_dir_all(target.join("a").join("b")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "keep").unwrap();
        fs::write(target.join("a").join("b").join("x.txt"), "x").unwrap();
        fs::write(target.join("loose.txt"), "x").unwrap();
        // One junction on each level the splitting looks at.
        for link in [target.join("link"), target.join("a").join("link"), target.join("a").join("b").join("link")] {
            let out = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap();
            assert!(out.status.success(), "mklink failed");
        }
        delete_permanently(&[target.clone()]).unwrap();
        assert!(!target.exists());
        assert_eq!(fs::read_to_string(outside.join("keep.txt")).unwrap(), "keep");

        // A selected junction itself: only the link goes.
        let link = root.join("selected link");
        Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap();
        delete_permanently(&[link.clone()]).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(outside.join("keep.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn protected_paths_are_refused() {
        for path in [r"C:\", r"C:\Windows", r"c:\users", r"C:\Program Files", r"relative\x", r"L:\a\..\b"] {
            assert!(!may_delete(Path::new(path)), "{path}");
        }
        assert!(may_delete(Path::new(r"L:\some folder\x")));
    }

    #[cfg(windows)]
    #[test]
    fn refuses_paths_it_should_not_touch() {
        for path in [r"C:\", r"\\server\share\x", r"C:\$Recycle.Bin\x", r"relative\x"] {
            assert!(move_one(Path::new(path)).is_none(), "{path}");
        }
    }
}
