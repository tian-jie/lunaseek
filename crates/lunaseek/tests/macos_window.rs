#[cfg(target_os = "macos")]
#[path = "../src/main.rs"]
#[allow(dead_code, unused_imports)]
mod app;

#[cfg(target_os = "macos")]
#[path = "support/native_capture.rs"]
mod native_capture;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::time::Duration;

    use lunaseek_ui::MainWindow;
    use objc2::{msg_send, rc::Retained};
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView, NSVisualEffectView};
    use objc2_foundation::{NSPoint, NSRange, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    use slint::ComponentHandle;

    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("skia-opengl".into())
        .select()
        .unwrap();
    let ui = MainWindow::new().unwrap();
    ui.set_dark(false);
    let resize_ui = ui.as_weak();
    ui.window().on_winit_window_event(move |_, event| {
        if matches!(
            event,
            slint::winit_030::winit::event::WindowEvent::Resized(_)
        ) {
            if let Some(ui) = resize_ui.upgrade() {
                app::refresh_window_translucency(&ui);
            }
        }
        slint::winit_030::EventResult::Propagate
    });
    ui.show().unwrap();
    let index_worker = std::rc::Rc::new(std::cell::RefCell::new(None));
    let worker = index_worker.clone();
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(150), move || {
        let ui = weak.upgrade().unwrap();
        ui.window().with_winit_window(|window| {
            let handle = window.window_handle().unwrap();
            let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                panic!("expected an AppKit window");
            };
            assert!(lunaseek_platform_macos::apply_vibrancy(handle.ns_view.as_ptr()));
            ui.set_acrylic(true);
            window.focus_window();
            assert!(lunaseek_platform_macos::focus_input(handle.ns_view.as_ptr()));
            let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
            let native_window = view.window().unwrap();
            assert_eq!(
                Retained::as_ptr(&native_window.contentView().unwrap()),
                view as *const NSView,
                "winit must retain ownership of contentView"
            );
            assert_eq!(
                Retained::as_ptr(&native_window.firstResponder().unwrap()).cast::<NSView>(),
                view as *const NSView
            );
            let layer = view.layer().unwrap();
            assert_eq!(layer.cornerRadius(), 25.0);
            assert!(layer.masksToBounds());
            let parent = unsafe { view.superview() }.unwrap();
            let children = parent.subviews();
            let effect = children
                .iter()
                .find_map(|sibling| sibling.downcast::<NSVisualEffectView>().ok())
                .expect("native vibrancy must be behind the input view");
            assert_eq!(effect.alphaValue(), 1.0);
            assert_eq!(effect.layer().unwrap().cornerRadius(), 25.0);
            assert!(effect.layer().unwrap().masksToBounds());
            assert_eq!(effect.frame(), view.frame());
            assert!(
                children.indexOfObject(&effect) < children.indexOfObject(view),
                "native material must be ordered behind the OpenGL content"
            );
            assert!(!view.subviews().iter().any(|child| child.downcast::<NSVisualEffectView>().is_ok()));
            let hit = parent.hitTest(NSPoint::new(100.0, 30.0)).unwrap();
            assert_eq!(Retained::as_ptr(&hit), view as *const NSView);

            ui.invoke_focus_query();
            let text = NSString::from_str("a");
            for event_type in [NSEventType::KeyDown, NSEventType::KeyUp] {
                let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                    event_type,
                    NSPoint::new(30.0, 30.0),
                    NSEventModifierFlags::empty(),
                    0.0,
                    native_window.windowNumber(),
                    None,
                    &text,
                    &text,
                    false,
                    0,
                )
                .unwrap();
                native_window.sendEvent(&event);
            }
        });
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(150), move || {
            let ui = weak.upgrade().unwrap();
            assert_eq!(
                ui.get_query(),
                "a",
                "native key events must reach TextInput"
            );
            let snapshot = ui.window().take_snapshot().unwrap();
            let pixels = snapshot.as_slice();
            assert_eq!(pixels[0].a, 0, "the window corner must be transparent");
            let scale = ui.window().scale_factor();
            let corner_x = (10.0 * scale) as usize;
            let corner_y = scale as usize;
            assert_eq!(
                pixels[corner_y * snapshot.width() as usize + corner_x].a,
                0,
                "the enlarged 25px corner must be transparent"
            );
            let panel = pixels[(snapshot.height() as usize / 2) * snapshot.width() as usize
                + snapshot.width() as usize / 2];
            assert!((216..=218).contains(&panel.a), "panel opacity must be 85%");
            let dark_pixels: Vec<_> = pixels
                .iter()
                .enumerate()
                .filter(|(_, pixel)| pixel.a > 230 && pixel.r < 70 && pixel.g < 70 && pixel.b < 70)
                .map(|(index, _)| {
                    (
                        index % snapshot.width() as usize,
                        index / snapshot.width() as usize,
                    )
                })
                .collect();
            let left = dark_pixels
                .iter()
                .map(|(x, _)| *x)
                .min()
                .expect("input must use opaque dark text");
            let right = dark_pixels.iter().map(|(x, _)| *x).max().unwrap();
            let top = dark_pixels.iter().map(|(_, y)| *y).min().unwrap();
            let bottom = dark_pixels.iter().map(|(_, y)| *y).max().unwrap();
            assert!(
                left >= (28.0 * scale) as usize && left < (34.0 * scale) as usize,
                "text must start at the enlarged left margin"
            );
            assert!(
                right < (80.0 * scale) as usize,
                "input must remain left-aligned"
            );
            assert!(
                bottom - top + 1 >= (10.0 * scale) as usize,
                "22px input must render larger glyphs"
            );
            ui.window().with_winit_window(|window| {
                let handle = window.window_handle().unwrap();
                let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                    panic!("expected an AppKit window");
                };
                let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
                native_capture::assert_text_visible(view.window().unwrap().windowNumber());
            });

            ui.window().with_winit_window(|window| {
                let handle = window.window_handle().unwrap();
                let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                    panic!("expected an AppKit window");
                };
                let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
                let marked = NSString::from_str("zhong");
                let committed = NSString::from_str("中");
                unsafe {
                    let _: () = msg_send![
                        view,
                        setMarkedText: &*marked,
                        selectedRange: NSRange::new(5, 0),
                        replacementRange: NSRange::new(usize::MAX, 0)
                    ];
                    let _: () = msg_send![
                        view,
                        insertText: &*committed,
                        replacementRange: NSRange::new(usize::MAX, 0)
                    ];
                }
            });
            let weak = ui.as_weak();
            slint::Timer::single_shot(Duration::from_millis(150), move || {
                let ui = weak.upgrade().unwrap();
                assert_eq!(ui.get_query(), "a中", "IME commits must reach TextInput");
                ui.hide().unwrap();
                ui.set_query("".into());
                ui.show().unwrap();
                ui.set_notice("resize regression".into());
                ui.window().with_winit_window(|window| {
                    window.focus_window();
                    let handle = window.window_handle().unwrap();
                    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                        panic!("expected an AppKit window");
                    };
                    assert!(lunaseek_platform_macos::apply_vibrancy(
                        handle.ns_view.as_ptr()
                    ));
                    assert!(lunaseek_platform_macos::apply_vibrancy(
                        handle.ns_view.as_ptr()
                    ));
                    assert!(lunaseek_platform_macos::focus_input(
                        handle.ns_view.as_ptr()
                    ));
                });
                ui.invoke_focus_query();
                let weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(150), move || {
                    let ui = weak.upgrade().unwrap();
                    ui.window().with_winit_window(|window| {
                        let handle = window.window_handle().unwrap();
                        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                            panic!("expected an AppKit window");
                        };
                        let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
                        let parent = unsafe { view.superview() }.unwrap();
                        let children = parent.subviews();
                        assert_eq!(
                            children
                                .iter()
                                .filter_map(|view| view.downcast::<NSVisualEffectView>().ok())
                                .count(),
                            1,
                            "refreshing material must not add duplicate layers"
                        );
                        let effect = children
                            .iter()
                            .find_map(|sibling| sibling.downcast::<NSVisualEffectView>().ok())
                            .unwrap();
                        assert_eq!(effect.frame(), view.frame(), "material must resize with UI");
                        assert!(
                            children.indexOfObject(&effect) < children.indexOfObject(view),
                            "resized material must remain behind the OpenGL content"
                        );
                        assert_eq!(
                            Retained::as_ptr(&view.window().unwrap().contentView().unwrap()),
                            view as *const NSView,
                            "resizing must preserve winit's contentView"
                        );
                        assert_eq!(view.layer().unwrap().cornerRadius(), 25.0);
                        assert_eq!(effect.layer().unwrap().cornerRadius(), 25.0);
                        native_capture::assert_text_visible(view.window().unwrap().windowNumber());
                    });
                    ui.window()
                        .dispatch_event(slint::platform::WindowEvent::KeyPressed {
                            text: "b".into(),
                        });
                    ui.window()
                        .dispatch_event(slint::platform::WindowEvent::KeyReleased {
                            text: "b".into(),
                        });
                    assert_eq!(ui.get_query(), "b", "reopened input must retain focus");
                    *worker.borrow_mut() = Some(app::verify_live_index_updates(&ui));
                });
            });
        });
    });
    slint::run_event_loop_until_quit().unwrap();
    index_worker.borrow_mut().take().unwrap().join().unwrap();
    println!(
        "macOS native input, IME, reopening, resizing, vibrancy, corners, transparency, live index updates, app icons and cached typing passed"
    );
}
