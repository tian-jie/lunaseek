use std::cell::RefCell;
use std::collections::HashSet;
use std::error::Error;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use lunaseek_core::{keys_from_names, AppId, AppRecord};
use objc2_foundation::NSHomeDirectory;
use serde::{Deserialize, Serialize};

use crate::fsevents::ApplicationWatcher;

type CatalogResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

const CACHE_VERSION: u32 = 1;
const DEBOUNCE: Duration = Duration::from_millis(500);
const MAX_DEBOUNCE: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct CatalogRefresh {
    sender: SyncSender<ScanRequest>,
}

pub struct CatalogRequests {
    receiver: Receiver<ScanRequest>,
    refresh: CatalogRefresh,
}

enum ScanRequest {
    Requested,
    FilesChanged,
    #[cfg(test)]
    Stop,
}

pub fn catalog_requests() -> (CatalogRefresh, CatalogRequests) {
    let (sender, receiver) = mpsc::sync_channel(1);
    let refresh = CatalogRefresh { sender };
    (refresh.clone(), CatalogRequests { receiver, refresh })
}

impl CatalogRefresh {
    pub fn request_scan(&self) -> io::Result<()> {
        self.send(ScanRequest::Requested)
    }

    pub(super) fn files_changed(&self) -> io::Result<()> {
        self.send(ScanRequest::FilesChanged)
    }

    fn send(&self, request: ScanRequest) -> io::Result<()> {
        match self.sender.try_send(request) {
            // A queued full scan already covers requests arriving before it starts.
            Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Disconnected(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "application index worker has stopped",
            )),
        }
    }
}

/// Publish the disk index first, then refresh it and monitor application changes.
pub fn watch_installed_apps(
    on_update: impl FnMut(Vec<AppRecord>) -> bool,
    requests: CatalogRequests,
) -> CatalogResult<()> {
    set_background_priority(-15)?;
    let home = PathBuf::from(NSHomeDirectory().to_string());
    Catalog {
        roots: vec![
            PathBuf::from("/Applications"),
            home.join("Applications"),
            PathBuf::from("/System/Applications"),
            PathBuf::from("/System/Library/CoreServices/Applications"),
        ],
        cache_file: home.join("Library/Caches/LunaSeek/applications-v1.json"),
        reported_errors: RefCell::default(),
        #[cfg(test)]
        scans: Default::default(),
    }
    .run(on_update, requests)
}

