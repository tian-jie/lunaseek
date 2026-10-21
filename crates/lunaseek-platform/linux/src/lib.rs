//! Linux 没有统一的窗口模糊协议。P0 使用界面里的半透明实色，不请求合成器扩展。

use std::path::Path;
use std::process::{Command, Stdio};

pub fn apply_compositor_blur() -> bool {
    false
}

pub fn launch(program: &str, args: &[String]) -> bool {
    if program.is_empty() {
        return false;
    }
    spawn(program, args)
}

/// 打开系统文件框。过滤 `.desktop` 和 AppImage，并保留“所有文件”以便选择没有扩展名的 ELF。
pub fn pick_executable() -> Option<std::path::PathBuf> {
    match dialog_output(
        "zenity",
        &[
            "--file-selection",
            "--title=添加程序",
            "--file-filter=程序 | *.desktop *.AppImage",
            "--file-filter=所有文件 | *",
        ],
    ) {
        DialogOutput::Path(path) => Some(path),
        DialogOutput::Cancelled => None,
        DialogOutput::Missing => match dialog_output(
            "kdialog",
            &[
                "--getopenfilename",
                ".",
                "*.desktop *.AppImage|程序\n*|所有文件",
                "--title",
                "添加程序",
            ],
        ) {
            DialogOutput::Path(path) => Some(path),
            DialogOutput::Cancelled | DialogOutput::Missing => None,
        },
    }
}

enum DialogOutput {
    Path(std::path::PathBuf),
    Cancelled,
    Missing,
}

fn dialog_output(program: &str, args: &[&str]) -> DialogOutput {
    match Command::new(program).args(args).output() {
        Ok(output) if output.status.success() => selected_path(&output.stdout)
            .map(DialogOutput::Path)
            .unwrap_or(DialogOutput::Cancelled),
        Ok(_) => DialogOutput::Cancelled,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => DialogOutput::Missing,
        Err(error) => {
            eprintln!("LunaSeek: 无法打开文件选择框：{error}");
            DialogOutput::Cancelled
        }
    }
}

fn selected_path(stdout: &[u8]) -> Option<std::path::PathBuf> {
    let text = String::from_utf8_lossy(stdout);
    let path = text.trim();
    if path.is_empty() {
        None
    } else {
        Some(std::path::PathBuf::from(path))
    }
}

pub fn reveal_in_folder(path: &str) -> bool {
    let target = Path::new(path);
    let folder = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(target);
    spawn("xdg-open", &[folder.to_string_lossy().into_owned()])
}

fn spawn(program: &str, args: &[String]) -> bool {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(error) => {
            eprintln!("LunaSeek: 无法启动 {program}：{error}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn empty_program_is_not_launched() {
        assert!(!super::launch("", &[]));
    }

    #[test]
    fn selected_path_trims_the_dialog_output() {
        assert_eq!(
            super::selected_path(b"/usr/bin/app.AppImage\n").as_deref(),
            Some(std::path::Path::new("/usr/bin/app.AppImage"))
        );
        assert!(super::selected_path(b" \n").is_none());
    }
}
