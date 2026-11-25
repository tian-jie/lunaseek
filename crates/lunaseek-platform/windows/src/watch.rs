use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

/// 阻塞监视一个目录树。每次发现新增、删除或写入都调用 `on_change`，然后立刻重新挂上监视。
pub(crate) fn watch_directory(path: &Path, mut on_change: impl FnMut()) {
    let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str())
        .chain(std::iter::once(0))
        .collect();
    loop {
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        };
        let handle = match handle {
            Ok(handle) => handle,
            Err(error) => {
                eprintln!(
                    "LunaSeek: 无法监视 {}，60 秒后重试：{error}",
                    path.display()
                );
                std::thread::sleep(std::time::Duration::from_secs(60));
                continue;
            }
        };
        // 用 u32 保证缓冲区按 DWORD 对齐。
        let mut buffer = vec![0u32; 16 * 1024];
        loop {
            let mut returned = 0u32;
            let read = unsafe {
                ReadDirectoryChangesW(
                    handle,
                    buffer.as_mut_ptr().cast(),
                    (buffer.len() * std::mem::size_of::<u32>()) as u32,
                    true,
                    FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_DIR_NAME
                        | FILE_NOTIFY_CHANGE_LAST_WRITE,
                    Some(&mut returned),
                    None,
                    None,
                )
            };
            if let Err(error) = read {
                eprintln!("LunaSeek: 开始菜单监视中断 {}：{error}", path.display());
                break;
            }
            on_change();
        }
        unsafe {
            let _ = CloseHandle(handle);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn sees_created_and_deleted_files() {
        let root = std::env::temp_dir().join(format!(
            "lunaseek-watch-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let (sender, receiver) = mpsc::channel();
        let watched = root.clone();
        std::thread::spawn(move || {
            super::watch_directory(&watched, move || {
                let _ = sender.send(());
            });
        });
        let file = root.join("Added.lnk");
        let started = std::time::Instant::now();
        loop {
            std::fs::write(&file, b"shortcut").unwrap();
            if receiver.recv_timeout(Duration::from_millis(400)).is_ok() {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "创建文件后应通知索引"
            );
        }
        while receiver.try_recv().is_ok() {}
        std::fs::remove_file(&file).unwrap();
        receiver
            .recv_timeout(Duration::from_secs(3))
            .expect("删除文件后应通知索引");
    }
}