pub fn set_background_priority(relative_priority: i32) -> io::Result<()> {
    let result = unsafe {
        libc::pthread_set_qos_class_self_np(
            libc::qos_class_t::QOS_CLASS_BACKGROUND,
            relative_priority,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CachedApp {
    path: PathBuf,
    title: String,
    executable: String,
    #[serde(default = "default_info_path")]
    info_plist: PathBuf,
    #[serde(default = "default_executable_dir")]
    executable_dir: PathBuf,
}

fn default_info_path() -> PathBuf {
    PathBuf::from("Contents/Info.plist")
}

fn default_executable_dir() -> PathBuf {
    PathBuf::from("Contents/MacOS")
}

impl CachedApp {
    fn is_installed(&self) -> bool {
        self.path.join(&self.info_plist).is_file()
            && self
                .path
                .join(&self.executable_dir)
                .join(&self.executable)
                .is_file()
    }

    fn record(&self) -> AppRecord {
        let path = self.path.to_string_lossy().into_owned();
        let filename = self.path.file_stem().unwrap_or_default().to_string_lossy();
        AppRecord {
            id: AppId(format!("macos:{path}")),
            title: self.title.clone(),
            keys: keys_from_names(&self.title, &format!("{filename} {}", self.executable)),
            subtitle: path.clone(),
            launch_file: path,
            launch_args: String::new(),
            launch_dir: String::new(),
            can_elevate: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct DiskIndex {
    version: u32,
    apps: Vec<CachedApp>,
}

struct Catalog {
    roots: Vec<PathBuf>,
    cache_file: PathBuf,
    reported_errors: RefCell<HashSet<String>>,
    #[cfg(test)]
    scans: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Catalog {
    fn run(
        &self,
        publish: impl FnMut(Vec<AppRecord>) -> bool,
        requests: CatalogRequests,
    ) -> CatalogResult<()> {
        self.run_with_watcher(publish, requests, |refresh| self.watch(refresh).map(Some))
    }

    fn run_with_watcher(
        &self,
        mut publish: impl FnMut(Vec<AppRecord>) -> bool,
        requests: CatalogRequests,
        watch: impl FnOnce(CatalogRefresh) -> CatalogResult<Option<ApplicationWatcher>>,
    ) -> CatalogResult<()> {
        let mut previous = match self.load_cache() {
            Ok(apps) => apps,
            Err(error) => {
                eprintln!("LunaSeek: 无法读取应用索引缓存，将重新扫描：{error}");
                None
            }
        };
        if let Some(apps) = &previous {
            eprintln!(
                "LunaSeek: 已读取 macOS 应用索引缓存（{} 个应用）",
                apps.len()
            );
            if !publish(apps.iter().map(CachedApp::record).collect()) {
                return Ok(());
            }
        }

        // Subscribe before scanning so installations during the initial scan are not lost.
        let watching = watch(requests.refresh.clone());
        let apps = self.scan();
        let mut keep_running = true;
        if previous.as_ref() != Some(&apps) {
            eprintln!("LunaSeek: macOS 应用索引已更新（{} 个应用）", apps.len());
            keep_running = publish(apps.iter().map(CachedApp::record).collect());
        }
        self.save_or_report(&apps);
        previous = Some(apps);
        if !keep_running {
            return Ok(());
        }
        let mut watcher = watching?;
        while wait_for_scan(&requests.receiver)? {
            if let Some(watcher) = &mut watcher {
                self.update_watches(watcher, requests.refresh.clone())?;
            }
            let apps = self.scan();
            if previous.as_ref() == Some(&apps) {
                continue;
            }
            eprintln!("LunaSeek: macOS 应用索引已更新（{} 个应用）", apps.len());
            let keep_running = publish(apps.iter().map(CachedApp::record).collect());
            self.save_or_report(&apps);
            if !keep_running {
                return Ok(());
            }
            previous = Some(apps);
        }
        Ok(())
    }

    fn scan(&self) -> Vec<CachedApp> {
        #[cfg(test)]
        self.scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut visited = HashSet::new();
        let mut apps = Vec::new();
        let mut errors = HashSet::new();
        for root in &self.roots {
            walk_apps(root, &mut visited, &mut apps, &mut errors);
        }
        let mut reported = self.reported_errors.borrow_mut();
        for error in errors.difference(&reported) {
            eprintln!("LunaSeek: {error}");
        }
        *reported = errors;
        apps.sort_by(|left, right| left.path.cmp(&right.path));
        apps
    }

    fn load_cache(&self) -> CatalogResult<Option<Vec<CachedApp>>> {
        let file = match File::open(&self.cache_file) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let index: DiskIndex = serde_json::from_reader(file)?;
        if index.version != CACHE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported application index version",
            )
            .into());
        }
        Ok(Some(
            index
                .apps
                .into_iter()
                .filter(CachedApp::is_installed)
                .collect(),
        ))
    }

    fn save_cache(&self, apps: &[CachedApp]) -> CatalogResult<()> {
        let parent = self.cache_file.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "application index has no parent directory",
            )
        })?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(
            file.as_file_mut(),
            &DiskIndex {
                version: CACHE_VERSION,
                apps: apps.to_vec(),
            },
        )?;
        file.as_file().sync_all()?;
        file.persist(&self.cache_file)?;
        Ok(())
    }

    fn save_or_report(&self, apps: &[CachedApp]) {
        if let Err(error) = self.save_cache(apps) {
            eprintln!(
                "LunaSeek: 无法保存应用索引 {}：{error}",
                self.cache_file.display()
            );
        }
    }

    fn watch(&self, refresh: CatalogRefresh) -> CatalogResult<ApplicationWatcher> {
        let mut roots = self.roots.clone();
        for root in &self.roots {
            if let Ok(canonical) = fs::canonicalize(root) {
                if !roots.contains(&canonical) {
                    roots.push(canonical);
                }
            }
        }
        Ok(ApplicationWatcher::new(
            self.watch_paths()?,
            roots,
            refresh,
        )?)
    }

    fn update_watches(
        &self,
        watcher: &mut ApplicationWatcher,
        refresh: CatalogRefresh,
    ) -> CatalogResult<()> {
        if self.watch_paths()? != watcher.paths {
            *watcher = self.watch(refresh)?;
        }
        Ok(())
    }

    fn watch_paths(&self) -> CatalogResult<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for root in &self.roots {
            let mut path = root.as_path();
            while !path.is_dir() {
                path = path.parent().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "application directory has no existing parent",
                    )
                })?;
            }
            paths.push(fs::canonicalize(path)?);
        }
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

