use std::ffi::{c_void, CStr, CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;

use dispatch2::{DispatchQoS, DispatchQueue, DispatchRetained, GlobalQueueIdentifier};
use fsevent_sys::{self as fs, core_foundation as cf};

use crate::catalog::CatalogRefresh;

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventStreamSetDispatchQueue(stream: fs::FSEventStreamRef, queue: *const DispatchQueue);
}

struct CfValue(NonNull<c_void>);

impl CfValue {
    fn new(value: cf::CFRef) -> io::Result<Self> {
        NonNull::new(value).map(Self).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "could not create FSEvents path value",
            )
        })
    }
}

impl Drop for CfValue {
    fn drop(&mut self) {
        unsafe { cf::CFRelease(self.0.as_ptr()) };
    }
}

struct Context {
    roots: Vec<PathBuf>,
    refresh: CatalogRefresh,
}

pub(super) struct ApplicationWatcher {
    stream: NonNull<c_void>,
    queue: DispatchRetained<DispatchQueue>,
    started: bool,
    pub(super) paths: Vec<PathBuf>,
}

impl ApplicationWatcher {
    pub(super) fn new(
        paths: Vec<PathBuf>,
        roots: Vec<PathBuf>,
        refresh: CatalogRefresh,
    ) -> io::Result<Self> {
        let array = CfValue::new(unsafe {
            cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 0, &cf::kCFTypeArrayCallBacks)
        })?;
        for path in &paths {
            let path = CString::new(path.as_os_str().as_bytes())
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            let string = CfValue::new(unsafe {
                cf::CFStringCreateWithCString(
                    cf::kCFAllocatorDefault,
                    path.as_ptr(),
                    cf::kCFStringEncodingUTF8,
                )
            })?;
            unsafe { cf::CFArrayAppendValue(array.0.as_ptr(), string.0.as_ptr()) };
        }
        let target = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::Background,
        ));
        let queue = DispatchQueue::new_with_target("lunaseek-app-events", None, Some(&target));
        let context = Arc::new(Context { roots, refresh });
        let raw_context = fs::FSEventStreamContext {
            version: 0,
            info: Arc::as_ptr(&context).cast_mut().cast(),
            retain: Some(retain_context),
            release: Some(release_context),
            copy_description: None,
        };
        let stream = unsafe {
            fs::FSEventStreamCreate(
                cf::kCFAllocatorDefault,
                on_events,
                &raw_context,
                array.0.as_ptr(),
                fs::kFSEventStreamEventIdSinceNow,
                0.1,
                fs::kFSEventStreamCreateFlagFileEvents
                    | fs::kFSEventStreamCreateFlagNoDefer
                    | fs::kFSEventStreamCreateFlagWatchRoot,
            )
        };
        let stream = NonNull::new(stream).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Other,
                "could not create application FSEvents stream",
            )
        })?;
        let mut watcher = Self {
            stream,
            queue,
            started: false,
            paths,
        };
        unsafe {
            FSEventStreamSetDispatchQueue(stream.as_ptr(), &*watcher.queue);
            watcher.started = fs::FSEventStreamStart(stream.as_ptr()) != 0;
        }
        if !watcher.started {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "could not start application FSEvents stream",
            ));
        }
        Ok(watcher)
    }
}

impl Drop for ApplicationWatcher {
    fn drop(&mut self) {
        unsafe {
            if self.started {
                fs::FSEventStreamStop(self.stream.as_ptr());
            }
            fs::FSEventStreamInvalidate(self.stream.as_ptr());
        }
        self.queue.exec_sync(|| {});
        unsafe { fs::FSEventStreamRelease(self.stream.as_ptr()) };
    }
}

// Keep callback state alive until FSEvents releases its reference.
extern "C" fn retain_context(info: *const c_void) -> *const c_void {
    unsafe { Arc::<Context>::increment_strong_count(info.cast()) };
    info
}

extern "C" fn release_context(info: *const c_void) {
    unsafe { Arc::<Context>::decrement_strong_count(info.cast()) };
}

