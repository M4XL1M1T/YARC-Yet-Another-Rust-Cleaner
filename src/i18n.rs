//! UI languages. The German text is the key; `TABLE` holds the other languages.

use super::*;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const LANGUAGES: [(&str, &str); 6] = [
    ("de", "Deutsch"),
    ("en", "English"),
    ("fr", "Français"),
    ("es", "Español"),
    ("tr", "Türkçe"),
    ("ru", "Русский"),
];
const GERMAN: usize = 0;
const ENGLISH: usize = 1;

static LANG: AtomicUsize = AtomicUsize::new(GERMAN);
/// True while the language follows Windows.
static AUTO: AtomicBool = AtomicBool::new(true);

pub fn lang() -> usize {
    LANG.load(Ordering::Relaxed)
}

pub fn is_auto() -> bool {
    AUTO.load(Ordering::Relaxed)
}

pub fn t(key: &'static str) -> &'static str {
    let lang = lang();
    if lang == GERMAN {
        return key;
    }
    static MAP: OnceLock<HashMap<&'static str, [&'static str; 5]>> = OnceLock::new();
    let map = MAP.get_or_init(|| TABLE.iter().copied().collect());
    map.get(key).map_or(key, |all| all[lang - 1])
}

/// Translates `key` and fills its `{}` placeholders in order.
pub fn tf(key: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    let mut parts = t(key).split("{}");
    let mut out = parts.next().unwrap_or_default().to_string();
    for (i, part) in parts.enumerate() {
        if let Some(arg) = args.get(i) {
            out.push_str(&arg.to_string());
        }
        out.push_str(part);
    }
    out
}

pub fn decimal(number: String) -> String {
    if lang() == ENGLISH { number } else { number.replace('.', ",") }
}

pub fn thousands() -> char {
    match LANGUAGES[lang()].0 {
        "en" => ',',
        "fr" | "ru" => '\u{a0}',
        _ => '.',
    }
}

pub fn units() -> [&'static str; 5] {
    match LANGUAGES[lang()].0 {
        "fr" => ["o", "Ko", "Mo", "Go", "To"],
        "ru" => ["Б", "КБ", "МБ", "ГБ", "ТБ"],
        _ => ["B", "KB", "MB", "GB", "TB"],
    }
}

pub fn date(day: i64, month: i64, year: i64) -> String {
    match LANGUAGES[lang()].0 {
        "en" => format!("{year}-{month:02}-{day:02}"),
        "fr" | "es" => format!("{day:02}/{month:02}/{year}"),
        _ => format!("{day:02}.{month:02}.{year}"),
    }
}

#[cfg(windows)]
fn system_language() -> usize {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // The low 10 bits are the primary language, without the region.
    match unsafe { GetUserDefaultUILanguage() } & 0x3ff {
        0x07 => 0,
        0x0c => 2,
        0x0a => 3,
        0x1f => 4,
        0x19 => 5,
        _ => ENGLISH,
    }
}

#[cfg(not(windows))]
fn system_language() -> usize {
    ENGLISH
}

/// Saved next to the .exe, so the app stays portable.
fn config_file() -> Option<PathBuf> {
    Some(env::current_exe().ok()?.with_file_name("yarc.ini"))
}

fn apply(code: &str) {
    match LANGUAGES.iter().position(|l| l.0 == code) {
        Some(i) => {
            AUTO.store(false, Ordering::Relaxed);
            LANG.store(i, Ordering::Relaxed);
        }
        None => {
            AUTO.store(true, Ordering::Relaxed);
            LANG.store(system_language(), Ordering::Relaxed);
        }
    }
}

/// A value from yarc.ini.
pub fn setting(key: &str) -> Option<String> {
    let text = fs::read_to_string(config_file()?).ok()?;
    text.lines().find_map(|l| {
        let (k, value) = l.split_once('=')?;
        (k.trim() == key).then(|| value.trim().to_string())
    })
}

/// Changes one value in yarc.ini and keeps the others.
pub fn save_setting(key: &str, value: &str) -> std::io::Result<()> {
    let Some(file) = config_file() else { return Ok(()) };
    let old = fs::read_to_string(&file).unwrap_or_default();
    let mut text: String = old
        .lines()
        .filter(|l| l.split_once('=').map_or(true, |(k, _)| k.trim() != key))
        .map(|l| format!("{l}\n"))
        .collect();
    text.push_str(&format!("{key}={value}\n"));
    fs::write(file, text)
}

pub fn load() {
    apply(setting("language").as_deref().unwrap_or("auto"));
}

/// Switches the language ("auto" or a code from LANGUAGES) and remembers it.
pub fn choose(code: &str) -> std::io::Result<()> {
    apply(code);
    save_setting("language", code)
}