fn wait_for_scan(receiver: &Receiver<ScanRequest>) -> CatalogResult<bool> {
    match receiver.recv()? {
        ScanRequest::Requested => return Ok(true),
        ScanRequest::FilesChanged => {}
        #[cfg(test)]
        ScanRequest::Stop => return Ok(false),
    }
    let started = Instant::now();
    let mut deadline = started + DEBOUNCE;
    loop {
        let now = Instant::now();
        if now >= deadline || now >= started + MAX_DEBOUNCE {
            return Ok(true);
        }
        let wait = deadline
            .min(started + MAX_DEBOUNCE)
            .saturating_duration_since(now);
        match receiver.recv_timeout(wait) {
            Ok(ScanRequest::Requested) => return Ok(true),
            Ok(ScanRequest::FilesChanged) => deadline = Instant::now() + DEBOUNCE,
            #[cfg(test)]
            Ok(ScanRequest::Stop) => return Ok(false),
            Err(RecvTimeoutError::Timeout) => return Ok(true),
            Err(error) => return Err(error.into()),
        }
    }
}

fn walk_apps(
    directory: &Path,
    visited: &mut HashSet<PathBuf>,
    apps: &mut Vec<CachedApp>,
    errors: &mut HashSet<String>,
) {
    let canonical = match fs::canonicalize(directory) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            errors.insert(format!("无法读取应用目录 {}：{error}", directory.display()));
            return;
        }
    };
    if !visited.insert(canonical.clone()) {
        return;
    }
    if directory
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        match read_app(&canonical) {
            Ok(app) => apps.push(app),
            Err(error) => {
                errors.insert(format!(
                    "跳过未完成安装或无法读取的应用 {}：{error}",
                    directory.display()
                ));
            }
        }
        return;
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            errors.insert(format!("无法扫描应用目录 {}：{error}", directory.display()));
            return;
        }
    };
    for entry in entries {
        match entry {
            Ok(entry) if !entry.file_name().to_string_lossy().starts_with('.') => {
                let path = entry.path();
                match fs::metadata(&path) {
                    Ok(metadata) if metadata.is_dir() => walk_apps(&path, visited, apps, errors),
                    Ok(_) => {}
                    Err(error) => {
                        errors.insert(format!("无法读取应用路径 {}：{error}", path.display()));
                    }
                }
            }
            Ok(_) => {}
            Err(error) => {
                errors.insert(format!("无法读取应用目录条目：{error}"));
            }
        }
    }
}

