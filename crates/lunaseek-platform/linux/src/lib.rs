//! Linux 没有统一的窗口模糊协议。P0 使用界面里的半透明实色，不请求合成器扩展。

pub fn apply_compositor_blur() -> bool {
    false
}
