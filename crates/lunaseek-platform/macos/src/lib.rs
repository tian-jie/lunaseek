//! macOS 振动材质。窗口指针来自 winit 的 NSView。

/// 在内容视图后方插入 `NSVisualEffectView`。非 macOS 编译目标上恒为 false。
pub fn apply_vibrancy(ns_view: *mut std::ffi::c_void) -> bool {
    #[cfg(target_os = "macos")]
    {
        apply_vibrancy_macos(ns_view)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = ns_view;
        false
    }
}

#[cfg(target_os = "macos")]
fn apply_vibrancy_macos(ns_view: *mut std::ffi::c_void) -> bool {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
        NSVisualEffectView, NSWindow,
    };
    use objc2_foundation::MainThreadMarker;

    if ns_view.is_null() {
        return false;
    }
    let Some(_marker) = MainThreadMarker::new() else {
        return false;
    };
    unsafe {
        let view: &AnyObject = &*ns_view.cast();
        let Some(window) = objc2::msg_send![view, window] else {
            return false;
        };
        let window: Retained<NSWindow> = window;
        window.setOpaque(false);
        let effect = NSVisualEffectView::new();
        effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        effect.setMaterial(NSVisualEffectMaterial::HudWindow);
        effect.setState(NSVisualEffectState::Active);
        if let Some(content) = window.contentView() {
            effect.setFrame(content.bounds());
            content.addSubview_positioned_relativeTo(
                &effect,
                objc2_app_kit::NSWindowOrderingMode::Below,
                None,
            );
        }
        true
    }
}
