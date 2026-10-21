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
}
