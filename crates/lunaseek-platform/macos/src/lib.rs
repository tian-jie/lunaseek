//! macOS 振动材质。窗口指针来自 winit 的 NSView。

#[cfg(target_os = "macos")]
mod catalog;
#[cfg(target_os = "macos")]
mod fsevents;
#[cfg(target_os = "macos")]
mod icons;
#[cfg(target_os = "macos")]
pub use catalog::{
    catalog_requests, set_background_priority, watch_installed_apps, CatalogRefresh,
    CatalogRequests,
};
#[cfg(target_os = "macos")]
pub use icons::{load_application_icon, ApplicationIcon};

#[cfg(target_os = "macos")]
pub use global_hotkey::GlobalHotKeyManager;

#[cfg(target_os = "macos")]
mod material {
    use objc2::{define_class, msg_send, rc::Retained, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSView, NSVisualEffectView, NSWindow};
    use objc2_foundation::NSPoint;

    static BACKGROUND_EFFECT_KEY: u8 = 0;

    #[link(name = "objc")]
    extern "C" {
        fn objc_getAssociatedObject(
            object: *const std::ffi::c_void,
            key: *const std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn objc_setAssociatedObject(
            object: *const std::ffi::c_void,
            key: *const std::ffi::c_void,
            value: *const std::ffi::c_void,
            policy: usize,
        );
    }

    define_class!(
        #[unsafe(super = NSVisualEffectView)]
        #[thread_kind = MainThreadOnly]
        pub(super) struct BackgroundEffect;

        impl BackgroundEffect {
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> *mut NSView {
                std::ptr::null_mut()
            }
        }
    );

    impl BackgroundEffect {
        pub(super) fn for_window(window: &NSWindow) -> Option<Retained<Self>> {
            unsafe {
                Retained::retain(
                    objc_getAssociatedObject(
                        std::ptr::from_ref(window).cast(),
                        std::ptr::from_ref(&BACKGROUND_EFFECT_KEY).cast(),
                    )
                    .cast(),
                )
            }
        }

        pub(super) fn retain_for_window(&self, window: &NSWindow) {
            // AppKit can remove frame siblings during layout; the window owns the reusable backdrop.
            unsafe {
                objc_setAssociatedObject(
                    std::ptr::from_ref(window).cast(),
                    std::ptr::from_ref(&BACKGROUND_EFFECT_KEY).cast(),
                    std::ptr::from_ref(self).cast(),
                    1, // OBJC_ASSOCIATION_RETAIN_NONATOMIC
                );
            }
        }

        pub(super) fn new(marker: MainThreadMarker) -> Retained<Self> {
            unsafe { msg_send![Self::alloc(marker), init] }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn listen_ctrl_option_space(
    on_press: impl Fn() + Send + Sync + 'static,
) -> Result<GlobalHotKeyManager, global_hotkey::Error> {
    use global_hotkey::GlobalHotKeyEvent;

    let manager = GlobalHotKeyManager::new()?;
    let hotkey = launcher_hotkey();
    manager.register(hotkey)?;
    GlobalHotKeyEvent::set_event_handler(Some(move |event| {
        if is_toggle_event(event) {
            on_press();
        }
    }));
    Ok(manager)
}

#[cfg(target_os = "macos")]
fn launcher_hotkey() -> global_hotkey::hotkey::HotKey {
    use global_hotkey::hotkey::{Code, HotKey, Modifiers};
    HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Space)
}

#[cfg(target_os = "macos")]
fn is_toggle_event(event: global_hotkey::GlobalHotKeyEvent) -> bool {
    event.id == launcher_hotkey().id() && event.state == global_hotkey::HotKeyState::Pressed
}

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
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAutoresizingMaskOptions,
        NSColor, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
        NSWindowOrderingMode,
    };

    if ns_view.is_null() {
        return false;
    }
    let Some(marker) = MainThreadMarker::new() else {
        return false;
    };
    unsafe {
        let view = Retained::retain(ns_view.cast::<NSView>()).unwrap();
        let Some(window) = view.window() else {
            return false;
        };
        view.setWantsLayer(true);
        let Some(layer) = view.layer() else {
            return false;
        };
        layer.setCornerRadius(25.0);
        layer.setMasksToBounds(true);

        let resize = NSAutoresizingMaskOptions::ViewWidthSizable
            | NSAutoresizingMaskOptions::ViewHeightSizable;
        let existing = material::BackgroundEffect::for_window(&window);
        let is_new = existing.is_none();
        let effect = existing.unwrap_or_else(|| material::BackgroundEffect::new(marker));
        if effect.frame() != view.frame() {
            effect.setFrame(view.frame());
        }
        effect.setAutoresizingMask(resize);
        effect.setWantsLayer(true);
        let Some(effect_layer) = effect.layer() else {
            return false;
        };
        effect_layer.setCornerRadius(25.0);
        effect_layer.setMasksToBounds(true);
        if is_new {
            effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            effect.setMaterial(NSVisualEffectMaterial::Popover);
            let Some(appearance) = NSAppearance::appearanceNamed(NSAppearanceNameAqua) else {
                return false;
            };
            effect.setAppearance(Some(&appearance));
            effect.setState(NSVisualEffectState::Active);
            effect.setAlphaValue(1.0);
            window.setOpaque(false);
            window.setBackgroundColor(Some(&NSColor::clearColor()));
            window.setHasShadow(true);
        }

        let Some(parent) = view.superview() else {
            return false;
        };
        // A child would cover winit's OpenGL surface, even when ordered below other child views.
        let attached = effect
            .superview()
            .is_some_and(|current| Retained::as_ptr(&current) == Retained::as_ptr(&parent));
        if !attached {
            parent.addSubview_positioned_relativeTo(
                &effect,
                NSWindowOrderingMode::Below,
                Some(&view),
            );
        }
        if is_new {
            effect.retain_for_window(&window);
        }
        true
    }
}

#[cfg(target_os = "macos")]
pub fn pick_executable() -> Option<std::path::PathBuf> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};

    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setTreatsFilePackagesAsDirectories(false);
    panel.setTitle(Some(&NSString::from_str("添加程序")));
    let types = NSArray::from_retained_slice(&[
        NSString::from_str("app"),
        NSString::from_str("com.apple.application-bundle"),
        NSString::from_str("public.unix-executable"),
    ]);
    panel.setAllowedFileTypes(Some(&types));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    let path = panel.URL()?.path()?.to_string();
    if path.is_empty() {
        None
    } else {
        Some(std::path::PathBuf::from(path))
    }
}