pub const TABLE: &[(&str, [&str; 5])] = &[
    ("Löschen?", ["Delete?", "Supprimer ?", "¿Borrar?", "Silinsin mi?", "Удалить?"]),
    ("Löschen (Enter)", ["Delete (Enter)", "Supprimer (Entrée)", "Borrar (Intro)", "Sil (Enter)", "Удалить (Enter)"]),
    ("Direkt", ["Direct", "Direct", "Directo", "Doğrudan", "Сразу"]),
    ("Papierkorb (schnell)", ["Recycle Bin (fast)", "Corbeille (rapide)", "Papelera (rápida)", "Geri dönüşüm (hızlı)", "Корзина (быстро)"]),
    ("Papierkorb", ["Recycle Bin", "Corbeille", "Papelera", "Geri dönüşüm", "Корзина"]),
    ("Löscht sofort und endgültig, ohne Papierkorb. Kann nicht rückgängig gemacht werden.", ["Deletes right away and permanently, without the Recycle Bin. Cannot be undone.", "Supprime immédiatement et définitivement, sans corbeille. Irréversible.", "Borra al momento y para siempre, sin papelera. No se puede deshacer.", "Geri dönüşüm kutusu olmadan hemen ve kalıcı olarak siler. Geri alınamaz.", "Удаляет сразу и навсегда, без корзины. Отменить нельзя."]),
    ("Löschen (Entf)", ["Delete (Del)", "Supprimer (Suppr)", "Borrar (Supr)", "Sil (Del)", "Удалить (Del)"]),
    ("Löschen ...", ["Delete ...", "Supprimer ...", "Borrar ...", "Sil ...", "Удалить ..."]),
    ("{} löschen", ["Delete {}", "Supprimer {}", "Borrar {}", "{} sil", "Удалить {}"]),
    ("Lösche ...", ["Deleting ...", "Suppression ...", "Borrando ...", "Siliniyor ...", "Удаление ..."]),
    ("Endgültig gelöscht: {}", ["Permanently deleted: {}", "Supprimé définitivement : {}", "Eliminado permanentemente: {}", "Kalıcı olarak silindi: {}", "Удалено навсегда: {}"]),
    ("Löschmethode", ["Delete method", "Méthode de suppression", "Método de borrado", "Silme yöntemi", "Способ удаления"]),
    ("Vorauswahl beim Löschen. Du kannst sie bei jedem Löschen noch ändern.", ["Preselected when deleting. You can still change it each time.", "Présélectionnée lors de la suppression. Modifiable à chaque fois.", "Preseleccionado al borrar. Puedes cambiarlo cada vez.", "Silerken önceden seçili gelir. Her seferinde değiştirebilirsin.", "Выбран заранее при удалении. Можно менять каждый раз."]),
    ("Verschiebt Ordner in einem Schritt, ohne vorher alle Dateien zu zählen. Ignoriert das Größenlimit des Papierkorbs. Wo das nicht geht, übernimmt Windows.", ["Moves folders in one step, without counting all files first. Ignores the Recycle Bin size limit. Where that is not possible, Windows takes over.", "Déplace les dossiers en une étape, sans compter les fichiers d'abord. Ignore la limite de taille de la corbeille. Sinon, Windows prend le relais.", "Mueve carpetas en un paso, sin contar antes los archivos. Ignora el límite de tamaño de la papelera. Si no es posible, lo hace Windows.", "Klasörleri önce dosyaları saymadan tek adımda taşır. Kutunun boyut sınırını yok sayar. Mümkün değilse Windows devralır.", "Перемещает папки за один шаг, без подсчёта файлов. Не учитывает лимит размера корзины. Где это невозможно, работает Windows."]),
    ("Wie im Explorer. Windows geht zuerst alle Dateien durch, bei vielen Dateien dauert das.", ["Like in Explorer. Windows goes through all files first, which takes a while with many files.", "Comme dans l'Explorateur. Windows parcourt d'abord tous les fichiers, c'est long s'il y en a beaucoup.", "Como en el Explorador. Windows recorre primero todos los archivos, con muchos tarda.", "Gezgin'deki gibi. Windows önce tüm dosyaları tarar, çok dosyada uzun sürer.", "Как в Проводнике. Windows сначала перебирает все файлы, при большом количестве это долго."]),
    ("Pfad nicht erlaubt: {}", ["Path not allowed: {}", "Chemin non autorisé : {}", "Ruta no permitida: {}", "Yola izin verilmiyor: {}", "Недопустимый путь: {}"]),
    ("Windows-Fehler 0x{} (Datei evtl. in Benutzung)", ["Windows error 0x{} (file may be in use)", "Erreur Windows 0x{} (fichier peut-être utilisé)", "Error de Windows 0x{} (puede que el archivo esté en uso)", "Windows hatası 0x{} (dosya kullanımda olabilir)", "Ошибка Windows 0x{} (файл, возможно, используется)"]),
    ("Windows-Fehler 0x{}", ["Windows error 0x{}", "Erreur Windows 0x{}", "Error de Windows 0x{}", "Windows hatası 0x{}", "Ошибка Windows 0x{}"]),
    ("abgebrochen", ["cancelled", "annulé", "cancelado", "iptal edildi", "отменено"]),
    ("{} Einträge", ["{} items", "{} éléments", "{} elementos", "{} öğe", "объектов: {}"]),
    ("In den Papierkorb verschoben: {}", ["Moved to Recycle Bin: {}", "Déplacé vers la corbeille : {}", "Movido a la papelera: {}", "Geri dönüşüm kutusuna taşındı: {}", "Перемещено в корзину: {}"]),
    ("Nicht (vollständig) gelöscht, {}: {}", ["Not (fully) deleted, {}: {}", "Pas (entièrement) supprimé, {} : {}", "No eliminado (por completo), {}: {}", "(Tamamen) silinemedi, {}: {}", "Удалено не (полностью), {}: {}"]),
    ("Lese Ordner ...", ["Reading folder ...", "Lecture du dossier ...", "Leyendo carpeta ...", "Klasör okunuyor ...", "Чтение папки ..."]),
    ("Fehler: {}", ["Error: {}", "Erreur : {}", "Error: {}", "Hata: {}", "Ошибка: {}"]),
    ("Fertig in {} s", ["Done in {} s", "Terminé en {} s", "Listo en {} s", "{} sn içinde bitti", "Готово за {} с"]),
    ("Turbo-Scan aktiv. \"Neu scannen\" schaltet zurück auf den normalen Scan.", ["Turbo scan active. \"Rescan\" switches back to the normal scan.", "Analyse turbo active. « Réanalyser » revient à l'analyse normale.", "Escaneo turbo activo. \"Volver a escanear\" vuelve al escaneo normal.", "Turbo tarama etkin. \"Yeniden tara\" normal taramaya döner.", "Турбосканирование включено. «Сканировать заново» вернёт обычное."]),
    ("Laufwerke", ["Drives", "Lecteurs", "Unidades", "Sürücüler", "Диски"]),
    ("Zurück", ["Back", "Retour", "Atrás", "Geri", "Назад"]),
    ("Vor", ["Forward", "Suivant", "Adelante", "İleri", "Вперёд"]),
    ("Hoch", ["Up", "Dossier parent", "Subir", "Yukarı", "Вверх"]),
    ("Neu scannen", ["Rescan", "Réanalyser", "Volver a escanear", "Yeniden tara", "Сканировать заново"]),
    ("Pfad eingeben", ["Enter path", "Saisir un chemin", "Escribir ruta", "Yol gir", "Ввести путь"]),
    ("In den Papierkorb (Entf)", ["To Recycle Bin (Del)", "Vers la corbeille (Suppr)", "A la papelera (Supr)", "Geri dönüşüme (Del)", "В корзину (Del)"]),
    ("Ordner", ["Folders", "Dossiers", "Carpetas", "Klasörler", "Папки"]),
    ("Anteil", ["Share", "Part", "Parte", "Pay", "Доля"]),
    ("Größe", ["Size", "Taille", "Tamaño", "Boyut", "Размер"]),
    ("Dateien", ["Files", "Fichiers", "Archivos", "Dosyalar", "Файлы"]),
    ("Geändert", ["Modified", "Modifié", "Modificado", "Değiştirilme", "Изменён"]),
    ("{}\nDoppelklick: im Explorer anzeigen", ["{}\nDouble-click: show in Explorer", "{}\nDouble-clic : afficher dans l'Explorateur", "{}\nDoble clic: mostrar en el Explorador", "{}\nÇift tıkla: Gezgin'de göster", "{}\nДвойной щелчок: показать в Проводнике"]),
    ("Öffnen", ["Open", "Ouvrir", "Abrir", "Aç", "Открыть"]),
    ("Im Explorer anzeigen", ["Show in Explorer", "Afficher dans l'Explorateur", "Mostrar en el Explorador", "Gezgin'de göster", "Показать в Проводнике"]),
    ("Pfad kopieren", ["Copy path", "Copier le chemin", "Copiar ruta", "Yolu kopyala", "Копировать путь"]),
    ("In den Papierkorb verschieben ...", ["Move to Recycle Bin ...", "Déplacer vers la corbeille ...", "Mover a la papelera ...", "Geri dönüşüm kutusuna taşı ...", "Переместить в корзину ..."]),
    ("Dieser PC", ["This PC", "Ce PC", "Este equipo", "Bu bilgisayar", "Этот компьютер"]),
    ("{} von {} belegt, {} frei", ["{} of {} used, {} free", "{} sur {} utilisés, {} libres", "{} de {} usados, {} libres", "{} / {} dolu, {} boş", "Занято {} из {}, свободно {}"]),
    ("Nicht verfügbar", ["Not available", "Non disponible", "No disponible", "Kullanılamıyor", "Недоступно"]),
    ("Dateien direkt hier", ["Files directly here", "Fichiers directement ici", "Archivos aquí", "Doğrudan buradaki dosyalar", "Файлы прямо здесь"]),
    ("Noch nichts anzuzeigen.", ["Nothing to show yet.", "Rien à afficher pour l'instant.", "Nada que mostrar todavía.", "Henüz gösterilecek bir şey yok.", "Пока нечего показать."]),
    ("Kein Ordner: {}", ["Not a folder: {}", "Pas un dossier : {}", "No es una carpeta: {}", "Klasör değil: {}", "Не папка: {}"]),
    ("Als Admin neu starten", ["Restart as admin", "Relancer en admin", "Reiniciar como admin", "Yönetici olarak başlat", "Перезапуск от админа"]),
    ("{} ausgewählt", ["{} selected", "{} sélectionnés", "{} seleccionados", "{} seçildi", "Выбрано: {}"]),
    ("Auswahl aufheben", ["Clear selection", "Désélectionner", "Quitar selección", "Seçimi kaldır", "Снять выделение"]),
    ("Laufwerk anklicken zum Scannen", ["Click a drive to scan it", "Cliquez sur un lecteur pour l'analyser", "Haz clic en una unidad para escanearla", "Taramak için bir sürücüye tıkla", "Нажмите на диск для сканирования"]),
    ("Gesamt: {}   |   Dateien direkt in diesem Ordner: {} ({})   |   {}", ["Total: {}   |   Files directly in this folder: {} ({})   |   {}", "Total : {}   |   Fichiers directement dans ce dossier : {} ({})   |   {}", "Total: {}   |   Archivos directamente en esta carpeta: {} ({})   |   {}", "Toplam: {}   |   Doğrudan bu klasördeki dosyalar: {} ({})   |   {}", "Всего: {}   |   Файлы прямо в этой папке: {} ({})   |   {}"]),
    ("{} von {} Ordnern   |   {} Dateien   |   {} s", ["{} of {} folders   |   {} files   |   {} s", "{} dossiers sur {}   |   {} fichiers   |   {} s", "{} de {} carpetas   |   {} archivos   |   {} s", "{} / {} klasör   |   {} dosya   |   {} sn", "Папки: {} из {}   |   Файлы: {}   |   {} с"]),
    ("Abbrechen", ["Cancel", "Annuler", "Cancelar", "İptal", "Отмена"]),
    ("Lese MFT ... {} %", ["Reading MFT ... {} %", "Lecture de la MFT ... {} %", "Leyendo MFT ... {} %", "MFT okunuyor ... %{}", "Чтение MFT ... {} %"]),
    ("Liest das ganze Laufwerk über die MFT, so wie WizTree. Nur NTFS, braucht Adminrechte.", ["Reads the whole drive via the MFT, like WizTree. NTFS only, needs admin rights.", "Lit tout le lecteur via la MFT, comme WizTree. NTFS uniquement, droits admin requis.", "Lee toda la unidad a través de la MFT, como WizTree. Solo NTFS, requiere admin.", "Tüm sürücüyü WizTree gibi MFT üzerinden okur. Yalnızca NTFS, yönetici hakkı gerekir.", "Читает весь диск через MFT, как WizTree. Только NTFS, нужны права администратора."]),
    ("Turbo-Scan", ["Turbo scan", "Analyse turbo", "Escaneo turbo", "Turbo tarama", "Турбоскан"]),
    ("Turbo", ["Turbo", "Turbo", "Turbo", "Turbo", "Турбо"]),
    ("{} Einträge konnten nicht gelesen werden (z. B. Zugriff verweigert). Größen können zu klein sein. Klicken für Details.", ["{} items could not be read (e.g. access denied). Sizes may be too small. Click for details.", "{} éléments n'ont pas pu être lus (p. ex. accès refusé). Les tailles peuvent être sous-estimées. Cliquez pour les détails.", "No se pudieron leer {} elementos (p. ej. acceso denegado). Los tamaños pueden ser menores. Clic para detalles.", "{} öğe okunamadı (ör. erişim engellendi). Boyutlar eksik olabilir. Ayrıntılar için tıkla.", "Не удалось прочитать объектов: {} (например, нет доступа). Размеры могут быть занижены. Нажмите для подробностей."]),
    ("Aufräumen", ["Clean up", "Nettoyer", "Limpiar", "Temizlik", "Очистка"]),
    ("Einstellungen", ["Settings", "Paramètres", "Ajustes", "Ayarlar", "Настройки"]),
    ("Größte Dateien", ["Largest files", "Plus gros fichiers", "Archivos más grandes", "En büyük dosyalar", "Самые большие файлы"]),
    ("Treemap", ["Treemap", "Treemap", "Treemap", "Ağaç haritası", "Карта"]),
    ("Suche", ["Search", "Recherche", "Buscar", "Arama", "Поиск"]),
    ("Strg+Klick: mehrere auswählen", ["Ctrl+click: select several", "Ctrl+clic : sélection multiple", "Ctrl+clic: seleccionar varios", "Ctrl+tık: çoklu seçim", "Ctrl+щелчок: выбрать несколько"]),
    ("Keine Dateien gefunden.", ["No files found.", "Aucun fichier trouvé.", "No se encontraron archivos.", "Dosya bulunamadı.", "Файлы не найдены."]),
    ("... und {} weitere", ["... and {} more", "... et {} autres", "... y {} más", "... ve {} tane daha", "... и ещё {}"]),
    ("Der Platz wird erst frei, wenn der Papierkorb geleert wird.", ["Space is only freed once the Recycle Bin is emptied.", "L'espace n'est libéré qu'une fois la corbeille vidée.", "El espacio solo se libera al vaciar la papelera.", "Alan ancak geri dönüşüm kutusu boşaltılınca açılır.", "Место освободится только после очистки корзины."]),
    ("Abbrechen (Esc)", ["Cancel (Esc)", "Annuler (Échap)", "Cancelar (Esc)", "İptal (Esc)", "Отмена (Esc)"]),
    ("Verschiebe in den Papierkorb ...", ["Moving to Recycle Bin ...", "Déplacement vers la corbeille ...", "Moviendo a la papelera ...", "Geri dönüşüm kutusuna taşınıyor ...", "Перемещение в корзину ..."]),
    ("Nicht lesbar", ["Not readable", "Illisibles", "No legibles", "Okunamayanlar", "Не прочитано"]),
    ("Liste kopieren", ["Copy list", "Copier la liste", "Copiar lista", "Listeyi kopyala", "Копировать список"]),
    ("{} von {} Pfaden:", ["{} of {} paths:", "{} chemins sur {} :", "{} de {} rutas:", "{} / {} yol:", "Пути: {} из {}"]),
    ("Abgebrochen, Größen unvollständig", ["Cancelled, sizes incomplete", "Annulé, tailles incomplètes", "Cancelado, tamaños incompletos", "İptal edildi, boyutlar eksik", "Отменено, размеры неполные"]),
    ("Nicht als Administrator gestartet", ["Not started as administrator", "Non lancé en tant qu'administrateur", "No se inició como administrador", "Yönetici olarak başlatılmadı", "Не запущено от имени администратора"]),
    ("Der Turbo-Scan braucht Adminrechte: unten auf \"Als Admin neu starten\" klicken.", ["The turbo scan needs admin rights: click \"Restart as admin\" below.", "L'analyse turbo nécessite les droits admin : cliquez sur « Relancer en admin » en bas.", "El escaneo turbo necesita permisos de admin: pulsa \"Reiniciar como admin\" abajo.", "Turbo tarama yönetici hakkı ister: alttaki \"Yönetici olarak başlat\" düğmesine tıkla.", "Для турбоскана нужны права администратора: нажмите «Перезапуск от админа» внизу."]),
    ("Name oder Endung, z. B. backup oder .rpf", ["Name or extension, e.g. backup or .rpf", "Nom ou extension, p. ex. backup ou .rpf", "Nombre o extensión, p. ej. backup o .rpf", "Ad veya uzantı, ör. backup veya .rpf", "Имя или расширение, например backup или .rpf"]),
    ("Suchen", ["Search", "Rechercher", "Buscar", "Ara", "Найти"]),
    ("Suche läuft ... {} Treffer", ["Searching ... {} results", "Recherche ... {} résultats", "Buscando ... {} resultados", "Aranıyor ... {} sonuç", "Поиск ... найдено: {}"]),
    ("Die ersten {} Treffer. Such genauer, um alles zu sehen.", ["First {} results. Narrow your search to see everything.", "Les {} premiers résultats. Précisez la recherche pour tout voir.", "Los primeros {} resultados. Afina la búsqueda para ver todo.", "İlk {} sonuç. Hepsini görmek için aramayı daralt.", "Первые {} результатов. Уточните запрос, чтобы увидеть всё."]),
    ("{} Treffer, zusammen {}", ["{} results, {} in total", "{} résultats, {} au total", "{} resultados, {} en total", "{} sonuç, toplam {}", "Найдено: {}, всего {}"]),
    ("Sucht in {} und allen Unterordnern", ["Searches {} and all subfolders", "Recherche dans {} et tous les sous-dossiers", "Busca en {} y todas las subcarpetas", "{} ve tüm alt klasörlerde arar", "Поиск в {} и всех подпапках"]),
    ("Temporäre Dateien", ["Temporary files", "Fichiers temporaires", "Archivos temporales", "Geçici dosyalar", "Временные файлы"]),
    ("Seit über 7 Tagen nicht geändert. In der Regel unbedenklich.", ["Unchanged for over 7 days. Usually safe.", "Non modifiés depuis plus de 7 jours. En général sans risque.", "Sin cambios desde hace más de 7 días. Normalmente seguro.", "7 günden uzun süredir değişmedi. Genelde güvenli.", "Не менялись больше 7 дней. Обычно безопасно."]),
    ("Browser-Cache", ["Browser cache", "Cache du navigateur", "Caché del navegador", "Tarayıcı önbelleği", "Кэш браузера"]),
    ("Wird neu aufgebaut. Browser vorher schließen, sonst sind Dateien gesperrt.", ["Gets rebuilt. Close the browser first, otherwise files are locked.", "Sera reconstruit. Fermez d'abord le navigateur, sinon les fichiers sont verrouillés.", "Se vuelve a crear. Cierra antes el navegador o los archivos estarán bloqueados.", "Yeniden oluşturulur. Önce tarayıcıyı kapat, yoksa dosyalar kilitli olur.", "Будет создан заново. Сначала закройте браузер, иначе файлы заблокированы."]),
    ("Alte Downloads", ["Old downloads", "Anciens téléchargements", "Descargas antiguas", "Eski indirilenler", "Старые загрузки"]),
    ("Seit über 90 Tagen nicht geändert. Das können wichtige Dateien sein, erst ansehen.", ["Unchanged for over 90 days. These may be important, look first.", "Non modifiés depuis plus de 90 jours. Ils peuvent être importants, vérifiez d'abord.", "Sin cambios desde hace más de 90 días. Pueden ser importantes, revísalos antes.", "90 günden uzun süredir değişmedi. Önemli olabilirler, önce bak.", "Не менялись больше 90 дней. Могут быть важными, сначала посмотрите."]),
    ("Rust target/", ["Rust target/", "Rust target/", "Rust target/", "Rust target/", "Rust target/"]),
    ("Build-Ordner. Kommt beim nächsten Build wieder, aber auch fertige .exe darin sind dann weg.", ["Build folder. Comes back with the next build, but finished .exe files in it will be gone.", "Dossier de build. Revient au prochain build, mais les .exe qu'il contient seront perdus.", "Carpeta de compilación. Vuelve con la próxima, pero los .exe que contiene se perderán.", "Derleme klasörü. Sonraki derlemede geri gelir ama içindeki .exe dosyaları gider.", "Папка сборки. Появится при следующей сборке, но готовые .exe в ней пропадут."]),
    ("node_modules/", ["node_modules/", "node_modules/", "node_modules/", "node_modules/", "node_modules/"]),
    ("Kommt mit npm install wieder.", ["Comes back with npm install.", "Revient avec npm install.", "Vuelve con npm install.", "npm install ile geri gelir.", "Восстанавливается через npm install."]),
    ("Analysieren", ["Analyze", "Analyser", "Analizar", "Analiz et", "Анализ"]),
    ("Analysiere ...", ["Analyzing ...", "Analyse en cours ...", "Analizando ...", "Analiz ediliyor ...", "Анализ ..."]),
    ("{} gefunden", ["{} found", "{} trouvés", "{} encontrados", "{} bulundu", "Найдено {}"]),
    ("{} in den Papierkorb", ["{} to Recycle Bin", "{} vers la corbeille", "{} a la papelera", "{} geri dönüşüme", "{} в корзину"]),
    ("Prüft Temp, Browser-Cache und Downloads. Für target/ und node_modules erst einen Ordner öffnen.", ["Checks temp, browser cache and downloads. Open a folder first for target/ and node_modules.", "Vérifie temp, cache du navigateur et téléchargements. Ouvrez un dossier pour target/ et node_modules.", "Revisa temp, caché y descargas. Abre primero una carpeta para target/ y node_modules.", "Temp, tarayıcı önbelleği ve indirilenleri denetler. target/ ve node_modules için önce klasör aç.", "Проверяет temp, кэш браузера и загрузки. Для target/ и node_modules сначала откройте папку."]),
    ("Prüft Temp, Browser-Cache, Downloads und sucht target/ und node_modules in {}", ["Checks temp, browser cache, downloads and looks for target/ and node_modules in {}", "Vérifie temp, cache, téléchargements et cherche target/ et node_modules dans {}", "Revisa temp, caché, descargas y busca target/ y node_modules en {}", "Temp, önbellek, indirilenleri denetler ve {} içinde target/ ile node_modules arar", "Проверяет temp, кэш, загрузки и ищет target/ и node_modules в {}"]),
    ("Nichts zum Aufräumen gefunden.", ["Nothing to clean up.", "Rien à nettoyer.", "Nada que limpiar.", "Temizlenecek bir şey yok.", "Очищать нечего."]),
    ("Einträge", ["Items", "Éléments", "Elementos", "Öğeler", "Объекты"]),
    ("Papierkorb geleert", ["Recycle Bin emptied", "Corbeille vidée", "Papelera vaciada", "Geri dönüşüm kutusu boşaltıldı", "Корзина очищена"]),
    ("Papierkorb nicht geleert: {}", ["Recycle Bin not emptied: {}", "Corbeille non vidée : {}", "No se vació la papelera: {}", "Geri dönüşüm kutusu boşaltılamadı: {}", "Корзина не очищена: {}"]),
    ("Leere Papierkorb ...", ["Emptying Recycle Bin ...", "Vidage de la corbeille ...", "Vaciando papelera ...", "Boşaltılıyor ...", "Очистка корзины ..."]),
    ("Papierkorb ist leer", ["Recycle Bin is empty", "La corbeille est vide", "La papelera está vacía", "Geri dönüşüm kutusu boş", "Корзина пуста"]),
    ("Papierkorb leeren ({})", ["Empty Recycle Bin ({})", "Vider la corbeille ({})", "Vaciar papelera ({})", "Kutuyu boşalt ({})", "Очистить корзину ({})"]),
    ("Papierkorb leeren?", ["Empty Recycle Bin?", "Vider la corbeille ?", "¿Vaciar la papelera?", "Geri dönüşüm kutusu boşaltılsın mı?", "Очистить корзину?"]),
    ("{} Einträge, {}, auf allen Laufwerken.", ["{} items, {}, on all drives.", "{} éléments, {}, sur tous les lecteurs.", "{} elementos, {}, en todas las unidades.", "{} öğe, {}, tüm sürücülerde.", "Объектов: {}, {}, на всех дисках."]),
    ("Das ist endgültig und kann nicht rückgängig gemacht werden.", ["This is permanent and cannot be undone.", "C'est définitif et irréversible.", "Esto es definitivo y no se puede deshacer.", "Bu kalıcıdır ve geri alınamaz.", "Это окончательно, отменить нельзя."]),
    ("Endgültig leeren", ["Empty permanently", "Vider définitivement", "Vaciar definitivamente", "Kalıcı olarak boşalt", "Очистить окончательно"]),
    ("Größe anzeigen", ["Show size", "Afficher la taille", "Mostrar tamaño", "Boyutu göster", "Показать размер"]),
    ("Rechtsklick-Eintrag hinzugefügt", ["Context menu entry added", "Entrée de menu ajoutée", "Entrada del menú añadida", "Sağ tık girdisi eklendi", "Пункт меню добавлен"]),
    ("Rechtsklick-Eintrag entfernt", ["Context menu entry removed", "Entrée de menu supprimée", "Entrada del menú eliminada", "Sağ tık girdisi kaldırıldı", "Пункт меню удалён"]),
    ("Rechtsklick-Eintrag konnte nicht geändert werden", ["Could not change the context menu entry", "Impossible de modifier l'entrée de menu", "No se pudo cambiar la entrada del menú", "Sağ tık girdisi değiştirilemedi", "Не удалось изменить пункт меню"]),
    ("Größe auf Datenträger anzeigen", ["Show size on disk", "Afficher la taille sur le disque", "Mostrar tamaño en disco", "Diskteki boyutu göster", "Показывать размер на диске"]),
    ("Zählt bei komprimierten Dateien und Cloud-Dateien (Dropbox, OneDrive) nur, was wirklich Platz belegt.", ["For compressed files and cloud files (Dropbox, OneDrive), counts only the space actually used.", "Pour les fichiers compressés et cloud (Dropbox, OneDrive), ne compte que l'espace réellement occupé.", "En archivos comprimidos y en la nube (Dropbox, OneDrive) cuenta solo el espacio realmente usado.", "Sıkıştırılmış ve bulut dosyalarında (Dropbox, OneDrive) yalnızca gerçekten kaplanan alanı sayar.", "Для сжатых и облачных файлов (Dropbox, OneDrive) считает только реально занятое место."]),
    ("\"Größe anzeigen\" im Explorer-Rechtsklick", ["\"Show size\" in the Explorer context menu", "« Afficher la taille » dans le menu de l'Explorateur", "\"Mostrar tamaño\" en el menú del Explorador", "Gezgin sağ tık menüsünde \"Boyutu göster\"", "«Показать размер» в меню Проводника"]),
    ("Rechtsklick auf Ordner oder Laufwerk. Bei Windows 11 unter \"Weitere Optionen anzeigen\". Wenn du die .exe verschiebst, einmal aus- und wieder anhaken.", ["Right-click a folder or drive. On Windows 11 under \"Show more options\". If you move the .exe, untick and tick this again.", "Clic droit sur un dossier ou lecteur. Sous Windows 11 dans « Afficher d'autres options ». Si vous déplacez le .exe, décochez puis recochez.", "Clic derecho en una carpeta o unidad. En Windows 11 en \"Mostrar más opciones\". Si mueves el .exe, desmarca y vuelve a marcar.", "Klasöre veya sürücüye sağ tıkla. Windows 11'de \"Daha fazla seçenek göster\" altında. .exe'yi taşırsan işareti kaldırıp tekrar koy.", "Правый щелчок по папке или диску. В Windows 11 в «Показать дополнительные параметры». Если переместите .exe, снимите и поставьте галочку заново."]),
    ("Sprache", ["Language", "Langue", "Idioma", "Dil", "Язык"]),
    ("Automatisch (Windows)", ["Automatic (Windows)", "Automatique (Windows)", "Automático (Windows)", "Otomatik (Windows)", "Автоматически (Windows)"]),
    ("Laufwerk kann nicht gelesen werden: {}", ["Drive cannot be read: {}", "Impossible de lire le lecteur : {}", "No se puede leer la unidad: {}", "Sürücü okunamıyor: {}", "Не удаётся прочитать диск: {}"]),
    ("Der Turbo-Scan geht nur bei NTFS-Laufwerken.", ["The turbo scan only works on NTFS drives.", "L'analyse turbo ne fonctionne que sur NTFS.", "El escaneo turbo solo funciona en unidades NTFS.", "Turbo tarama yalnızca NTFS sürücülerde çalışır.", "Турбоскан работает только на дисках NTFS."]),
    ("Unbekanntes NTFS-Format.", ["Unknown NTFS format.", "Format NTFS inconnu.", "Formato NTFS desconocido.", "Bilinmeyen NTFS biçimi.", "Неизвестный формат NTFS."]),
    ("Die MFT ist nicht lesbar.", ["The MFT cannot be read.", "La MFT est illisible.", "No se puede leer la MFT.", "MFT okunamıyor.", "MFT не читается."]),
    ("Die MFT hat eine unerwartete Größe.", ["The MFT has an unexpected size.", "La MFT a une taille inattendue.", "La MFT tiene un tamaño inesperado.", "MFT beklenmeyen bir boyutta.", "У MFT неожиданный размер."]),
    ("Unerwartete Lücke in der MFT.", ["Unexpected gap in the MFT.", "Trou inattendu dans la MFT.", "Hueco inesperado en la MFT.", "MFT içinde beklenmeyen boşluk.", "Неожиданный пропуск в MFT."]),
    ("Unerwartet großes MFT-Attribut.", ["Unexpectedly large MFT attribute.", "Attribut MFT anormalement grand.", "Atributo MFT inesperadamente grande.", "Beklenmedik büyüklükte MFT özniteliği.", "Неожиданно большой атрибут MFT."]),
    ("Die MFT ist unvollständig beschrieben.", ["The MFT is described incompletely.", "La MFT est décrite de façon incomplète.", "La MFT está descrita de forma incompleta.", "MFT eksik tanımlanmış.", "MFT описана не полностью."]),
    ("Der Anfang der MFT wurde nicht gefunden.", ["The start of the MFT was not found.", "Le début de la MFT est introuvable.", "No se encontró el inicio de la MFT.", "MFT başlangıcı bulunamadı.", "Начало MFT не найдено."]),
    ("MFT-Eintrag {} ist nicht lesbar.", ["MFT record {} cannot be read.", "L'entrée MFT {} est illisible.", "No se puede leer la entrada MFT {}.", "MFT kaydı {} okunamıyor.", "Запись MFT {} не читается."]),
    ("Ein Teil der MFT fehlt (Eintrag {}).", ["Part of the MFT is missing (record {}).", "Une partie de la MFT manque (entrée {}).", "Falta una parte de la MFT (entrada {}).", "MFT'nin bir kısmı eksik (kayıt {}).", "Часть MFT отсутствует (запись {})."]),
    ("Laufwerk {} kann nicht geöffnet werden: {}", ["Drive {} cannot be opened: {}", "Impossible d'ouvrir le lecteur {} : {}", "No se puede abrir la unidad {}: {}", "{} sürücüsü açılamıyor: {}", "Не удаётся открыть диск {}: {}"]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_match_in_every_language() {
        for (key, all) in TABLE {
            for text in all {
                assert_eq!(key.matches("{}").count(), text.matches("{}").count(), "{key} -> {text}");
            }
        }
    }

    #[test]
    fn every_used_key_is_translated() {
        let sources = [
            include_str!("main.rs"),
            include_str!("extras.rs"),
            include_str!("system.rs"),
            include_str!("mft.rs"),
        ];
        let mut found = 0;
        for source in sources {
            for call in ["i18n::t(\"", "i18n::tf(\""] {
                for rest in source.split(call).skip(1) {
                    let mut key = String::new();
                    let mut chars = rest.chars();
                    while let Some(c) = chars.next() {
                        match c {
                            '"' => break,
                            '\\' => key.push(match chars.next() {
                                Some('n') => '\n',
                                Some(other) => other,
                                None => break,
                            }),
                            c => key.push(c),
                        }
                    }
                    assert!(TABLE.iter().any(|(k, _)| *k == key), "no translation for: {key}");
                    found += 1;
                }
            }
        }
        assert!(found > 100);
    }
}