extern "C" fn on_events(
    _stream: fs::FSEventStreamRef,
    info: *mut c_void,
    count: usize,
    paths: *mut c_void,
    flags: *const fs::FSEventStreamEventFlags,
    _ids: *const fs::FSEventStreamEventId,
) {
    let context = unsafe { &*info.cast::<Context>() };
    let paths = paths.cast::<*const libc::c_char>();
    for index in 0..count {
        let path = unsafe { CStr::from_ptr(*paths.add(index)) };
        let path = Path::new(OsStr::from_bytes(path.to_bytes()));
        let flags = unsafe { *flags.add(index) };
        if relevant_event(&context.roots, path, flags) {
            if flags
                & (fs::kFSEventStreamEventFlagUserDropped
                    | fs::kFSEventStreamEventFlagKernelDropped
                    | fs::kFSEventStreamEventFlagEventIdsWrapped)
                != 0
            {
                eprintln!(
                    "LunaSeek: FSEvents 事件丢失或 ID 回绕（{flags:#x}），请求重新校验应用索引"
                );
            }
            if let Err(error) = context.refresh.files_changed() {
                eprintln!("LunaSeek: 无法传递应用目录更新：{error}");
            }
            break;
        }
    }
}

fn relevant_event(roots: &[PathBuf], path: &Path, flags: u32) -> bool {
    let rescan = fs::kFSEventStreamEventFlagMustScanSubDirs
        | fs::kFSEventStreamEventFlagUserDropped
        | fs::kFSEventStreamEventFlagKernelDropped
        | fs::kFSEventStreamEventFlagEventIdsWrapped
        | fs::kFSEventStreamEventFlagRootChanged
        | fs::kFSEventStreamEventFlagMount
        | fs::kFSEventStreamEventFlagUnmount;
    let ancestor_changed = flags
        & (fs::kFSEventStreamEventFlagItemCreated
            | fs::kFSEventStreamEventFlagItemRemoved
            | fs::kFSEventStreamEventFlagItemRenamed)
        != 0;
    flags & rescan != 0
        || (flags != fs::kFSEventStreamEventFlagHistoryDone
            && roots
                .iter()
                .any(|root| path.starts_with(root) || (ancestor_changed && root.starts_with(path))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_context_is_retained_until_native_release() {
        let (refresh, _requests) = crate::catalog::catalog_requests();
        let context = Arc::new(Context {
            roots: Vec::new(),
            refresh,
        });
        let info = Arc::as_ptr(&context).cast();
        assert_eq!(retain_context(info), info);
        assert_eq!(Arc::strong_count(&context), 2);
        release_context(info);
        assert_eq!(Arc::strong_count(&context), 1);
    }

    #[test]
    fn filters_unrelated_paths_and_history_but_honors_rescan_flags() {
        let roots = vec![PathBuf::from("/Applications")];
        assert!(relevant_event(
            &roots,
            Path::new("/Applications/Example.app/Contents/Info.plist"),
            fs::kFSEventStreamEventFlagItemModified,
        ));
        assert!(!relevant_event(
            &roots,
            Path::new("/Users/example/document.txt"),
            fs::kFSEventStreamEventFlagItemModified,
        ));
        assert!(!relevant_event(
            &roots,
            Path::new("/Applications"),
            fs::kFSEventStreamEventFlagHistoryDone,
        ));
        assert!(relevant_event(&roots, Path::new("/Applications"), 0));
        assert!(!relevant_event(
            &roots,
            Path::new("/"),
            fs::kFSEventStreamEventFlagItemModified,
        ));
        assert!(relevant_event(
            &roots,
            Path::new("/"),
            fs::kFSEventStreamEventFlagItemRenamed,
        ));
        for flag in [
            fs::kFSEventStreamEventFlagMustScanSubDirs,
            fs::kFSEventStreamEventFlagUserDropped,
            fs::kFSEventStreamEventFlagKernelDropped,
            fs::kFSEventStreamEventFlagEventIdsWrapped,
            fs::kFSEventStreamEventFlagRootChanged,
            fs::kFSEventStreamEventFlagMount,
            fs::kFSEventStreamEventFlagUnmount,
        ] {
            assert!(relevant_event(&roots, Path::new("/unrelated"), flag));
        }
    }
}