fn read_app(path: &Path) -> CatalogResult<CachedApp> {
    let info_plist = if path.join(default_info_path()).is_file() {
        default_info_path()
    } else if path.join("Info.plist").is_file() {
        PathBuf::from("Info.plist")
    } else {
        let mut entries = fs::read_dir(path.join("Wrapper"))?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        entries
            .into_iter()
            .map(|entry| {
                PathBuf::from("Wrapper")
                    .join(entry.file_name())
                    .join("Info.plist")
            })
            .find(|info| {
                info.parent()
                    .and_then(Path::extension)
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
                    && path.join(info).is_file()
            })
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "application Info.plist is missing")
            })?
    };
    let executable_dir = if info_plist == default_info_path() {
        default_executable_dir()
    } else {
        info_plist
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf()
    };
    let plist = plist::Value::from_file(path.join(&info_plist))?;
    let dictionary = plist.as_dictionary().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "Info.plist is not a dictionary")
    })?;
    let string = |key| {
        dictionary
            .get(key)
            .and_then(plist::Value::as_string)
            .filter(|value| !value.trim().is_empty())
    };
    let executable = string("CFBundleExecutable").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "CFBundleExecutable is missing")
    })?;
    if Path::new(executable).components().count() != 1
        || !path.join(&executable_dir).join(executable).is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "application executable is missing or invalid",
        )
        .into());
    }
    let fallback = path.file_stem().unwrap_or_default().to_string_lossy();
    let title = string("CFBundleDisplayName")
        .or_else(|| string("CFBundleName"))
        .unwrap_or(&fallback);
    Ok(CachedApp {
        path: path.to_path_buf(),
        title: title.to_string(),
        executable: executable.to_string(),
        info_plist,
        executable_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct RunningCatalog {
        refresh: CatalogRefresh,
        updates: Receiver<Vec<AppRecord>>,
        scans: Arc<AtomicUsize>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl RunningCatalog {
        fn start(catalog: Catalog, native_events: bool) -> Self {
            let scans = catalog.scans.clone();
            let (refresh, requests) = catalog_requests();
            let (sender, updates) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let publish = |records| sender.send(records).is_ok();
                if native_events {
                    catalog.run(publish, requests)
                } else {
                    catalog.run_with_watcher(publish, requests, |_| Ok(None))
                }
                .unwrap();
            });
            let running = Self {
                refresh,
                updates,
                scans,
                worker: Some(worker),
            };
            assert!(running.next_update().is_empty());
            running
        }

        fn next_update(&self) -> Vec<AppRecord> {
            self.updates.recv_timeout(Duration::from_secs(8)).unwrap()
        }
    }

    impl Drop for RunningCatalog {
        fn drop(&mut self) {
            if let Err(error) = self.refresh.sender.send(ScanRequest::Stop) {
                eprintln!("catalog test worker already stopped: {error}");
            }
            self.worker.take().unwrap().join().unwrap();
        }
    }

    fn fixture() -> (tempfile::TempDir, Catalog) {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        fs::create_dir(root.join("Applications")).unwrap();
        let catalog = Catalog {
            roots: vec![root.join("Applications")],
            cache_file: root.join("cache/applications.json"),
            reported_errors: RefCell::default(),
            scans: Default::default(),
        };
        (temp, catalog)
    }

    fn app(path: &Path, title: &str) {
        fs::create_dir_all(path.join("Contents/MacOS")).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleDisplayName".into(), title.into());
        info.insert("CFBundleExecutable".into(), "fixture".into());
        plist::Value::Dictionary(info)
            .to_file_binary(path.join("Contents/Info.plist"))
            .unwrap();
        fs::write(path.join("Contents/MacOS/fixture"), b"fixture").unwrap();
    }

    #[test]
    fn scans_nested_apps_deduplicates_symlinks_and_skips_embedded_helpers() {
        let (_temp, catalog) = fixture();
        let root = &catalog.roots[0];
        let bundle = root.join("Utilities/WeChat.app");
        app(&bundle, "微信");
        app(&bundle.join("Contents/Helpers/Helper.app"), "Helper");
        symlink(&bundle, root.join("Alias.app")).unwrap();
        symlink(root, root.join("loop")).unwrap();
        let apps = catalog.scan();
        assert_eq!(apps.len(), 1);
        let record = apps[0].record();
        assert_eq!(record.title, "微信");
        assert_eq!(record.keys.pinyin_initials, "wx");
        assert!(record.keys.exe_folded.contains("wechat"));
        let snapshot = lunaseek_core::Snapshot {
            records: vec![record],
        };
        for query in ["微信", "wx", "wechat"] {
            assert_eq!(
                lunaseek_core::search(&snapshot, &HashMap::new(), query, 8, 0).len(),
                1
            );
        }
    }

    #[test]
    fn disk_cache_round_trips_and_excludes_uninstalled_apps() {
        let (_temp, catalog) = fixture();
        let bundle = catalog.roots[0].join("Example.app");
        app(&bundle, "Example");
        let apps = catalog.scan();
        catalog.save_cache(&apps).unwrap();
        assert_eq!(catalog.load_cache().unwrap(), Some(apps));
        fs::remove_dir_all(&bundle).unwrap();
        assert_eq!(catalog.load_cache().unwrap(), Some(Vec::new()));
    }

    #[test]
    fn indexes_wrapped_ios_apps_using_the_outer_launch_path() {
        let (_temp, catalog) = fixture();
        let bundle = catalog.roots[0].join("Mobile App.app");
        let inner = bundle.join("Wrapper/Mobile.app");
        app(&inner, "Mobile App");
        fs::rename(inner.join("Contents/Info.plist"), inner.join("Info.plist")).unwrap();
        fs::rename(inner.join("Contents/MacOS/fixture"), inner.join("fixture")).unwrap();
        let apps = catalog.scan();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].path, bundle);
        assert_eq!(apps[0].title, "Mobile App");
        assert!(apps[0].is_installed());
        catalog.save_cache(&apps).unwrap();
        assert_eq!(catalog.load_cache().unwrap(), Some(apps));
    }

    #[test]
    fn corrupt_cache_is_rebuilt_from_installed_apps() {
        let (_temp, catalog) = fixture();
        app(&catalog.roots[0].join("Example.app"), "Example");
        fs::create_dir_all(catalog.cache_file.parent().unwrap()).unwrap();
        fs::write(&catalog.cache_file, b"not json").unwrap();
        catalog
            .run(
                |records| {
                    assert_eq!(records.len(), 1);
                    false
                },
                catalog_requests().1,
            )
            .unwrap();
        assert_eq!(catalog.load_cache().unwrap().unwrap().len(), 1);
    }

    #[test]
    fn publishes_cache_before_refreshing_metadata() {
        let (_temp, catalog) = fixture();
        let bundle = catalog.roots[0].join("Example.app");
        app(&bundle, "Cached Name");
        catalog.save_cache(&catalog.scan()).unwrap();
        app(&bundle, "Updated Name");
        let mut titles = Vec::new();
        catalog
            .run(
                |records| {
                    titles.push(records[0].title.clone());
                    titles.len() < 2
                },
                catalog_requests().1,
            )
            .unwrap();
        assert_eq!(titles, ["Cached Name", "Updated Name"]);
        assert_eq!(
            catalog.load_cache().unwrap().unwrap()[0].title,
            "Updated Name"
        );
    }

    #[test]
    fn explicit_refresh_updates_memory_and_disk_after_install_update_and_uninstall() {
        check_install_update_uninstall(false);
    }

    #[test]
    fn native_events_refresh_after_install_update_and_uninstall() {
        check_install_update_uninstall(true);
    }

    fn check_install_update_uninstall(native_events: bool) {
        let (_temp, catalog) = fixture();
        let bundle = catalog.roots[0].join("New App.app");
        let cache_file = catalog.cache_file.clone();
        let running = RunningCatalog::start(catalog, native_events);
        app(&bundle, "New App");
        if !native_events {
            running.refresh.request_scan().unwrap();
        }
        let started = Instant::now();
        let installed = running.next_update();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "new applications must appear promptly"
        );
        assert_eq!(installed[0].title, "New App");
        app(&bundle, "Renamed App");
        if !native_events {
            running.refresh.request_scan().unwrap();
        }
        let updated = running.next_update();
        assert_eq!(updated[0].title, "Renamed App");
        fs::remove_dir_all(&bundle).unwrap();
        if !native_events {
            running.refresh.request_scan().unwrap();
        }
        assert!(running.next_update().is_empty());
        drop(running);
        let cached: DiskIndex = serde_json::from_reader(File::open(&cache_file).unwrap()).unwrap();
        assert!(cached.apps.is_empty());
    }

    #[test]
    fn explicit_refresh_tracks_application_directories_created_and_deleted_after_startup() {
        check_created_and_deleted_roots(false);
    }

    #[test]
    fn native_events_track_application_directories_created_and_deleted_after_startup() {
        check_created_and_deleted_roots(true);
    }

    fn check_created_and_deleted_roots(native_events: bool) {
        let (_temp, mut catalog) = fixture();
        catalog.roots[0] = catalog.roots[0].join("User Applications");
        let root = catalog.roots[0].clone();
        let running = RunningCatalog::start(catalog, native_events);
        app(&root.join("Example.app"), "Example");
        if !native_events {
            running.refresh.request_scan().unwrap();
        }
        assert_eq!(running.next_update().len(), 1);
        fs::remove_dir_all(&root).unwrap();
        if !native_events {
            running.refresh.request_scan().unwrap();
        }
        assert!(running.next_update().is_empty());
    }

    #[test]
    fn startup_scans_once_and_idle_has_no_periodic_scans() {
        let (_temp, catalog) = fixture();
        let running = RunningCatalog::start(catalog, false);
        std::thread::sleep(Duration::from_millis(2400));
        assert_eq!(running.scans.load(Ordering::Relaxed), 1);
        running.refresh.request_scan().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while running.scans.load(Ordering::Relaxed) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(running.scans.load(Ordering::Relaxed), 2);
        assert!(matches!(
            running.updates.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn event_bursts_are_bounded_and_debounced_into_one_scan() {
        let (_temp, catalog) = fixture();
        let running = RunningCatalog::start(catalog, false);
        for _ in 0..10_000 {
            running.refresh.send(ScanRequest::FilesChanged).unwrap();
        }
        std::thread::sleep(DEBOUNCE / 2);
        assert_eq!(running.scans.load(Ordering::Relaxed), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while running.scans.load(Ordering::Relaxed) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(DEBOUNCE + Duration::from_millis(100));
        assert_eq!(running.scans.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn continuous_events_cannot_postpone_a_scan_indefinitely() {
        let (refresh, requests) = catalog_requests();
        let (sender, receiver) = mpsc::channel();
        let (finished, finish) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            assert!(wait_for_scan(&requests.receiver).unwrap());
            sender.send(()).unwrap();
            finish.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let started = Instant::now();
        loop {
            if receiver.try_recv().is_ok() {
                break;
            }
            assert!(started.elapsed() < MAX_DEBOUNCE + Duration::from_secs(1));
            refresh.send(ScanRequest::FilesChanged).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        }
        finished.send(()).unwrap();
        worker.join().unwrap();
        assert!(started.elapsed() >= MAX_DEBOUNCE);
    }

    #[test]
    fn requests_during_a_scan_coalesce_to_one_follow_up() {
        let (_temp, catalog) = fixture();
        let (refresh, requests) = catalog_requests();
        let scans = catalog.scans.clone();
        let worker_scans = scans.clone();
        let stop = refresh.clone();
        let stopper = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while worker_scans.load(Ordering::Relaxed) < 2 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            stop.sender.send(ScanRequest::Stop).unwrap();
        });
        catalog
            .run_with_watcher(
                |_| {
                    for _ in 0..10_000 {
                        refresh.request_scan().unwrap();
                    }
                    assert!(matches!(
                        refresh.sender.try_send(ScanRequest::Requested),
                        Err(TrySendError::Full(_))
                    ));
                    true
                },
                requests,
                |_| Ok(None),
            )
            .unwrap();
        stopper.join().unwrap();
        assert_eq!(scans.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn background_qos_uses_the_lowest_class_and_relative_priority() {
        std::thread::spawn(move || {
            set_background_priority(-15).unwrap();
            let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
            let mut priority = 0;
            let status = unsafe {
                libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority)
            };
            assert_eq!(status, 0);
            assert!(matches!(class, libc::qos_class_t::QOS_CLASS_BACKGROUND));
            assert_eq!(priority, -15);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn publishes_memory_before_cache_persistence() {
        let (_temp, catalog) = fixture();
        catalog
            .run(
                |_| {
                    assert!(
                        !catalog.cache_file.exists(),
                        "publish must precede cache persistence"
                    );
                    false
                },
                catalog_requests().1,
            )
            .unwrap();
        assert!(catalog.cache_file.exists());
    }

    #[test]
    fn requests_report_disconnected_workers() {
        let (refresh, requests) = catalog_requests();
        drop(requests);
        assert_eq!(
            refresh.request_scan().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