#[cfg(target_os = "macos")]
pub fn focus_input(ns_view: *mut std::ffi::c_void) -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSView;

    if ns_view.is_null() || MainThreadMarker::new().is_none() {
        return false;
    }
    let view = unsafe { &*ns_view.cast::<NSView>() };
    view.window()
        .is_some_and(|window| window.makeFirstResponder(Some(view)))
}

#[cfg(target_os = "macos")]
pub fn launch_application(path: &str) -> std::io::Result<()> {
    if !std::path::Path::new(path).is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "application bundle no longer exists",
        ));
    }
    run_open(&["-a", path])
}

#[cfg(target_os = "macos")]
pub fn reveal_in_finder(path: &str) -> std::io::Result<()> {
    if !std::path::Path::new(path).exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "application path no longer exists",
        ));
    }
    run_open(&["-R", path])
}

#[cfg(target_os = "macos")]
fn run_open(args: &[&str]) -> std::io::Result<()> {
    let output = std::process::Command::new("/usr/bin/open")
        .args(args)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "open failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use global_hotkey::hotkey::{Code, Modifiers};
    use global_hotkey::{GlobalHotKeyEvent, HotKeyState};

    #[test]
    fn shortcut_is_control_option_space() {
        let hotkey = launcher_hotkey();
        assert!(hotkey.matches(Modifiers::CONTROL | Modifiers::ALT, Code::Space));
        assert!(!hotkey.matches(Modifiers::ALT, Code::Space));
        assert!(!hotkey.matches(Modifiers::CONTROL, Code::Space));
        assert!(!hotkey.matches(Modifiers::ALT | Modifiers::SUPER, Code::Space));
    }

    #[test]
    fn shortcut_only_toggles_on_matching_key_press() {
        let id = launcher_hotkey().id();
        assert!(is_toggle_event(GlobalHotKeyEvent {
            id,
            state: HotKeyState::Pressed,
        }));
        assert!(!is_toggle_event(GlobalHotKeyEvent {
            id,
            state: HotKeyState::Released,
        }));
        assert!(!is_toggle_event(GlobalHotKeyEvent {
            id: id + 1,
            state: HotKeyState::Pressed,
        }));
    }
}
