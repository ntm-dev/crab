use crate::{
    MacDisplay, TISCopyCurrentKeyboardInputSource, TISGetInputSourceProperty, WindowFrameSource,
    display::display_id_of,
    events::{
        key_to_native, modifiers_from_native, modifiers_to_native, platform_input_from_native,
    },
    instance_variable, kTISPropertyInputSourceIsASCIICapable, kTISPropertyInputSourceType,
    kTISTypeKeyboardInputMode,
    pasteboard::file_paths,
    renderer,
    window_appearance::window_appearance_from_native,
};
#[cfg(any(test, feature = "test-support"))]
use anyhow::Result;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use gpui::{
    AnyWindowHandle, BackgroundExecutor, Bounds, Capslock, CursorStyle, ExternalDragPayload,
    ExternalPaths, FileDropEvent, ForegroundExecutor, KeyDownEvent, Keystroke, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    NativeMenuItem, Pixels, PlatformAtlas, PlatformDisplay, PlatformInput, PlatformInputHandler,
    PlatformWindow, Point, PromptButton, PromptLevel, RequestFrameOptions, SharedString, Size,
    SystemWindowTab, Task, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowControlArea, WindowKind, WindowParams, point, px, size,
};
#[cfg(any(test, feature = "test-support"))]
use image::RgbaImage;

use core_foundation::base::{CFRelease, CFTypeRef};
use core_foundation_sys::base::CFEqual;
use core_foundation_sys::number::{CFBooleanGetValue, CFBooleanRef};
use core_foundation_sys::runloop::{
    CFRunLoopGetMain, CFRunLoopRef, CFRunLoopWakeUp, kCFRunLoopDefaultMode,
};
use core_graphics::display::CGMainDisplayID;
use ctor::ctor;
use futures::channel::oneshot;
use gpui_util::ResultExt;
use objc2::{
    AnyThread, MainThreadMarker, MainThreadOnly, Message, class, msg_send,
    rc::{Allocated, Retained, autoreleasepool},
    runtime::{
        AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, NSObjectProtocol as _,
        ProtocolObject, Sel,
    },
    sel,
};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSAppearanceCustomization as _, NSApplication,
    NSApplicationPresentationOptions, NSAutoresizingMaskOptions, NSBackingStoreType, NSBeep,
    NSButton, NSColor, NSControlStateValueOn, NSCursor, NSDragOperation, NSDraggingContext,
    NSDraggingImageComponent, NSDraggingImageComponentIconKey, NSDraggingInfo, NSDraggingItem,
    NSEvent, NSEventModifierFlags, NSEventType, NSFloatingWindowLevel, NSFontWeightRegular,
    NSImage, NSImageScaling, NSImageSymbolConfiguration, NSImageSymbolScale, NSImageView, NSMenu,
    NSMenuItem, NSNormalWindowLevel, NSPasteboardTypeFileURL, NSPopUpMenuWindowLevel,
    NSRequestUserAttentionType, NSScreen, NSTextInputContext, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSViewController, NSViewLayerContentsRedrawPolicy,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindow, NSWindowAnimationBehavior, NSWindowButton, NSWindowCollectionBehavior,
    NSWindowOcclusionState, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTitleVisibility,
    NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSData, NSDictionary, NSError, NSInteger,
    NSKeyedArchiver, NSKeyedUnarchiver, NSNotFound, NSNumber, NSOperatingSystemVersion, NSPoint,
    NSProcessInfo, NSRange, NSRect, NSSize, NSString, NSURL, NSUserDefaults,
};
use objc2_quartz_core::CALayer;
use parking_lot::Mutex;
use raw_window_handle as rwh;
use std::{
    cell::Cell,
    ffi::{CStr, c_void},
    mem,
    ops::Range,
    ptr::{self, NonNull},
    rc::Rc,
    sync::{
        Arc, Once, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const WINDOW_STATE_IVAR: &CStr = c"windowState";

static RESTORES_WORKSPACE_AT_LAUNCH_DEFAULT: Once = Once::new();

static mut WINDOW_CLASS: *const AnyClass = ptr::null();
static mut PANEL_CLASS: *const AnyClass = ptr::null();
static mut VIEW_CLASS: *const AnyClass = ptr::null();
static mut BLURRED_VIEW_CLASS: *const AnyClass = ptr::null();
static mut WINDOW_STATE_ARCHIVER_DELEGATE_CLASS: *const AnyClass = ptr::null();
static mut WINDOW_STATE_UNARCHIVER_CLASS: *const AnyClass = ptr::null();
static mut CONTEXT_MENU_TARGET_CLASS: *const AnyClass = ptr::null();
const CONTEXT_MENU_SELECTION_IVAR: &CStr = c"selection";

unsafe extern "C" {
    fn CFRunLoopPerformBlock(
        run_loop: CFRunLoopRef,
        mode: CFTypeRef,
        block: &block2::DynBlock<dyn Fn()>,
    );
}

#[derive(PartialEq)]
pub enum UserTabbingPreference {
    Never,
    Always,
    InFullScreen,
}

fn find_image_view(view: Retained<NSView>) -> Option<Retained<NSImageView>> {
    match view.downcast::<NSImageView>() {
        Ok(image_view) => Some(image_view),
        Err(view) => view.subviews().iter().find_map(find_image_view),
    }
}

fn center_alert_icon(alert: &NSAlert, icon: &NSImage) {
    alert.layout();
    let Some(image_view) = alert.window().contentView().and_then(find_image_view) else {
        return;
    };
    // SAFETY: The view is alive, and so is the one it is in.
    let Some(parent) = (unsafe { image_view.superview() }) else {
        return;
    };
    let side = 64.0f64;
    let centered = NSImageView::initWithFrame(
        alert.mtm().alloc(),
        NSRect::new(NSPoint::ZERO, NSSize::new(side, side)),
    );
    centered.setImage(Some(icon));
    centered.setImageScaling(NSImageScaling::ScaleNone);
    centered.setTranslatesAutoresizingMaskIntoConstraints(false);
    parent.addSubview(&centered);

    for constraint in [
        centered
            .centerXAnchor()
            .constraintEqualToAnchor(&parent.centerXAnchor()),
        centered
            .centerYAnchor()
            .constraintEqualToAnchor(&image_view.centerYAnchor()),
        centered.widthAnchor().constraintEqualToConstant(side),
        centered.heightAnchor().constraintEqualToConstant(side),
    ] {
        constraint.setActive(true);
    }
}

fn set_warning_icon(alert: &NSAlert, critical: bool) -> Option<Retained<NSImage>> {
    let symbol = if critical {
        "xmark.octagon.fill"
    } else {
        "exclamationmark.triangle.fill"
    };
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(symbol),
        None,
    )?;
    let accent = if critical {
        NSColor::systemRedColor()
    } else {
        NSColor::systemYellowColor()
    };
    let palette = NSImageSymbolConfiguration::configurationWithPaletteColors(
        &NSArray::from_retained_slice(&[NSColor::whiteColor(), accent]),
    );
    let configuration = NSImageSymbolConfiguration::configurationWithPointSize_weight_scale(
        48.,
        // SAFETY: This is a constant that AppKit sets before any of our code runs.
        unsafe { NSFontWeightRegular },
        NSImageSymbolScale::Large,
    )
    .configurationByApplyingConfiguration(&palette);
    let configured = image.imageWithSymbolConfiguration(&configuration)?;

    let symbol_size = configured.size();
    let side = 64.0f64;
    let fit = (side * 0.9 / symbol_size.width.max(symbol_size.height)).min(1.0);
    let width = symbol_size.width * fit;
    let height = symbol_size.height * fit;
    let draw_symbol = RcBlock::new(move |_: NSRect| {
        configured.drawInRect(NSRect::new(
            NSPoint::new((side - width) / 2.0, (side - height) / 2.0),
            NSSize::new(width, height),
        ));
        Bool::YES
    });
    let canvas =
        NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), false, &draw_symbol);

    let blank = NSImage::initWithSize(NSImage::alloc(), NSSize::new(side, side));
    // SAFETY: The icon is an image.
    unsafe { alert.setIcon(Some(&blank)) };
    Some(canvas)
}

#[ctor(unsafe)]
unsafe fn build_classes() {
    unsafe {
        WINDOW_CLASS = build_window_class(c"GPUIWindow", class!(NSWindow));
        PANEL_CLASS = build_window_class(c"GPUIPanel", class!(NSPanel));
        VIEW_CLASS = {
            let mut decl = ClassBuilder::new(c"GPUIView", class!(NSView)).unwrap();
            decl.add_ivar::<*mut c_void>(WINDOW_STATE_IVAR);
            decl.add_method(sel!(dealloc), dealloc_view as extern "C" fn(_, _));

            decl.add_method(
                sel!(performKeyEquivalent:),
                handle_key_equivalent as extern "C" fn(_, _, _) -> Bool,
            );
            decl.add_method(sel!(keyDown:), handle_key_down as extern "C" fn(_, _, _));
            decl.add_method(sel!(keyUp:), handle_key_up as extern "C" fn(_, _, _));
            decl.add_method(
                sel!(mouseDown:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(sel!(mouseUp:), handle_view_event as extern "C" fn(_, _, _));
            decl.add_method(
                sel!(rightMouseDown:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(rightMouseUp:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(otherMouseDown:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(otherMouseUp:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(mouseMoved:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(resetCursorRects),
                reset_cursor_rects as extern "C" fn(_, _),
            );
            decl.add_method(
                sel!(pressureChangeWithEvent:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(mouseExited:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(magnifyWithEvent:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(mouseDragged:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(rightMouseDragged:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(otherMouseDragged:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(scrollWheel:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(swipeWithEvent:),
                handle_view_event as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(flagsChanged:),
                handle_view_event as extern "C" fn(_, _, _),
            );

            decl.add_method(
                sel!(makeBackingLayer),
                make_backing_layer as extern "C" fn(_, _) -> _,
            );

            decl.add_protocol(AnyProtocol::get(c"CALayerDelegate").unwrap());
            decl.add_method(
                sel!(viewDidChangeBackingProperties),
                view_did_change_backing_properties as extern "C" fn(_, _),
            );
            decl.add_method(
                sel!(setFrameSize:),
                set_frame_size as extern "C" fn(_, _, _),
            );
            decl.add_method(sel!(displayLayer:), display_layer as extern "C" fn(_, _, _));

            decl.add_protocol(AnyProtocol::get(c"NSTextInputClient").unwrap());
            decl.add_method(
                sel!(validAttributesForMarkedText),
                valid_attributes_for_marked_text as extern "C" fn(_, _) -> _,
            );
            decl.add_method(
                sel!(hasMarkedText),
                has_marked_text as extern "C" fn(_, _) -> Bool,
            );
            decl.add_method(
                sel!(markedRange),
                marked_range as extern "C" fn(_, _) -> NSRange,
            );
            decl.add_method(
                sel!(selectedRange),
                selected_range as extern "C" fn(_, _) -> NSRange,
            );
            decl.add_method(
                sel!(firstRectForCharacterRange:actualRange:),
                first_rect_for_character_range as extern "C" fn(_, _, _, _) -> _,
            );
            decl.add_method(
                sel!(insertText:replacementRange:),
                insert_text as extern "C" fn(_, _, _, _),
            );
            decl.add_method(
                sel!(setMarkedText:selectedRange:replacementRange:),
                set_marked_text as extern "C" fn(_, _, _, _, _),
            );
            decl.add_method(sel!(unmarkText), unmark_text as extern "C" fn(_, _));
            decl.add_method(
                sel!(attributedSubstringForProposedRange:actualRange:),
                attributed_substring_for_proposed_range as extern "C" fn(_, _, _, _) -> _,
            );
            decl.add_method(
                sel!(viewDidChangeEffectiveAppearance),
                view_did_change_effective_appearance as extern "C" fn(_, _),
            );

            // Suppress beep on keystrokes with modifier keys.
            decl.add_method(
                sel!(doCommandBySelector:),
                do_command_by_selector as extern "C" fn(_, _, _),
            );

            decl.add_method(
                sel!(acceptsFirstMouse:),
                accepts_first_mouse as extern "C" fn(_, _, _) -> Bool,
            );

            decl.add_method(
                sel!(_opaqueRectForWindowMoveWhenInTitlebar),
                opaque_rect_for_window_move_when_in_titlebar as extern "C" fn(_, _) -> NSRect,
            );

            decl.add_method(
                sel!(characterIndexForPoint:),
                character_index_for_point as extern "C" fn(_, _, _) -> _,
            );
            decl.register()
        };
        BLURRED_VIEW_CLASS = {
            let mut decl = ClassBuilder::new(c"BlurredView", class!(NSVisualEffectView)).unwrap();
            decl.add_method(
                sel!(initWithFrame:),
                blurred_view_init_with_frame as extern "C" fn(_, _, _) -> _,
            );
            decl.add_method(
                sel!(updateLayer),
                blurred_view_update_layer as extern "C" fn(_, _),
            );
            decl.register()
        };
        WINDOW_STATE_ARCHIVER_DELEGATE_CLASS = {
            let mut decl =
                ClassBuilder::new(c"GPUIWindowStateArchiverDelegate", class!(NSObject)).unwrap();
            decl.add_method(
                sel!(archiver:willEncodeObject:),
                window_state_archiver_will_encode_object as extern "C" fn(_, _, _, _) -> _,
            );
            decl.register()
        };
        WINDOW_STATE_UNARCHIVER_CLASS = {
            let mut decl =
                ClassBuilder::new(c"GPUIWindowStateKeyedUnarchiver", class!(NSKeyedUnarchiver))
                    .unwrap();
            decl.add_method(
                sel!(_windowRestorationOptions),
                window_state_unarchiver_restoration_options as extern "C" fn(_, _) -> _,
            );
            decl.register()
        };
        CONTEXT_MENU_TARGET_CLASS = {
            let mut decl = ClassBuilder::new(c"GPUIContextMenuTarget", class!(NSObject)).unwrap();
            decl.add_ivar::<NSInteger>(CONTEXT_MENU_SELECTION_IVAR);
            decl.add_method(
                sel!(selectContextMenuItem:),
                select_context_menu_item as extern "C" fn(_, _, _),
            );
            decl.register()
        };
    }
}

extern "C" fn select_context_menu_item(this: &AnyObject, _: Sel, sender: &NSMenuItem) {
    // SAFETY: `this` is an instance of CONTEXT_MENU_TARGET_CLASS, which has the variable. It is
    // only used on the main thread.
    unsafe {
        *instance_variable::<NSInteger>(this, CONTEXT_MENU_SELECTION_IVAR) = sender.tag();
    }
}

unsafe fn perform_on_main_run_loop(block: &block2::DynBlock<dyn Fn()>) {
    unsafe {
        let run_loop = CFRunLoopGetMain();
        CFRunLoopPerformBlock(run_loop, kCFRunLoopDefaultMode as CFTypeRef, block);
        CFRunLoopWakeUp(run_loop);
    }
}

fn build_native_context_menu(
    items: &[NativeMenuItem],
    target: &AnyObject,
    marker: MainThreadMarker,
) -> Retained<NSMenu> {
    let new_item = |label: &str, key: &str| {
        // SAFETY: The selector is the one of the target's, which takes the menu item.
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                marker.alloc(),
                &NSString::from_str(label),
                Some(sel!(selectContextMenuItem:)),
                &NSString::from_str(key),
            )
        }
    };

    let menu = NSMenu::new(marker);
    menu.setAutoenablesItems(false);
    for item in items {
        let native_item = match item {
            NativeMenuItem::Separator => NSMenuItem::separatorItem(marker),
            NativeMenuItem::Header(label) => {
                let native_item = new_item(label, "");
                native_item.setEnabled(false);
                native_item
            }
            NativeMenuItem::Action {
                id,
                label,
                keystrokes,
                checked,
                enabled,
            } => {
                let keystroke = keystrokes.first();
                let key = keystroke
                    .map(|keystroke| key_to_native(keystroke.key()))
                    .unwrap_or_default();
                let native_item = new_item(label, &key);
                if let Some(keystroke) = keystroke {
                    if is_macos_version_at_least(12, 0) {
                        native_item.setAllowsAutomaticKeyEquivalentLocalization(false);
                    }
                    native_item
                        .setKeyEquivalentModifierMask(modifiers_to_native(keystroke.modifiers()));
                }
                // SAFETY: The target has a method for the item's selector, and outlives the menu.
                unsafe { native_item.setTarget(Some(target)) };
                native_item.setTag(*id as NSInteger);
                native_item.setEnabled(*enabled);
                if *checked {
                    native_item.setState(NSControlStateValueOn);
                }
                native_item
            }
            NativeMenuItem::Submenu { label, items } => {
                let native_item = NSMenuItem::new(marker);
                native_item.setTitle(&NSString::from_str(label));
                native_item.setSubmenu(Some(&build_native_context_menu(items, target, marker)));
                native_item.setEnabled(!items.is_empty());
                native_item
            }
        };
        menu.addItem(&native_item);
    }
    menu
}

fn pop_up_native_context_menu(
    native_view: &NSView,
    position: Point<Pixels>,
    items: &[NativeMenuItem],
    done_tx: oneshot::Sender<Option<usize>>,
) {
    // SAFETY: The class is registered before `main`, and has the variable.
    let target = unsafe {
        let class: &AnyClass = &*CONTEXT_MENU_TARGET_CLASS;
        let target: Retained<AnyObject> = msg_send![class, new];
        *instance_variable::<NSInteger>(&target, CONTEXT_MENU_SELECTION_IVAR) = -1;
        target
    };
    autoreleasepool(|_| {
        let menu = build_native_context_menu(items, &target, native_view.mtm());
        let view_height = native_view.frame().size.height;
        let mut location = NSPoint::new(
            position.x.as_f32() as f64,
            view_height - position.y.as_f32() as f64,
        );
        let native_window = native_view.window();
        if let Some((native_window, screen)) =
            native_window.and_then(|window| Some((window.clone(), window.screen()?)))
        {
            let visible = screen.visibleFrame();
            let window_point = native_view.convertPoint_toView(location, None);
            let screen_rect =
                native_window.convertRectToScreen(NSRect::new(window_point, NSSize::ZERO));
            let top = screen_rect.origin.y;
            let overflow = visible.origin.y - (top - menu.size().height);
            if overflow > 0. {
                let room_above = (visible.origin.y + visible.size.height - top).max(0.);
                location.y += overflow.min(room_above);
            }
        }
        menu.popUpMenuPositioningItem_atLocation_inView(None, location, Some(native_view));
    });

    let done_tx = Cell::new(Some(done_tx));
    let finish = RcBlock::new(move || {
        let Some(done_tx) = done_tx.take() else {
            return;
        };
        // SAFETY: The target is an instance of the class above.
        let selection =
            unsafe { *instance_variable::<NSInteger>(&target, CONTEXT_MENU_SELECTION_IVAR) };
        done_tx.send(usize::try_from(selection).ok()).ok();
    });
    unsafe { perform_on_main_run_loop(&finish) };
}

// NSKeyedArchiverDelegate callback that skips objects which don't adopt `NSSecureCoding`
// (the window itself and its NSView hierarchy), so encoding the window's restorable state
// succeeds. AppKit still encodes the window frame and its persistent window-management
// identifier, which is what the Space restoration on relaunch keys off.
extern "C" fn window_state_archiver_will_encode_object(
    _this: &AnyObject,
    _sel: Sel,
    _archiver: *mut AnyObject,
    object: *mut AnyObject,
) -> *mut AnyObject {
    // SAFETY: `object` is nil or whatever AppKit hands the delegate during archiving; we only
    // look at its class, which is safe for any Objective-C object.
    let is_view_or_window = unsafe { object.as_ref() }.is_some_and(|object| {
        object.downcast_ref::<NSView>().is_some() || object.downcast_ref::<NSWindow>().is_some()
    });
    if is_view_or_window {
        ptr::null_mut()
    } else {
        object
    }
}

// Override of the private `_windowRestorationOptions` on our NSKeyedUnarchiver subclass.
// Returning a default-initialized `NSWindowRestorationOptions` tells AppKit to restore the
// window to its original Space. This is the macOS 15+ path (FB15644170: the
// `NSWindowRestoresWorkspaceAtLaunch` user default no longer works there).
extern "C" fn window_state_unarchiver_restoration_options(
    _this: &AnyObject,
    _sel: Sel,
) -> *mut AnyObject {
    if !is_macos_version_at_least(15, 0) {
        return ptr::null_mut();
    }
    // SAFETY: we look the class up by name and only send it `new`, which has the standard
    // signature. Returning `nil` when the class is absent is valid.
    AnyClass::get(c"NSWindowRestorationOptions").map_or(ptr::null_mut(), |class| {
        let options: Retained<AnyObject> = unsafe { msg_send![class, new] };
        Retained::autorelease_ptr(options)
    })
}

pub(crate) fn convert_mouse_position(position: NSPoint, window_height: Pixels) -> Point<Pixels> {
    point(
        px(position.x as f32),
        // macOS screen coordinates are relative to bottom left
        window_height - px(position.y as f32),
    )
}

/// Stores the cursor style on the active GPUI window and invalidates its cursor rects.
///
/// # Safety
///
/// This function is not thread safe. Callers must ensure this is called on the AppKit main
/// thread because it reads the active AppKit window and updates GPUI window state associated
/// with Objective-C objects.
pub(crate) unsafe fn set_active_window_cursor_style(style: CursorStyle) {
    // SAFETY: The caller guarantees AppKit main-thread access.
    let app = NSApplication::sharedApplication(unsafe { MainThreadMarker::new_unchecked() });
    let Some(active_window) = app
        .keyWindow()
        .filter(|window| is_gpui_window(window))
        .or_else(|| app.mainWindow().filter(|window| is_gpui_window(window)))
    else {
        return;
    };

    // SAFETY: `is_gpui_window` ensures the window has our WINDOW_STATE_IVAR before reading it.
    let window_state = unsafe { get_window_state(&active_window) };
    let mut window_state = window_state.lock();
    if window_state.cursor_style != style {
        window_state.cursor_style = style;
        window_state
            .native_window()
            .invalidateCursorRectsForView(window_state.native_view());
    }
}

unsafe fn build_window_class(name: &CStr, superclass: &AnyClass) -> *const AnyClass {
    unsafe {
        let mut decl = ClassBuilder::new(name, superclass).unwrap();
        decl.add_ivar::<*mut c_void>(WINDOW_STATE_IVAR);
        decl.add_method(sel!(dealloc), dealloc_window as extern "C" fn(_, _));

        decl.add_method(
            sel!(canBecomeMainWindow),
            yes as extern "C" fn(_, _) -> Bool,
        );
        decl.add_method(sel!(canBecomeKeyWindow), yes as extern "C" fn(_, _) -> Bool);
        decl.add_method(
            sel!(windowDidResize:),
            window_did_resize as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowDidChangeOcclusionState:),
            window_did_change_occlusion_state as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowWillEnterFullScreen:),
            window_will_enter_fullscreen as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowWillExitFullScreen:),
            window_will_exit_fullscreen as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowDidFailToExitFullScreen:),
            window_did_fail_to_exit_fullscreen as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowDidExitFullScreen:),
            window_did_exit_fullscreen as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowDidMove:),
            window_did_move as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowDidChangeScreen:),
            window_did_change_screen as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowDidBecomeKey:),
            window_did_change_key_status as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowDidResignKey:),
            window_did_change_key_status as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(windowShouldClose:),
            window_should_close as extern "C" fn(_, _, _) -> Bool,
        );

        decl.add_method(sel!(close), close_window as extern "C" fn(_, _));

        decl.add_method(
            sel!(draggingEntered:),
            dragging_entered as extern "C" fn(_, _, _) -> _,
        );
        decl.add_method(
            sel!(draggingUpdated:),
            dragging_updated as extern "C" fn(_, _, _) -> _,
        );
        decl.add_method(
            sel!(draggingExited:),
            dragging_exited as extern "C" fn(_, _, _),
        );
        decl.add_method(
            sel!(performDragOperation:),
            perform_drag_operation as extern "C" fn(_, _, _) -> Bool,
        );
        decl.add_method(
            sel!(concludeDragOperation:),
            conclude_drag_operation as extern "C" fn(_, _, _),
        );

        decl.add_protocol(AnyProtocol::get(c"NSDraggingSource").unwrap());
        decl.add_method(
            sel!(draggingSession:sourceOperationMaskForDraggingContext:),
            dragging_session_source_operation_mask as extern "C" fn(_, _, _, _) -> _,
        );
        decl.add_method(
            sel!(draggingSession:endedAtPoint:operation:),
            dragging_session_ended as extern "C" fn(_, _, _, _, _),
        );

        decl.add_method(
            sel!(addTitlebarAccessoryViewController:),
            add_titlebar_accessory_view_controller as extern "C" fn(_, _, _),
        );

        decl.add_method(
            sel!(moveTabToNewWindow:),
            move_tab_to_new_window as extern "C" fn(_, _, _),
        );

        decl.add_method(
            sel!(mergeAllWindows:),
            merge_all_windows as extern "C" fn(_, _, _),
        );

        decl.add_method(
            sel!(selectNextTab:),
            select_next_tab as extern "C" fn(_, _, _),
        );

        decl.add_method(
            sel!(selectPreviousTab:),
            select_previous_tab as extern "C" fn(_, _, _),
        );

        decl.add_method(
            sel!(toggleTabBar:),
            toggle_tab_bar as extern "C" fn(_, _, _),
        );

        decl.register()
    }
}

#[derive(Clone, Copy)]
struct TrafficLightFrames {
    titlebar: NSRect,
    close: NSRect,
    minimize: NSRect,
    zoom: NSRect,
}

struct TrafficLightButtons {
    close: Retained<NSButton>,
    minimize: Retained<NSButton>,
    zoom: Retained<NSButton>,
}

// State captured when entering simple (borderless) fullscreen, used to restore
// the window on exit.
struct SimpleFullscreenState {
    frame: NSRect,
    bounds: Bounds<Pixels>,
    style_mask: NSWindowStyleMask,
}

enum SimpleFullscreenPlan {
    Enter { screen_frame: NSRect },
    Exit(SimpleFullscreenState),
}

struct SimpleFullscreenAppState {
    window_count: usize,
    saved_presentation_options: NSApplicationPresentationOptions,
}

static SIMPLE_FULLSCREEN_APP_STATE: Mutex<Option<SimpleFullscreenAppState>> = Mutex::new(None);

fn push_simple_fullscreen_presentation_options(marker: MainThreadMarker) {
    let mut app_state = SIMPLE_FULLSCREEN_APP_STATE.lock();
    match app_state.as_mut() {
        Some(app_state) => app_state.window_count += 1,
        None => {
            let app = NSApplication::sharedApplication(marker);
            let saved_presentation_options = app.presentationOptions();
            app.setPresentationOptions(
                NSApplicationPresentationOptions::AutoHideDock
                    | NSApplicationPresentationOptions::AutoHideMenuBar,
            );
            *app_state = Some(SimpleFullscreenAppState {
                window_count: 1,
                saved_presentation_options,
            });
        }
    }
}

fn pop_simple_fullscreen_presentation_options(marker: MainThreadMarker) {
    let mut app_state = SIMPLE_FULLSCREEN_APP_STATE.lock();
    if let Some(state) = app_state.as_mut() {
        state.window_count = state.window_count.saturating_sub(1);
        if state.window_count == 0 {
            NSApplication::sharedApplication(marker)
                .setPresentationOptions(state.saved_presentation_options);
            *app_state = None;
        }
    }
}

fn apply_simple_fullscreen_plan(
    native_window: &NSWindow,
    native_view: &NSView,
    plan: SimpleFullscreenPlan,
) {
    match plan {
        SimpleFullscreenPlan::Exit(saved) => {
            pop_simple_fullscreen_presentation_options(native_window.mtm());
            native_window.setStyleMask(saved.style_mask);
            native_window.setFrame_display(saved.frame, true);
        }
        SimpleFullscreenPlan::Enter { screen_frame } => {
            push_simple_fullscreen_presentation_options(native_window.mtm());
            native_window.setStyleMask(NSWindowStyleMask::Borderless);
            native_window.setFrame_display(screen_frame, true);
        }
    }

    // Changing the style mask makes AppKit resign the window's key status and
    // first responder, so keyboard input stops reaching the editor. Re-make the
    // window key and restore the GPUI view as first responder.
    native_window.makeKeyAndOrderFront(None);
    native_window.makeFirstResponder(Some(native_view));
}

struct MacWindowState {
    handle: AnyWindowHandle,
    foreground_executor: ForegroundExecutor,
    background_executor: BackgroundExecutor,
    // The window holds this state, so neither of these can be retained from here: the window is
    // released when the `MacWindow` is dropped, and the view belongs to the window.
    native_window: NonNull<NSWindow>,
    native_view: NonNull<NSView>,
    blurred_view: Option<Retained<NSView>>,
    background_appearance: WindowBackgroundAppearance,
    cursor_style: CursorStyle,
    cursor_visible: Arc<AtomicBool>,
    frame_source: Option<WindowFrameSource>,
    frame_requested: Arc<AtomicBool>,
    frame_requests_paused: bool,
    idle_trim_task: Option<Task<()>>,
    renderer: renderer::Renderer,
    request_frame_callback: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    event_callback: Option<Box<dyn FnMut(PlatformInput) -> gpui::DispatchEventResult>>,
    activate_callback: Option<Box<dyn FnMut(bool)>>,
    resize_callback: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    moved_callback: Option<Box<dyn FnMut()>>,
    should_close_callback: Option<Box<dyn FnMut() -> bool>>,
    close_callback: Option<Box<dyn FnOnce()>>,
    appearance_changed_callback: Option<Box<dyn FnMut()>>,
    input_handler: Option<PlatformInputHandler>,
    last_key_equivalent: Option<KeyDownEvent>,
    last_left_mouse_down_event: Option<Retained<NSEvent>>,
    synthetic_drag_counter: usize,
    traffic_light_position: Option<Point<Pixels>>,
    traffic_light_frames: Option<TrafficLightFrames>,
    pre_fullscreen_traffic_light_frames: Option<TrafficLightFrames>,
    transparent_titlebar: bool,
    previous_modifiers_changed_event: Option<PlatformInput>,
    keystroke_for_do_command: Option<Keystroke>,
    do_command_handled: Option<bool>,
    external_files_dragged: bool,
    // Whether the next left-mouse click is also the focusing click.
    first_mouse: bool,
    // When true, the whole content view is reported as app-owned titlebar content via
    // `_opaqueRectForWindowMoveWhenInTitlebar`, so AppKit does not drag the window from
    // the titlebar or delay titlebar clicks (a delay first observed on macOS 27). Such
    // windows draw their own titlebar and move the window via `start_window_move`.
    app_owns_titlebar_drag: bool,
    fullscreen_restore_bounds: Bounds<Pixels>,
    is_exiting_fullscreen: bool,
    simple_fullscreen_state: Option<SimpleFullscreenState>,
    move_tab_to_new_window_callback: Option<Box<dyn FnMut()>>,
    merge_all_windows_callback: Option<Box<dyn FnMut()>>,
    select_next_tab_callback: Option<Box<dyn FnMut()>>,
    select_previous_tab_callback: Option<Box<dyn FnMut()>>,
    toggle_tab_bar_callback: Option<Box<dyn FnMut()>>,
    activated_least_once: bool,
    closed: Arc<AtomicBool>,
    accesskit_adapter: Option<accesskit_macos::SubclassingAdapter>,
    // The parent window if this window is a sheet (Dialog kind)
    sheet_parent: Option<Retained<NSWindow>>,
}

impl MacWindowState {
    fn move_traffic_light(&mut self) {
        if let Some(traffic_light_position) = self.traffic_light_position {
            if self.is_fullscreen() && !self.is_exiting_fullscreen {
                self.restore_traffic_light();
                return;
            }

            if self.traffic_light_frames.is_none() {
                self.traffic_light_frames = self.capture_traffic_light_frames();
            }

            let window_height = Pixels::from(self.native_window().frame().size.height);
            if self.traffic_light_frames.is_some() {
                // AppKit can recreate standard buttons, so fetch the live views for each layout pass.
                let Some(buttons) = self.traffic_light_buttons() else {
                    return;
                };
                let Some(titlebar_container) = Self::titlebar_container(&buttons.close) else {
                    return;
                };

                let close_frame = buttons.close.frame();
                let minimize_frame = buttons.minimize.frame();
                let button_width = Pixels::from(close_frame.size.width);
                let button_height = Pixels::from(close_frame.size.height);
                let button_padding = Pixels::from(
                    minimize_frame.origin.x - close_frame.origin.x - close_frame.size.width,
                );
                let container_height =
                    button_height + traffic_light_position.y + traffic_light_position.y;

                let mut titlebar_frame = titlebar_container.frame();
                titlebar_frame.size.height = container_height.to_f64();
                titlebar_frame.origin.y = (window_height - container_height).to_f64();

                let minimize_x = traffic_light_position.x + button_width + button_padding;
                let zoom_x = minimize_x + button_width + button_padding;

                titlebar_container.setFrame(titlebar_frame);
                buttons.close.setFrameOrigin(NSPoint::new(
                    traffic_light_position.x.to_f64(),
                    traffic_light_position.y.to_f64(),
                ));
                buttons.minimize.setFrameOrigin(NSPoint::new(
                    minimize_x.to_f64(),
                    traffic_light_position.y.to_f64(),
                ));
                buttons.zoom.setFrameOrigin(NSPoint::new(
                    zoom_x.to_f64(),
                    traffic_light_position.y.to_f64(),
                ));

                titlebar_container.updateTrackingAreas();
                buttons.close.updateTrackingAreas();
                buttons.minimize.updateTrackingAreas();
                buttons.zoom.updateTrackingAreas();
            }
        }
    }

    fn capture_traffic_light_frames(&self) -> Option<TrafficLightFrames> {
        let buttons = self.traffic_light_buttons()?;
        let titlebar_container = Self::titlebar_container(&buttons.close)?;

        Some(TrafficLightFrames {
            titlebar: titlebar_container.frame(),
            close: buttons.close.frame(),
            minimize: buttons.minimize.frame(),
            zoom: buttons.zoom.frame(),
        })
    }

    fn native_window(&self) -> &NSWindow {
        // SAFETY: `MacWindow::open` initializes `self.native_window` with the AppKit
        // window for this state, which stays alive until the `MacWindow` is dropped.
        unsafe { self.native_window.as_ref() }
    }

    fn native_view(&self) -> &NSView {
        // SAFETY: `MacWindow::open` puts the view in the content view of the window, which keeps
        // it alive for as long as the window is.
        unsafe { self.native_view.as_ref() }
    }

    fn traffic_light_buttons(&self) -> Option<TrafficLightButtons> {
        let window = self.native_window();
        Some(TrafficLightButtons {
            close: window.standardWindowButton(NSWindowButton::CloseButton)?,
            minimize: window.standardWindowButton(NSWindowButton::MiniaturizeButton)?,
            zoom: window.standardWindowButton(NSWindowButton::ZoomButton)?,
        })
    }

    fn titlebar_container(close_button: &NSButton) -> Option<Retained<NSView>> {
        // SAFETY: `close_button` comes from AppKit's `standardWindowButton(_:)`.
        // Although `superview` is unsafe, objc2 returns each result as `Retained<NSView>`.
        unsafe {
            let button_container = close_button.superview()?;
            button_container.superview()
        }
    }

    fn restore_traffic_light(&mut self) {
        if let Some(frames) = self.traffic_light_frames.take() {
            let Some(buttons) = self.traffic_light_buttons() else {
                return;
            };
            let Some(titlebar_container) = Self::titlebar_container(&buttons.close) else {
                return;
            };

            buttons.close.setFrame(frames.close);
            buttons.minimize.setFrame(frames.minimize);
            buttons.zoom.setFrame(frames.zoom);
            titlebar_container.setFrame(frames.titlebar);

            titlebar_container.updateTrackingAreas();
            buttons.close.updateTrackingAreas();
            buttons.minimize.updateTrackingAreas();
            buttons.zoom.updateTrackingAreas();
        }
    }

    fn start_display_link(&mut self) {
        self.stop_display_link();
        self.frame_requests_paused = false;
        if !self
            .native_window()
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible)
        {
            // The occlusion handler restarts the link, so invalidations need not retry.
            self.frame_requested.store(true, Ordering::Release);
            return;
        }
        let screen = self.native_window().screen();
        let Some(display_id) = screen.and_then(|screen| display_id_of(&screen)) else {
            // AppKit can temporarily report no screen while displays are being reconfigured.
            return;
        };
        let data = self.native_view.as_ptr() as *mut c_void;
        self.frame_source
            .get_or_insert_with(|| WindowFrameSource::new(data, step, self.frame_requested.clone()))
            .start(display_id)
            .log_err();
    }

    fn stop_display_link(&mut self) {
        // Cleared even without a source so a start without a screen stays retryable.
        self.frame_requested.store(false, Ordering::Release);
        if let Some(frame_source) = self.frame_source.as_mut() {
            frame_source.stop();
        }
    }

    fn is_maximized(&self) -> bool {
        self.native_window().screen().is_some_and(|screen| {
            let NSSize { width, height } = screen.visibleFrame().size;
            self.bounds().size == size(width.into(), height.into())
        })
    }

    fn is_fullscreen(&self) -> bool {
        self.native_window()
            .styleMask()
            .contains(NSWindowStyleMask::FullScreen)
    }

    fn toggle_simple_fullscreen(&mut self) -> Option<SimpleFullscreenPlan> {
        // If the window is in native fullscreen, simple fullscreen would conflict
        // with AppKit's own fullscreen handling, so ignore the request.
        if self.is_fullscreen() {
            return None;
        }

        if let Some(saved) = self.simple_fullscreen_state.take() {
            Some(SimpleFullscreenPlan::Exit(saved))
        } else {
            let screen_frame = self.native_window().screen()?.frame();

            self.simple_fullscreen_state = Some(SimpleFullscreenState {
                frame: self.native_window().frame(),
                bounds: self.bounds(),
                style_mask: self.native_window().styleMask(),
            });

            Some(SimpleFullscreenPlan::Enter { screen_frame })
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        let mut window_frame = self.native_window().frame();
        let Some(screen) = self.native_window().screen() else {
            return Bounds::new(point(px(0.), px(0.)), gpui::DEFAULT_WINDOW_SIZE);
        };
        let screen_frame = screen.frame();

        // Flip the y coordinate to be top-left origin
        window_frame.origin.y =
            screen_frame.size.height - window_frame.origin.y - window_frame.size.height;

        Bounds::new(
            point(
                px((window_frame.origin.x - screen_frame.origin.x) as f32),
                px((window_frame.origin.y + screen_frame.origin.y) as f32),
            ),
            size(
                px(window_frame.size.width as f32),
                px(window_frame.size.height as f32),
            ),
        )
    }

    fn content_size(&self) -> Size<Pixels> {
        let NSSize { width, height } = self
            .native_window()
            .contentView()
            .map_or(NSSize::ZERO, |content_view| content_view.frame().size);
        size(px(width as f32), px(height as f32))
    }

    fn scale_factor(&self) -> f32 {
        get_scale_factor(self.native_window())
    }

    fn window_bounds(&self) -> WindowBounds {
        if self.is_fullscreen() {
            WindowBounds::Fullscreen(self.fullscreen_restore_bounds)
        } else if let Some(state) = &self.simple_fullscreen_state {
            WindowBounds::Windowed(state.bounds)
        } else {
            WindowBounds::Windowed(self.bounds())
        }
    }
}

unsafe impl Send for MacWindowState {}

pub(crate) struct MacWindow(Arc<Mutex<MacWindowState>>, MainThreadMarker);

impl MacWindow {
    pub fn open(
        handle: AnyWindowHandle,
        WindowParams {
            bounds,
            titlebar,
            kind,
            is_movable,
            app_owns_titlebar_drag,
            is_resizable,
            is_minimizable,
            focus,
            show,
            display_id,
            window_min_size,
            tabbing_identifier,
            ..
        }: WindowParams,
        cursor_visible: Arc<AtomicBool>,
        foreground_executor: ForegroundExecutor,
        background_executor: BackgroundExecutor,
        renderer_context: renderer::Context,
        marker: MainThreadMarker,
    ) -> Self {
        autoreleasepool(|_| unsafe {
            let allows_automatic_window_tabbing = tabbing_identifier.is_some();
            NSWindow::setAllowsAutomaticWindowTabbing(allows_automatic_window_tabbing, marker);

            let mut style_mask;
            if let Some(titlebar) = titlebar.as_ref() {
                style_mask = NSWindowStyleMask::Closable | NSWindowStyleMask::Titled;

                if is_resizable {
                    style_mask |= NSWindowStyleMask::Resizable;
                }

                if is_minimizable {
                    style_mask |= NSWindowStyleMask::Miniaturizable;
                }

                if titlebar.appears_transparent {
                    style_mask |= NSWindowStyleMask::FullSizeContentView;
                }
            } else {
                style_mask = NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView;
            }

            let window_class: &AnyClass = match kind {
                WindowKind::Normal => &*WINDOW_CLASS,
                // `AnchoredPopup` is rejected in `MacPlatform::open_window`, grouped here only
                // for exhaustiveness.
                WindowKind::PopUp | WindowKind::AnchoredPopup(_) => {
                    style_mask |= NSWindowStyleMask::NonactivatingPanel;
                    &*PANEL_CLASS
                }
                WindowKind::Floating | WindowKind::Dialog => &*PANEL_CLASS,
            };

            let display = display_id
                .and_then(MacDisplay::find_by_id)
                .or_else(MacDisplay::primary)
                .unwrap_or_else(|| MacDisplay(CGMainDisplayID()));

            let target_screen = NSScreen::screens(marker)
                .iter()
                .find(|screen| display_id_of(screen) == Some(display.0))
                .or_else(|| NSScreen::mainScreen(marker));
            let screen_frame = target_screen
                .as_ref()
                .map_or(NSRect::ZERO, |screen| screen.frame());

            let window_rect = NSRect::new(
                NSPoint::new(
                    screen_frame.origin.x + bounds.origin.x.as_f32() as f64,
                    screen_frame.origin.y
                        + (display.bounds().size.height - bounds.origin.y).as_f32() as f64,
                ),
                NSSize::new(
                    bounds.size.width.as_f32() as f64,
                    bounds.size.height.as_f32() as f64,
                ),
            );

            let native_window: Allocated<NSWindow> = msg_send![window_class, alloc];
            let native_window: Retained<NSWindow> = msg_send![
                native_window,
                initWithContentRect: window_rect,
                styleMask: style_mask,
                backing: NSBackingStoreType::Buffered,
                defer: false,
                screen: target_screen.as_deref(),
            ];
            native_window.registerForDraggedTypes(&NSArray::from_slice(&[NSPasteboardTypeFileURL]));
            native_window.setReleasedWhenClosed(false);

            let content_view = native_window
                .contentView()
                .expect("a new window has a content view");
            let view_class: &AnyClass = &*VIEW_CLASS;
            let native_view: Allocated<NSView> = msg_send![view_class, alloc];
            let native_view: Retained<NSView> =
                msg_send![native_view, initWithFrame: content_view.bounds()];
            // `drop` releases what is leaked here.
            let native_window_pointer = Retained::into_raw(native_window.clone());

            let state = Arc::new(Mutex::new(MacWindowState {
                handle,
                foreground_executor,
                background_executor,
                native_window: NonNull::new_unchecked(native_window_pointer),
                native_view: NonNull::from(&*native_view),
                blurred_view: None,
                background_appearance: WindowBackgroundAppearance::Opaque,
                cursor_style: CursorStyle::Arrow,
                cursor_visible,
                frame_source: None,
                frame_requested: Arc::new(AtomicBool::new(true)),
                frame_requests_paused: false,
                idle_trim_task: None,
                renderer: renderer::new_renderer(
                    renderer_context,
                    native_window_pointer.cast(),
                    Retained::as_ptr(&native_view).cast_mut().cast(),
                    bounds.size.map(|pixels| pixels.as_f32()),
                    false,
                ),
                request_frame_callback: None,
                event_callback: None,
                activate_callback: None,
                resize_callback: None,
                moved_callback: None,
                should_close_callback: None,
                close_callback: None,
                appearance_changed_callback: None,
                input_handler: None,
                last_key_equivalent: None,
                last_left_mouse_down_event: None,
                synthetic_drag_counter: 0,
                traffic_light_position: titlebar
                    .as_ref()
                    .and_then(|titlebar| titlebar.traffic_light_position),
                traffic_light_frames: None,
                pre_fullscreen_traffic_light_frames: None,
                transparent_titlebar: titlebar
                    .as_ref()
                    .is_none_or(|titlebar| titlebar.appears_transparent),
                previous_modifiers_changed_event: None,
                keystroke_for_do_command: None,
                do_command_handled: None,
                external_files_dragged: false,
                first_mouse: false,
                app_owns_titlebar_drag,
                fullscreen_restore_bounds: Bounds::default(),
                is_exiting_fullscreen: false,
                simple_fullscreen_state: None,
                move_tab_to_new_window_callback: None,
                merge_all_windows_callback: None,
                select_next_tab_callback: None,
                select_previous_tab_callback: None,
                toggle_tab_bar_callback: None,
                activated_least_once: false,
                closed: Arc::new(AtomicBool::new(false)),
                accesskit_adapter: None,
                sheet_parent: None,
            }));
            let mut window = Self(state, marker);

            *instance_variable::<*mut c_void>(&native_window, WINDOW_STATE_IVAR) =
                Arc::into_raw(window.0.clone()).cast_mut().cast();
            let delegate: &AnyObject = &native_window;
            let _: () = msg_send![&native_window, setDelegate: delegate];
            *instance_variable::<*mut c_void>(&native_view, WINDOW_STATE_IVAR) =
                Arc::into_raw(window.0.clone()).cast_mut().cast();

            if let Some(title) = titlebar
                .as_ref()
                .and_then(|t| t.title.as_ref().map(AsRef::as_ref))
            {
                window.set_title(title);
            }

            native_window.setMovable(is_movable);

            if let Some(window_min_size) = window_min_size {
                native_window.setContentMinSize(NSSize {
                    width: window_min_size.width.to_f64(),
                    height: window_min_size.height.to_f64(),
                });
            }

            if titlebar.is_none_or(|titlebar| titlebar.appears_transparent) {
                native_window.setTitlebarAppearsTransparent(true);
                native_window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
            }

            native_view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );

            // From winit crate: On Mojave, views automatically become layer-backed shortly after
            // being added to a native_window. Changing the layer-backedness of a view breaks the
            // association between the view and its associated OpenGL context. To work around this,
            // on we explicitly make the view layer-backed up front so that AppKit doesn't do it
            // itself and break the association with its context.
            native_view.setWantsLayer(true);
            native_view
                .setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::DuringViewResize);

            content_view.addSubview(&native_view);
            native_window.makeFirstResponder(Some(&native_view));

            let main_window = NSApplication::sharedApplication(marker).mainWindow();
            let mut sheet_parent = None;

            match kind {
                WindowKind::Normal | WindowKind::Floating => {
                    if kind == WindowKind::Floating {
                        // Let the window float keep above normal windows.
                        native_window.setLevel(NSFloatingWindowLevel);
                        native_window.setAcceptsMouseMovedEvents(true);
                    } else {
                        native_window.setLevel(NSNormalWindowLevel);
                        native_window.setAcceptsMouseMovedEvents(false);
                        add_mouse_tracking_area(
                            &native_view,
                            NSTrackingAreaOptions::MouseEnteredAndExited
                                | NSTrackingAreaOptions::MouseMoved
                                // Track while this application is active, even if another
                                // window in the application has focus.
                                | NSTrackingAreaOptions::ActiveInActiveApp
                                | NSTrackingAreaOptions::InVisibleRect,
                        );
                    }

                    set_native_tabbing_identifier(&native_window, tabbing_identifier.as_deref());
                }
                // `AnchoredPopup` is rejected in `MacPlatform::open_window`, grouped here only
                // for exhaustiveness.
                WindowKind::PopUp | WindowKind::AnchoredPopup(_) => {
                    add_mouse_tracking_area(
                        &native_view,
                        NSTrackingAreaOptions::MouseEnteredAndExited
                            | NSTrackingAreaOptions::MouseMoved
                            // Track even when another application is active, e.g. so
                            // notification windows can respond to hover.
                            | NSTrackingAreaOptions::ActiveAlways
                            | NSTrackingAreaOptions::InVisibleRect,
                    );

                    native_window.setLevel(NSPopUpMenuWindowLevel);
                    native_window.setAnimationBehavior(NSWindowAnimationBehavior::UtilityWindow);
                    native_window.setCollectionBehavior(
                        NSWindowCollectionBehavior::CanJoinAllSpaces
                            | NSWindowCollectionBehavior::FullScreenAuxiliary,
                    );
                }
                WindowKind::Dialog => {
                    if let Some(main_window) = main_window.as_ref() {
                        let parent = main_window
                            .attachedSheet()
                            .unwrap_or_else(|| main_window.clone());
                        parent.beginSheet_completionHandler(&native_window, None);
                        sheet_parent = Some(parent);
                    }
                }
            }

            if allows_automatic_window_tabbing
                && let Some(main_window) =
                    main_window.filter(|main_window| !ptr::eq(&**main_window, &*native_window))
            {
                let main_window_is_fullscreen = main_window
                    .styleMask()
                    .contains(NSWindowStyleMask::FullScreen);
                let user_tabbing_preference = Self::get_user_tabbing_preference()
                    .unwrap_or(UserTabbingPreference::InFullScreen);
                let should_add_as_tab = user_tabbing_preference == UserTabbingPreference::Always
                    || user_tabbing_preference == UserTabbingPreference::InFullScreen
                        && main_window_is_fullscreen;

                if should_add_as_tab && main_window.isVisible() {
                    main_window
                        .addTabbedWindow_ordered(&native_window, NSWindowOrderingMode::Above);

                    // Ensure the window is visible immediately after adding the tab, since the tab bar is updated with a new entry at this point.
                    // Note: Calling orderFront here can break fullscreen mode (makes fullscreen windows exit fullscreen), so only do this if the main window is not fullscreen.
                    if !main_window_is_fullscreen {
                        native_window.orderFront(None);
                    }
                }
            }

            if focus && show {
                native_window.makeKeyAndOrderFront(None);
            } else if show {
                native_window.orderFront(None);
            }

            // Set the initial position of the window to the specified origin.
            // Although we already specified the position using `initWithContentRect_styleMask_backing_defer_screen_`,
            // the window position might be incorrect if the main screen (the screen that contains the window that has focus)
            //  is different from the primary screen.
            native_window.setFrameTopLeftPoint(window_rect.origin);
            {
                let mut window_state = window.0.lock();
                window_state.move_traffic_light();
                window_state.sheet_parent = sheet_parent;
            }

            window
        })
    }

    pub fn active_window(marker: MainThreadMarker) -> Option<AnyWindowHandle> {
        NSApplication::sharedApplication(marker)
            .mainWindow()
            .and_then(|window| normal_window_handle(&window))
    }

    pub fn ordered_windows(marker: MainThreadMarker) -> Vec<AnyWindowHandle> {
        let app = NSApplication::sharedApplication(marker);
        // SAFETY: The property holds an array of windows.
        let windows: Retained<NSArray<NSWindow>> = unsafe { msg_send![&app, orderedWindows] };
        windows
            .iter()
            .filter_map(|window| normal_window_handle(&window))
            .collect()
    }

    pub(crate) fn restart_frame_sources(marker: MainThreadMarker) {
        // Stop every subscriber before restarting any: windows share one CVDisplayLink per display.
        let windows = NSApplication::sharedApplication(marker)
            .windows()
            .iter()
            .filter(|window| is_gpui_window(window))
            // SAFETY: `is_gpui_window` ensures that the window has our WINDOW_STATE_IVAR.
            .map(|window| unsafe { get_window_state(&window) })
            .collect::<Vec<_>>();
        for window in &windows {
            window.lock().stop_display_link();
        }
        for window in windows {
            let mut state = window.lock();
            if !state.closed.load(Ordering::Acquire) {
                state.start_display_link();
            }
        }
    }

    pub fn get_user_tabbing_preference() -> Option<UserTabbingPreference> {
        match global_preference("AppleWindowTabbingMode").as_deref() {
            Some("manual") => Some(UserTabbingPreference::Never),
            Some("always") => Some(UserTabbingPreference::Always),
            _ => Some(UserTabbingPreference::InFullScreen),
        }
    }

    // Most of AppKit calls back into the window, so the state must not be locked during a call.
    fn native_window(&self) -> Retained<NSWindow> {
        self.0.lock().native_window().retain()
    }
}

/// A text setting that the user made for all applications.
fn global_preference(name: &str) -> Option<String> {
    NSUserDefaults::standardUserDefaults()
        .persistentDomainForName(&NSString::from_str("NSGlobalDomain"))?
        .objectForKey(&NSString::from_str(name))?
        .downcast_ref::<NSString>()
        .map(|value| value.to_string())
}

fn set_native_tabbing_identifier(window: &NSWindow, identifier: Option<&str>) {
    let identifier = identifier.map(NSString::from_str);
    // SAFETY: The method takes a string, and accepts nil, which goes back to the default.
    unsafe {
        let _: () = msg_send![window, setTabbingIdentifier: identifier.as_deref()];
    }
}

impl Drop for MacWindow {
    fn drop(&mut self) {
        let mut this = self.0.lock();
        // `accesskit_macos::SubclassingAdapter::for_window` strong-retains the
        // window's content view, and that content view keeps the `GPUIView` it
        // hosts alive. Together with the `Arc<Mutex<MacWindowState>>` parked in
        // both views' `windowState` ivar, that forms
        // `MacWindowState -> adapter -> content view -> GPUIView -> MacWindowState`,
        // a cycle the delegate/`frame_source` teardown below cannot break. Drop
        // the adapter here so the native view, its `CAMetalLayer` and the
        // renderer's command queue are actually released with the window.
        drop(this.accesskit_adapter.take());
        this.renderer.destroy();
        let window = this.native_window;
        let sheet_parent = this.sheet_parent.take();
        this.frame_source.take();
        this.native_window().setDelegate(None);
        this.input_handler.take();
        this.foreground_executor
            .spawn(async move {
                // SAFETY: This takes back what `open` leaked, once.
                let Some(window) = (unsafe { Retained::from_raw(window.as_ptr()) }) else {
                    return;
                };
                if let Some(parent) = sheet_parent {
                    parent.endSheet(&window);
                }
                window.close();
                // AppKit may still use the window for the event that closed it.
                let _: *mut NSWindow = Retained::autorelease_ptr(window);
            })
            .detach();
    }
}

/// Calls `f` if the window is not closed.
///
/// This should be used when spawning foreground tasks interacting with the
/// window, as some messages will end hard faulting if dispatched to no longer
/// valid window handles.
fn if_window_not_closed(closed: Arc<AtomicBool>, f: impl FnOnce()) {
    if !closed.load(Ordering::Acquire) {
        f();
    }
}

impl PlatformWindow for MacWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.0.as_ref().lock().bounds()
    }

    fn window_bounds(&self) -> WindowBounds {
        self.0.as_ref().lock().window_bounds()
    }

    fn is_maximized(&self) -> bool {
        self.0.as_ref().lock().is_maximized()
    }

    fn content_size(&self) -> Size<Pixels> {
        self.0.as_ref().lock().content_size()
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let this = self.0.lock();
        let window = this.native_window().retain();
        let closed = this.closed.clone();
        this.foreground_executor
            .spawn(async move {
                if_window_not_closed(closed, || {
                    window.setContentSize(NSSize {
                        width: size.width.as_f32() as f64,
                        height: size.height.as_f32() as f64,
                    });
                })
            })
            .detach();
    }

    fn merge_all_windows(&self) {
        // Handed over to the function below.
        let native_window = Retained::into_raw(self.native_window());
        extern "C" fn merge_windows_async(context: *mut c_void) {
            // SAFETY: The context is the window that is retained above.
            if let Some(native_window) = unsafe { Retained::from_raw(context.cast::<NSWindow>()) } {
                native_window.mergeAllWindows(None);
            }
        }

        unsafe {
            DispatchQueue::main().exec_async_f(native_window.cast(), merge_windows_async);
        }
    }

    fn move_tab_to_new_window(&self) {
        // Handed over to the function below.
        let native_window = Retained::into_raw(self.native_window());
        extern "C" fn move_tab_async(context: *mut c_void) {
            // SAFETY: The context is the window that is retained above.
            if let Some(native_window) = unsafe { Retained::from_raw(context.cast::<NSWindow>()) } {
                native_window.moveTabToNewWindow(None);
                native_window.makeKeyAndOrderFront(None);
            }
        }

        unsafe {
            DispatchQueue::main().exec_async_f(native_window.cast(), move_tab_async);
        }
    }

    fn toggle_window_tab_overview(&self) {
        self.native_window().toggleTabOverview(None);
    }

    fn set_tabbing_identifier(&self, tabbing_identifier: Option<String>) {
        NSWindow::setAllowsAutomaticWindowTabbing(tabbing_identifier.is_some(), self.1);
        set_native_tabbing_identifier(&self.native_window(), tabbing_identifier.as_deref());
    }

    fn native_window_state(&self) -> Option<Vec<u8>> {
        let native_window = {
            let state = self.0.lock();
            if state.is_fullscreen() || state.simple_fullscreen_state.is_some() {
                return None;
            }
            state.native_window().retain()
        };
        let archiver = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
        // SAFETY: The selectors below are AppKit/Foundation methods sent with their documented
        // signatures. The archiver does not retain its delegate, which lives until the delegate is
        // cleared.
        unsafe {
            let delegate_class: &AnyClass = &*WINDOW_STATE_ARCHIVER_DELEGATE_CLASS;
            let delegate: Retained<AnyObject> = msg_send![delegate_class, new];
            let _: () = msg_send![&archiver, setDelegate: &*delegate];
            let _: () = msg_send![&native_window, encodeRestorableStateWithCoder: &*archiver];
            archiver.finishEncoding();
            archiver.setDelegate(None);
        }

        let state = archiver.encodedData().to_vec();
        if state.is_empty() {
            log::warn!("the archiver produced no data for the native window state");
            return None;
        }
        Some(state)
    }

    fn restore_native_window_state(&self, state: &[u8]) {
        if state.is_empty() {
            return;
        }
        // On macOS < 15 the `NSWindowRestoresWorkspaceAtLaunch` user default controls whether
        // the window is restored to its original Space. On macOS 15+ that default is broken
        // (FB15644170), and the `_windowRestorationOptions` override on our unarchiver subclass
        // handles it instead.
        if !is_macos_version_at_least(15, 0) {
            RESTORES_WORKSPACE_AT_LAUNCH_DEFAULT.call_once(|| {
                let enabled = NSNumber::new_bool(true);
                let enabled: &AnyObject = &enabled;
                let defaults = NSDictionary::from_slices(
                    &[&*NSString::from_str("NSWindowRestoresWorkspaceAtLaunch")],
                    &[enabled],
                );
                // SAFETY: A number is a property list, as all defaults have to be.
                unsafe {
                    NSUserDefaults::standardUserDefaults().registerDefaults(&defaults);
                }
            });
        }

        let native_window = self.native_window();
        let data = NSData::with_bytes(state);
        // SAFETY: The class is a subclass of NSKeyedUnarchiver, and the NSKeyedUnarchiver and
        // `restoreStateWithCoder:` selectors are sent with their documented signatures.
        unsafe {
            let unarchiver_class: &AnyClass = &*WINDOW_STATE_UNARCHIVER_CLASS;
            let unarchiver: Allocated<NSKeyedUnarchiver> = msg_send![unarchiver_class, alloc];
            let unarchiver =
                match NSKeyedUnarchiver::initForReadingFromData_error(unarchiver, &data) {
                    Ok(unarchiver) => unarchiver,
                    Err(error) => {
                        log::warn!(
                            "failed to unarchive the native window state: {}",
                            error.localizedDescription()
                        );
                        return;
                    }
                };
            let _: () = msg_send![&native_window, restoreStateWithCoder: &*unarchiver];
            let error: Option<Retained<NSError>> = msg_send![&unarchiver, error];
            if let Some(error) = error {
                log::warn!(
                    "failed to restore the native window state: {}",
                    error.localizedDescription()
                );
            }
        }
    }

    fn set_traffic_light_position(&self, position: Point<Pixels>) {
        let mut state = self.0.lock();
        state.traffic_light_position = Some(position);
        state.move_traffic_light();
    }

    fn scale_factor(&self) -> f32 {
        self.0.as_ref().lock().scale_factor()
    }

    fn appearance(&self) -> WindowAppearance {
        window_appearance_from_native(&self.native_window().effectiveAppearance())
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        let screen = self.native_window().screen()?;
        Some(Rc::new(MacDisplay(display_id_of(&screen)?)))
    }

    fn mouse_position(&self) -> Point<Pixels> {
        let position = self.native_window().mouseLocationOutsideOfEventStream();
        convert_mouse_position(position, self.content_size().height)
    }

    fn modifiers(&self) -> Modifiers {
        modifiers_from_native(NSEvent::modifierFlags_class())
    }

    fn capslock(&self) -> Capslock {
        Capslock {
            on: NSEvent::modifierFlags_class().contains(NSEventModifierFlags::CapsLock),
        }
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.0.as_ref().lock().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.as_ref().lock().input_handler.take()
    }

    fn prompt(
        &self,
        level: PromptLevel,
        msg: &str,
        detail: Option<&str>,
        answers: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        // NSAlert's first button keeps Return and Cancel keeps Escape, but the keyboard
        // focus (and therefore Space) defaults to Cancel, leaving the middle button of
        // prompts like "Save / Don't Save / Cancel" unreachable from the keyboard. Move
        // the initial focus onto the last non-cancel, non-default button instead.
        let initial_focus_ix = answers
            .iter()
            .enumerate()
            .rev()
            .find(|(_, label)| !label.is_cancel())
            .map(|(ix, _)| ix)
            .filter(|&ix| ix > 0);

        let alert = NSAlert::new(self.1);
        alert.setAlertStyle(match level {
            PromptLevel::Critical => NSAlertStyle::Critical,
            PromptLevel::Warning => NSAlertStyle::Warning,
            PromptLevel::Info => NSAlertStyle::Informational,
        });
        let message = NSString::from_str(msg);
        alert.setMessageText(message.as_ref());
        let custom_icon = if matches!(level, PromptLevel::Info) {
            None
        } else {
            set_warning_icon(&alert, matches!(level, PromptLevel::Critical))
        };

        if let Some(detail) = detail {
            let detail_text = NSString::from_str(detail);
            alert.setInformativeText(detail_text.as_ref());
        }

        let mut initial_focus_button: Option<Retained<NSButton>> = None;
        for (ix, answer) in answers.iter().enumerate() {
            let title = NSString::from_str(answer.label());
            let button = alert.addButtonWithTitle(&title);
            button.setTag(ix as NSInteger);

            if answer.is_cancel() {
                if let Some(key) = core::char::from_u32(crate::events::ESCAPE_KEY) {
                    let key = NSString::from_str(&key.to_string());
                    button.setKeyEquivalent(&key);
                }
            } else if Some(ix) == initial_focus_ix {
                initial_focus_button = Some(button);
            }
        }

        if let Some(button) = initial_focus_button {
            alert.window().setInitialFirstResponder(Some(&button));
        }

        let (done_tx, done_rx) = oneshot::channel();
        let done_tx = Cell::new(Some(done_tx));

        let button_count = answers.len();
        let dismissed_ix = answers
            .iter()
            .position(|answer| answer.is_cancel())
            .unwrap_or(button_count.saturating_sub(1));
        let block = RcBlock::new(move |answer: NSInteger| {
            if let Some(done_tx) = done_tx.take() {
                // Negative responses (e.g. NSModalResponseAbort) mean the sheet was
                // dismissed without choosing a button, so treat them as Cancel.
                let answer = usize::try_from(answer)
                    .ok()
                    .filter(|&answer| answer < button_count)
                    .unwrap_or(dismissed_ix);
                done_tx.send(answer).ok();
            }
        });

        let lock = self.0.lock();
        let native_window = lock.native_window().retain();
        let closed = lock.closed.clone();
        let executor = lock.foreground_executor.clone();
        executor
            .spawn(async move {
                if !closed.load(Ordering::Acquire) {
                    if let Some(custom_icon) = custom_icon {
                        center_alert_icon(&alert, &custom_icon);
                    }
                    alert.beginSheetModalForWindow_completionHandler(&native_window, Some(&block));
                }
            })
            .detach();

        Some(done_rx)
    }

    fn activate(&self) {
        let lock = self.0.lock();
        let window = lock.native_window().retain();
        let closed = lock.closed.clone();
        let executor = lock.foreground_executor.clone();
        executor
            .spawn(
                async move { if_window_not_closed(closed, || window.makeKeyAndOrderFront(None)) },
            )
            .detach();
    }

    fn request_attention(&self) {
        if self.is_active() {
            return;
        }

        let executor = self.0.lock().foreground_executor.clone();
        let marker = self.1;
        executor
            .spawn(async move {
                NSApplication::sharedApplication(marker)
                    .requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
            })
            .detach();
    }

    fn is_active(&self) -> bool {
        self.native_window().isKeyWindow()
    }

    // is_hovered is unused on macOS. See Window::is_window_hovered.
    fn is_hovered(&self) -> bool {
        false
    }

    fn set_title(&mut self, title: &str) {
        let window = self.native_window();
        let title = NSString::from_str(title);
        NSApplication::sharedApplication(self.1)
            .changeWindowsItem_title_filename(&window, &title, false);
        window.setTitle(&title);
        self.0.lock().move_traffic_light();
    }

    fn get_title(&self) -> String {
        self.native_window().title().to_string()
    }

    fn set_app_id(&mut self, _app_id: &str) {}

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        let mut this = self.0.as_ref().lock();
        this.background_appearance = background_appearance;

        let opaque = background_appearance == WindowBackgroundAppearance::Opaque;
        this.renderer.update_transparency(!opaque);

        this.native_window().setOpaque(opaque);
        let background_color = if opaque {
            NSColor::colorWithSRGBRed_green_blue_alpha(0., 0., 0., 1.)
        } else {
            // Not using `+[NSColor clearColor]` to avoid broken shadow.
            NSColor::colorWithSRGBRed_green_blue_alpha(0., 0., 0., 0.0001)
        };
        this.native_window()
            .setBackgroundColor(Some(&background_color));

        if background_appearance != WindowBackgroundAppearance::Blurred {
            if let Some(blur_view) = this.blurred_view.take() {
                blur_view.removeFromSuperview();
            }
        } else if this.blurred_view.is_none()
            && let Some(content_view) = this.native_window().contentView()
        {
            // SAFETY: The class is a subclass of NSView that is registered before `main`.
            let blur_view: Retained<NSView> = unsafe {
                let blurred_view_class: &AnyClass = &*BLURRED_VIEW_CLASS;
                let blur_view: Allocated<NSView> = msg_send![blurred_view_class, alloc];
                msg_send![blur_view, initWithFrame: content_view.bounds()]
            };
            blur_view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            content_view.addSubview_positioned_relativeTo(
                &blur_view,
                NSWindowOrderingMode::Below,
                None,
            );
            this.blurred_view = Some(blur_view);
        }
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.0.as_ref().lock().background_appearance
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    fn set_edited(&mut self, edited: bool) {
        self.native_window().setDocumentEdited(edited);

        // Changing the document edited state resets the traffic light position,
        // so we have to move it again.
        self.0.lock().move_traffic_light();
    }

    fn set_document_path(&self, path: Option<&std::path::Path>) {
        let filename = path.map_or(Default::default(), |path| path.to_string_lossy());
        self.native_window()
            .setRepresentedFilename(&NSString::from_str(&filename));

        // Changing the document path state resets the traffic light position,
        // so we have to move it again.
        self.0.lock().move_traffic_light();
    }

    fn show_character_palette(&self) {
        let this = self.0.lock();
        let window = this.native_window().retain();
        this.foreground_executor
            .spawn(async move {
                let app = NSApplication::sharedApplication(window.mtm());
                app.orderFrontCharacterPalette(Some(&window));
            })
            .detach();
    }

    fn supports_native_context_menu(&self) -> bool {
        true
    }

    fn show_context_menu(
        &self,
        position: Point<Pixels>,
        items: Vec<NativeMenuItem>,
    ) -> Option<oneshot::Receiver<Option<usize>>> {
        let (done_tx, done_rx) = oneshot::channel();
        let lock = self.0.lock();
        let native_view = lock.native_view().retain();
        let closed = lock.closed.clone();
        drop(lock);
        let pending = Cell::new(Some((items, done_tx)));
        let block = RcBlock::new(move || {
            let Some((items, done_tx)) = pending.take() else {
                return;
            };
            if closed.load(Ordering::Acquire) {
                done_tx.send(None).ok();
                return;
            }
            pop_up_native_context_menu(&native_view, position, &items, done_tx);
        });
        unsafe { perform_on_main_run_loop(&block) };
        Some(done_rx)
    }

    fn minimize(&self) {
        self.native_window().miniaturize(None);
    }

    fn zoom(&self) {
        let this = self.0.lock();
        let window = this.native_window().retain();
        let closed = this.closed.clone();
        this.foreground_executor
            .spawn(async move { if_window_not_closed(closed, || window.zoom(None)) })
            .detach();
    }

    fn toggle_fullscreen(&self) {
        let this = self.0.lock();
        let window = this.native_window().retain();
        let closed = this.closed.clone();
        this.foreground_executor
            .spawn(async move { if_window_not_closed(closed, || window.toggleFullScreen(None)) })
            .detach();
    }

    fn toggle_simple_fullscreen(&self) {
        let state = self.0.clone();
        let (foreground_executor, closed) = {
            let this = self.0.lock();
            (this.foreground_executor.clone(), this.closed.clone())
        };
        foreground_executor
            .spawn(async move {
                if_window_not_closed(closed, move || {
                    let (native_window, native_view, plan) = {
                        let mut lock = state.lock();
                        (
                            lock.native_window().retain(),
                            lock.native_view().retain(),
                            lock.toggle_simple_fullscreen(),
                        )
                    };
                    if let Some(plan) = plan {
                        apply_simple_fullscreen_plan(&native_window, &native_view, plan);
                    }
                })
            })
            .detach();
    }

    fn is_simple_fullscreen(&self) -> bool {
        self.0.lock().simple_fullscreen_state.is_some()
    }

    fn is_fullscreen(&self) -> bool {
        self.0.lock().is_fullscreen()
    }

    fn set_always_on_top(&self, always_on_top: bool) {
        self.native_window().setLevel(if always_on_top {
            NSFloatingWindowLevel
        } else {
            NSNormalWindowLevel
        });
    }

    fn is_always_on_top(&self) -> bool {
        self.native_window().level() >= NSFloatingWindowLevel
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.0.as_ref().lock().request_frame_callback = Some(callback);
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        let state = self.0.lock();
        let requested = state.frame_requested.clone();
        let executor = state.foreground_executor.clone();
        let window = Arc::downgrade(&self.0);
        Some(Rc::new(move || {
            if !requested.swap(true, Ordering::AcqRel) {
                // Deferred because invalidation can happen while WindowState is locked.
                let window = window.clone();
                executor
                    .spawn(async move {
                        if let Some(window) = window.upgrade() {
                            let mut state = window.lock();
                            if !state.closed.load(Ordering::Acquire)
                                && state.frame_requested.load(Ordering::Acquire)
                                && !state
                                    .frame_source
                                    .as_ref()
                                    .is_some_and(WindowFrameSource::is_running)
                            {
                                state.start_display_link();
                            }
                        }
                    })
                    .detach();
            }
        }))
    }

    fn pause_frame_requests(&self) {
        let mut state = self.0.lock();
        state.frame_requested.store(false, Ordering::Release);
        state.stop_display_link();
        state.frame_requests_paused = true;
        state.idle_trim_task = state.renderer.trim_idle_resources().map(|delay| {
            let timer = state.background_executor.timer(delay);
            let window = Arc::downgrade(&self.0);
            state.foreground_executor.spawn(async move {
                timer.await;
                if let Some(window) = window.upgrade() {
                    let mut state = window.lock();
                    if state.frame_requests_paused {
                        state.renderer.trim_idle_resources();
                    }
                }
            })
        });
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> gpui::DispatchEventResult>) {
        self.0.as_ref().lock().event_callback = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.as_ref().lock().activate_callback = Some(callback);
    }

    fn on_hover_status_change(&self, _: Box<dyn FnMut(bool)>) {}

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.as_ref().lock().resize_callback = Some(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.as_ref().lock().moved_callback = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.as_ref().lock().should_close_callback = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.as_ref().lock().close_callback = Some(callback);
    }

    fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.lock().appearance_changed_callback = Some(callback);
    }

    fn tabbed_windows(&self) -> Option<Vec<SystemWindowTab>> {
        let windows = self.native_window().tabbedWindows()?;
        let tabs = windows.iter().filter_map(|window| {
            let handle = normal_window_handle(&window)?;
            let title = SharedString::from(window.title().to_string());
            Some(SystemWindowTab::new(title, handle))
        });
        Some(tabs.collect())
    }

    fn tab_bar_visible(&self) -> bool {
        self.native_window()
            .tabGroup()
            .is_some_and(|tab_group| tab_group.isTabBarVisible())
    }

    fn on_move_tab_to_new_window(&self, callback: Box<dyn FnMut()>) {
        self.0.as_ref().lock().move_tab_to_new_window_callback = Some(callback);
    }

    fn on_merge_all_windows(&self, callback: Box<dyn FnMut()>) {
        self.0.as_ref().lock().merge_all_windows_callback = Some(callback);
    }

    fn on_select_next_tab(&self, callback: Box<dyn FnMut()>) {
        self.0.as_ref().lock().select_next_tab_callback = Some(callback);
    }

    fn on_select_previous_tab(&self, callback: Box<dyn FnMut()>) {
        self.0.as_ref().lock().select_previous_tab_callback = Some(callback);
    }

    fn on_toggle_tab_bar(&self, callback: Box<dyn FnMut()>) {
        self.0.as_ref().lock().toggle_tab_bar_callback = Some(callback);
    }

    fn draw(&self, scene: &gpui::Scene) {
        let mut this = self.0.lock();
        this.renderer.draw(scene);
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.lock().renderer.sprite_atlas().clone()
    }

    fn gpu_specs(&self) -> Option<gpui::GpuSpecs> {
        None
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {
        let executor = self.0.lock().foreground_executor.clone();
        let marker = self.1;
        executor
            .spawn(async move {
                if let Some(input_context) = NSTextInputContext::currentInputContext(marker) {
                    input_context.invalidateCharacterCoordinates();
                }
            })
            .detach()
    }

    fn titlebar_double_click(&self, is_resizable: bool, is_minimizable: bool) {
        let this = self.0.lock();
        if this.simple_fullscreen_state.is_some() {
            return;
        }
        let window = this.native_window().retain();
        let closed = this.closed.clone();
        this.foreground_executor
            .spawn(async move {
                if_window_not_closed(closed, || {
                    match global_preference("AppleActionOnDoubleClick").as_deref() {
                        Some("None") => {
                            // "Do Nothing" selected, so do no action
                        }
                        Some("Minimize") => {
                            if is_minimizable {
                                window.miniaturize(None);
                            }
                        }
                        // Unlike `zoom:`, AppKit's private Fill action honors the system's
                        // "Tiled windows have margins" setting.
                        Some("Fill") if window.respondsToSelector(sel!(_zoomFill:)) => {
                            if is_resizable {
                                // SAFETY: Like all actions, it takes the sender.
                                unsafe {
                                    let _: () = msg_send![&window, _zoomFill: None::<&AnyObject>];
                                }
                            }
                        }
                        _ => {
                            if is_resizable {
                                window.zoom(None);
                            }
                        }
                    }
                })
            })
            .detach();
    }

    fn start_window_move(&self) {
        let this = self.0.lock();
        if this.simple_fullscreen_state.is_some() {
            return;
        }
        if let Some(event) = NSApplication::sharedApplication(self.1).currentEvent() {
            this.native_window().performWindowDragWithEvent(&event);
        }
    }

    fn can_start_external_drag(&self) -> bool {
        true
    }

    fn start_external_drag(&self, payload: &ExternalDragPayload) -> bool {
        let ExternalDragPayload::Files(paths) = payload;
        if paths.entries().is_empty() {
            log::warn!("start_external_drag declined: no paths");
            return false;
        }

        let (native_view, native_window, last_left_mouse_down_event) = {
            let state = self.0.lock();
            (
                state.native_view().retain(),
                state.native_window().retain(),
                state.last_left_mouse_down_event.clone(),
            )
        };

        let Some(event) = last_left_mouse_down_event else {
            log::warn!("start_external_drag declined: no retained left mouse down event");
            return false;
        };

        let mut dragging_items = Vec::new();
        // AppKit keeps this frame's distance from the event's location as the drag image's
        // offset from the cursor, so it has to stay anchored on `event`.
        let location = event.locationInWindow();
        let frame = NSRect::new(
            NSPoint::new(location.x - 16., location.y - 16.),
            NSSize::new(32., 32.),
        );

        for (path, is_directory) in paths.entries() {
            // These preserve non-UTF-8 paths
            let url = if *is_directory {
                NSURL::from_directory_path(path)
            } else {
                NSURL::from_file_path(path)
            };
            let Some(url) = url else {
                log::warn!("start_external_drag skipped path containing an interior nul byte");
                continue;
            };

            let item = NSDraggingItem::initWithPasteboardWriter(
                NSDraggingItem::alloc(),
                ProtocolObject::from_ref(&*url),
            );

            // Resolve drag images lazily via `imageComponentsProvider` (Apple's
            // recommendation for large item counts), and by file *type* rather than
            // `iconForFile:`, which can synchronously hit LaunchServices, network
            // mounts, or iCloud for every selected path and beachball drag startup.
            // `iconForFileType:` is deprecated in favor of `iconForContentType:`,
            // but the replacement requires macOS 11 and we target 10.15.
            let file_type = if *is_directory {
                "public.folder".to_string()
            } else {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .map(|extension| extension.to_string())
                    .unwrap_or_else(|| "public.data".to_string())
            };
            let provider = RcBlock::new(move || {
                // SAFETY: The key is a constant of AppKit's, and an image is what the contents of
                // a component have to be.
                let component = unsafe {
                    let component = NSDraggingImageComponent::draggingImageComponentWithKey(
                        NSDraggingImageComponentIconKey,
                    );
                    let icon: Retained<NSImage> = msg_send![
                        &NSWorkspace::sharedWorkspace(),
                        iconForFileType: &*NSString::from_str(&file_type)
                    ];
                    component.setContents(Some(&icon));
                    component
                };
                // Component frames are relative to the item's dragging frame.
                component.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(32., 32.)));
                let components = NSArray::from_retained_slice(&[component]);
                // SAFETY: The pointer comes from an object, so it is not null.
                unsafe { NonNull::new_unchecked(Retained::autorelease_ptr(components)) }
            });
            item.setDraggingFrame(frame);
            // SAFETY: The block returns an array that lives until the pool is drained.
            unsafe { item.setImageComponentsProvider(Some(&provider)) };
            dragging_items.push(item);
        }

        if dragging_items.is_empty() {
            log::warn!("start_external_drag declined: no dragging items");
            return false;
        }

        // SAFETY: The class of the window implements NSDraggingSource.
        let session: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &native_view,
                beginDraggingSessionWithItems: &*NSArray::from_retained_slice(&dragging_items),
                event: &*event,
                source: &*native_window,
            ]
        };

        let started = session.is_some();
        if started {
            self.0.lock().synthetic_drag_counter += 1;
        }
        log::debug!(
            "start_external_drag completed: started={}, item_count={}",
            started,
            dragging_items.len()
        );
        started
    }

    fn play_system_bell(&self) {
        NSBeep()
    }

    #[cfg(any(test, feature = "test-support"))]
    fn render_to_image(&self, scene: &gpui::Scene) -> Result<RgbaImage> {
        let mut this = self.0.lock();
        this.renderer.render_to_image(scene)
    }

    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        let mut lock = self.0.lock();

        let activation_handler = A11yActivationHandler {
            callback: callbacks.activation,
        };
        let action_handler = A11yActionHandler(callbacks.action);

        let adapter = unsafe {
            accesskit_macos::SubclassingAdapter::for_window(
                lock.native_window.as_ptr().cast(),
                activation_handler,
                action_handler,
            )
        };

        lock.accesskit_adapter = Some(adapter);
    }

    fn a11y_tree_update(&self, tree_update: accesskit::TreeUpdate) {
        let events = {
            let mut lock = self.0.lock();
            lock.accesskit_adapter
                .as_mut()
                .and_then(|adapter| adapter.update_if_active(|| tree_update))
        };
        if let Some(events) = events {
            events.raise();
        }
    }

    fn a11y_update_window_bounds(&self) {
        // macOS handles window bounds tracking automatically via NSAccessibility.
    }
}

struct A11yActivationHandler {
    callback: Box<dyn Fn() -> Option<accesskit::TreeUpdate> + Send + 'static>,
}

impl accesskit::ActivationHandler for A11yActivationHandler {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        (self.callback)()
    }
}

struct A11yActionHandler(Box<dyn Fn(accesskit::ActionRequest) + Send + 'static>);

impl accesskit::ActionHandler for A11yActionHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        (self.0)(request);
    }
}

impl rwh::HasWindowHandle for MacWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        // SAFETY: The AppKitWindowHandle is a wrapper around a pointer to an NSView
        unsafe {
            Ok(rwh::WindowHandle::borrow_raw(rwh::RawWindowHandle::AppKit(
                rwh::AppKitWindowHandle::new(self.0.lock().native_view.cast()),
            )))
        }
    }
}

impl rwh::HasDisplayHandle for MacWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::appkit())
    }
}

fn get_scale_factor(native_window: &NSWindow) -> f32 {
    let Some(screen) = native_window.screen() else {
        return 2.0;
    };
    let factor = screen.backingScaleFactor() as f32;

    // We are not certain what triggers this, but it seems that sometimes
    // this method would return 0 (https://github.com/zed-industries/zed/issues/6412)
    // It seems most likely that this would happen if the window has no screen
    // (if it is off-screen), though we'd expect to see viewDidChangeBackingProperties before
    // it was rendered for real.
    // Regardless, attempt to avoid the issue here.
    if factor == 0.0 { 2. } else { factor }
}

/// Returns whether `window` is one of GPUI's managed windows.
fn is_gpui_window(window: &NSWindow) -> bool {
    // SAFETY: Both classes are registered before `main`, and never change after that.
    unsafe { window.isKindOfClass(&*WINDOW_CLASS) || window.isKindOfClass(&*PANEL_CLASS) }
}

/// The handle of `window`, if it is one of GPUI's that is not a panel.
fn normal_window_handle(window: &NSWindow) -> Option<AnyWindowHandle> {
    // SAFETY: The class is registered before `main`, and its instances have WINDOW_STATE_IVAR.
    unsafe {
        window
            .isKindOfClass(&*WINDOW_CLASS)
            .then(|| get_window_state(window).lock().handle)
    }
}

unsafe fn get_window_state(object: &AnyObject) -> Arc<Mutex<MacWindowState>> {
    unsafe {
        let raw = *instance_variable::<*mut c_void>(object, WINDOW_STATE_IVAR);
        let rc1 = Arc::from_raw(raw as *mut Mutex<MacWindowState>);
        let rc2 = rc1.clone();
        mem::forget(rc1);
        rc2
    }
}

unsafe fn drop_window_state(object: &AnyObject) {
    unsafe {
        let raw = *instance_variable::<*mut c_void>(object, WINDOW_STATE_IVAR);
        Arc::from_raw(raw as *mut Mutex<MacWindowState>);
    }
}

extern "C" fn yes(_: &AnyObject, _: Sel) -> Bool {
    Bool::YES
}

extern "C" fn dealloc_window(this: &AnyObject, _: Sel) {
    unsafe {
        drop_window_state(this);
        let _: () = msg_send![super(this, class!(NSWindow)), dealloc];
    }
}

extern "C" fn dealloc_view(this: &AnyObject, _: Sel) {
    unsafe {
        drop_window_state(this);
        let _: () = msg_send![super(this, class!(NSView)), dealloc];
    }
}

fn add_mouse_tracking_area(native_view: &NSView, options: NSTrackingAreaOptions) {
    // SAFETY: NSView provides the tracking-event callbacks, and the owner is
    // the same view that retains the tracking area. No user info is supplied.
    let tracking_area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            NSRect::ZERO,
            options,
            Some(native_view),
            None,
        )
    };
    native_view.addTrackingArea(&tracking_area);
}

extern "C" fn reset_cursor_rects(this: &NSView, _: Sel) {
    // SAFETY: AppKit invokes cursor-rect updates on the main thread for GPUIView instances,
    // whose WINDOW_STATE_IVAR is initialized when the view is created. The cursor registered
    // below is a valid NSCursor.
    unsafe {
        let _: () = msg_send![super(this, class!(NSView)), resetCursorRects];

        let window_state = get_window_state(this);
        let cursor_style = window_state.lock().cursor_style;

        let cursor: Retained<NSCursor> = match cursor_style {
            CursorStyle::Arrow => msg_send![class!(NSCursor), arrowCursor],
            CursorStyle::IBeam => msg_send![class!(NSCursor), IBeamCursor],
            CursorStyle::Crosshair => msg_send![class!(NSCursor), crosshairCursor],
            CursorStyle::ClosedHand => msg_send![class!(NSCursor), closedHandCursor],
            CursorStyle::OpenHand => msg_send![class!(NSCursor), openHandCursor],
            CursorStyle::PointingHand => msg_send![class!(NSCursor), pointingHandCursor],
            CursorStyle::ResizeLeftRight => msg_send![class!(NSCursor), resizeLeftRightCursor],
            CursorStyle::ResizeUpDown => msg_send![class!(NSCursor), resizeUpDownCursor],
            CursorStyle::ResizeLeft => msg_send![class!(NSCursor), resizeLeftCursor],
            CursorStyle::ResizeRight => msg_send![class!(NSCursor), resizeRightCursor],
            CursorStyle::ResizeColumn => msg_send![class!(NSCursor), resizeLeftRightCursor],
            CursorStyle::ResizeRow => msg_send![class!(NSCursor), resizeUpDownCursor],
            CursorStyle::ResizeUp => msg_send![class!(NSCursor), resizeUpCursor],
            CursorStyle::ResizeDown => msg_send![class!(NSCursor), resizeDownCursor],

            // Undocumented, private class methods:
            // https://stackoverflow.com/questions/27242353/cocoa-predefined-resize-mouse-cursor
            CursorStyle::ResizeUpLeftDownRight => {
                msg_send![class!(NSCursor), _windowResizeNorthWestSouthEastCursor]
            }
            CursorStyle::ResizeUpRightDownLeft => {
                msg_send![class!(NSCursor), _windowResizeNorthEastSouthWestCursor]
            }

            CursorStyle::IBeamCursorForVerticalLayout => {
                msg_send![class!(NSCursor), IBeamCursorForVerticalLayout]
            }
            CursorStyle::OperationNotAllowed => {
                msg_send![class!(NSCursor), operationNotAllowedCursor]
            }
            CursorStyle::DragLink => msg_send![class!(NSCursor), dragLinkCursor],
            CursorStyle::DragCopy => msg_send![class!(NSCursor), dragCopyCursor],
            CursorStyle::ContextualMenu => msg_send![class!(NSCursor), contextualMenuCursor],
        };

        this.addCursorRect_cursor(this.bounds(), &cursor);
    }
}

extern "C" fn handle_key_equivalent(this: &NSView, _: Sel, native_event: &NSEvent) -> Bool {
    Bool::new(handle_key_event(this, native_event, true))
}

extern "C" fn handle_key_down(this: &NSView, _: Sel, native_event: &NSEvent) {
    handle_key_event(this, native_event, false);
}

extern "C" fn handle_key_up(this: &NSView, _: Sel, native_event: &NSEvent) {
    handle_key_event(this, native_event, false);
}

// Things to test if you're modifying this method:
//  U.S. layout:
//   - The IME consumes characters like 'j' and 'k', which makes paging through `less` in
//     the terminal behave incorrectly by default. This behavior should be patched by our
//     IME integration
//   - `alt-t` should open the tasks menu
//   - In vim mode, this keybinding should work:
//     ```
//        {
//          "context": "Editor && vim_mode == insert",
//          "bindings": {"j j": "vim::NormalBefore"}
//        }
//     ```
//     and typing 'j k' in insert mode with this keybinding should insert the two characters
//  Brazilian layout:
//   - `" space` should create an unmarked quote
//   - `" backspace` should delete the marked quote
//   - `" "`should create an unmarked quote and a second marked quote
//   - `" up` should insert a quote, unmark it, and move up one line
//   - `" cmd-down` should insert a quote, unmark it, and move to the end of the file
//   - `cmd-ctrl-space` and clicking on an emoji should type it
//  Czech (QWERTY) layout:
//   - in vim mode `option-4`  should go to end of line (same as $)
//  Japanese (Romaji) layout:
//   - type `a i left down up enter enter` should create an unmarked text "愛"
//   - In vim mode with `jj` bound to `vim::NormalBefore` in insert mode, typing 'j i' with
//     Japanese IME should produce "じ" (ji), not "jい"

/// Returns true if the current keyboard input source is a composition-based IME
/// (e.g. Japanese Hiragana, Korean, Chinese Pinyin) that produces non-ASCII output.
///
/// This checks two properties:
/// 1. The source type is `kTISTypeKeyboardInputMode` (an IME input mode, not a plain
///    keyboard layout). This excludes non-ASCII layouts like Armenian and Ukrainian
///    that map keys directly without composition.
/// 2. The source is not ASCII-capable, which excludes modes like Japanese Romaji that
///    produce ASCII characters and should allow multi-stroke keybindings like `jj`.
unsafe fn is_ime_input_source_active() -> bool {
    unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return false;
        }

        let source_type =
            TISGetInputSourceProperty(source, kTISPropertyInputSourceType as *const c_void);
        let is_input_mode = !source_type.is_null()
            && CFEqual(
                source_type as CFTypeRef,
                kTISTypeKeyboardInputMode as CFTypeRef,
            ) != 0;

        let is_ascii = TISGetInputSourceProperty(
            source,
            kTISPropertyInputSourceIsASCIICapable as *const c_void,
        );
        let is_ascii_capable = !is_ascii.is_null() && CFBooleanGetValue(is_ascii as CFBooleanRef);

        CFRelease(source as CFTypeRef);

        is_input_mode && !is_ascii_capable
    }
}

/// Hands an event to the input method, which says whether it took it.
fn handle_event_in_input_context(view: &NSView, native_event: &NSEvent) -> bool {
    view.inputContext()
        .is_some_and(|input_context| input_context.handleEvent(native_event))
}

fn handle_key_event(this: &NSView, native_event: &NSEvent, key_equivalent: bool) -> bool {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();

    let window_height = lock.content_size().height;
    let event = platform_input_from_native(native_event, Some(window_height));

    let Some(event) = event else {
        return false;
    };

    let run_callback = |event: PlatformInput| -> bool {
        let mut callback = window_state.as_ref().lock().event_callback.take();
        let handled = callback
            .as_mut()
            .is_some_and(|callback| !callback(event).propagate);
        window_state.as_ref().lock().event_callback = callback;
        handled
    };

    match event {
        PlatformInput::KeyDown(key_down_event) => {
            // For certain keystrokes, macOS will first dispatch a "key equivalent" event.
            // If that event isn't handled, it will then dispatch a "key down" event. GPUI
            // makes no distinction between these two types of events, so we need to ignore
            // the "key down" event if we've already just processed its "key equivalent" version.
            if key_equivalent {
                lock.last_key_equivalent = Some(key_down_event.clone());
            } else if lock.last_key_equivalent.take().as_ref() == Some(&key_down_event) {
                return false;
            }

            drop(lock);

            let is_composing =
                with_input_handler(this, |input_handler| input_handler.marked_text_range())
                    .flatten()
                    .is_some();

            // If we're composing, send the key to the input handler first;
            // otherwise we only send to the input handler if we don't have a matching binding.
            // The input handler may call `do_command_by_selector` if it doesn't know how to handle
            // a key. If it does so, it will return YES so we won't send the key twice.
            // We also do this for non-printing keys (like arrow keys and escape) as the IME menu
            // may need them even if there is no marked text;
            // however we skip keys with control or the input handler adds control-characters to the buffer.
            // and keys with function, as the input handler swallows them.
            // and keys with platform (Cmd), so that Cmd+key events (e.g. Cmd+`) are not
            // consumed by the IME on non-QWERTY / dead-key layouts.
            // We also send printable keys to the IME first when an IME input source (e.g. Japanese,
            // Korean, Chinese) is active and the input handler accepts text input. This prevents
            // multi-stroke keybindings like `jj` from intercepting keys that the IME should compose
            // (e.g. typing 'ji' should produce 'じ', not 'jい'). If the IME doesn't handle the key,
            // it calls `doCommandBySelector:` which routes it back to keybinding matching.
            let is_ime_printable_key = !is_composing
                && key_down_event
                    .keystroke
                    .key_char
                    .as_ref()
                    .is_some_and(|key_char| key_char.chars().all(|c| !c.is_control()))
                && !key_down_event.keystroke.modifiers.control
                && !key_down_event.keystroke.modifiers.function
                && !key_down_event.keystroke.modifiers.platform
                && unsafe { is_ime_input_source_active() }
                && with_input_handler(this, |input_handler| {
                    input_handler.query_prefers_ime_for_printable_keys()
                })
                .unwrap_or(false);

            if is_composing
                || is_ime_printable_key
                || (key_down_event.keystroke.key_char.is_none()
                    && !key_down_event.keystroke.modifiers.control
                    && !key_down_event.keystroke.modifiers.function
                    && !key_down_event.keystroke.modifiers.platform)
            {
                {
                    let mut lock = window_state.as_ref().lock();
                    lock.keystroke_for_do_command = Some(key_down_event.keystroke.clone());
                    lock.do_command_handled.take();
                    drop(lock);
                }

                let handled = handle_event_in_input_context(this, native_event);
                window_state.as_ref().lock().keystroke_for_do_command.take();
                if let Some(handled) = window_state.as_ref().lock().do_command_handled.take() {
                    return handled;
                } else if handled {
                    return true;
                }

                return run_callback(PlatformInput::KeyDown(key_down_event));
            }

            if run_callback(PlatformInput::KeyDown(key_down_event.clone())) {
                return true;
            }

            if key_down_event.is_held
                && let Some(key_char) = key_down_event.keystroke.key_char.as_ref()
            {
                let handled = with_input_handler(this, |input_handler| {
                    if !input_handler.apple_press_and_hold_enabled() {
                        input_handler.replace_text_in_range(None, key_char);
                        return true;
                    }
                    false
                });
                if handled == Some(true) {
                    return true;
                }
            }

            // Don't send key equivalents to the input handler if there are key modifiers other
            // than Function key, or macOS shortcuts like cmd-` will stop working.
            if key_equivalent && key_down_event.keystroke.modifiers != Modifiers::function() {
                return false;
            }

            handle_event_in_input_context(this, native_event)
        }

        PlatformInput::KeyUp(_) => {
            drop(lock);
            run_callback(event)
        }

        _ => false,
    }
}

extern "C" fn handle_view_event(this: &NSView, _: Sel, native_event: &NSEvent) {
    let window_state = unsafe { get_window_state(this) };
    let weak_window_state = Arc::downgrade(&window_state);
    let mut lock = window_state.as_ref().lock();
    let window_height = lock.content_size().height;
    match native_event.r#type() {
        NSEventType::LeftMouseDown => {
            // AppKit owns `native_event` for the callback; retain it so the drag session can still
            // be started later, once the pointer leaves the window.
            lock.last_left_mouse_down_event = Some(native_event.retain());
        }
        NSEventType::LeftMouseUp => {
            lock.last_left_mouse_down_event = None;
        }
        _ => {}
    }
    let event = platform_input_from_native(native_event, Some(window_height));

    if let Some(mut event) = event {
        // AppKit unhides the cursor on the next mouse movement; mirror that here.
        if matches!(
            event,
            PlatformInput::MouseMove(_)
                | PlatformInput::MouseDown(_)
                | PlatformInput::MouseUp(_)
                | PlatformInput::MousePressure(_)
                | PlatformInput::MouseExited(_)
                | PlatformInput::ScrollWheel(_)
                | PlatformInput::Pinch(_)
        ) {
            lock.cursor_visible.store(true, Ordering::Relaxed);
        }

        match &mut event {
            PlatformInput::MouseDown(
                event @ MouseDownEvent {
                    button: MouseButton::Left,
                    modifiers: Modifiers { control: true, .. },
                    ..
                },
            ) => {
                // On mac, a ctrl-left click should be handled as a right click.
                *event = MouseDownEvent {
                    button: MouseButton::Right,
                    modifiers: Modifiers {
                        control: false,
                        ..event.modifiers
                    },
                    click_count: 1,
                    ..*event
                };
            }

            // Handles focusing click.
            PlatformInput::MouseDown(
                event @ MouseDownEvent {
                    button: MouseButton::Left,
                    ..
                },
            ) if (lock.first_mouse) => {
                *event = MouseDownEvent {
                    first_mouse: true,
                    ..*event
                };
                lock.first_mouse = false;
            }

            // Because we map a ctrl-left_down to a right_down -> right_up let's ignore
            // the ctrl-left_up to avoid having a mismatch in button down/up events if the
            // user is still holding ctrl when releasing the left mouse button
            PlatformInput::MouseUp(
                event @ MouseUpEvent {
                    button: MouseButton::Left,
                    modifiers: Modifiers { control: true, .. },
                    ..
                },
            ) => {
                *event = MouseUpEvent {
                    button: MouseButton::Right,
                    modifiers: Modifiers {
                        control: false,
                        ..event.modifiers
                    },
                    click_count: 1,
                    ..*event
                };
            }

            _ => {}
        };

        match &event {
            PlatformInput::MouseDown(_) => {
                drop(lock);
                handle_event_in_input_context(this, native_event);
                lock = window_state.as_ref().lock();
            }
            PlatformInput::MouseMove(
                event @ MouseMoveEvent {
                    pressed_button: Some(_),
                    ..
                },
            ) => {
                // Synthetic drag is used for selecting long buffer contents while buffer is being scrolled.
                // External file drag and drop is able to emit its own synthetic mouse events which will conflict
                // with these ones.
                if !lock.external_files_dragged {
                    lock.synthetic_drag_counter += 1;
                    let executor = lock.foreground_executor.clone();
                    executor
                        .spawn(synthetic_drag(
                            weak_window_state,
                            lock.synthetic_drag_counter,
                            event.clone(),
                            lock.background_executor.clone(),
                        ))
                        .detach();
                }
            }

            PlatformInput::MouseUp(MouseUpEvent { .. }) => {
                lock.synthetic_drag_counter += 1;
            }

            PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers,
                capslock,
            }) => {
                // Only raise modifiers changed event when they have actually changed
                if let Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: prev_modifiers,
                    capslock: prev_capslock,
                })) = &lock.previous_modifiers_changed_event
                    && prev_modifiers == modifiers
                    && prev_capslock == capslock
                {
                    return;
                }

                lock.previous_modifiers_changed_event = Some(event.clone());
            }

            _ => {}
        }

        if let Some(mut callback) = lock.event_callback.take() {
            drop(lock);
            callback(event);
            window_state.lock().event_callback = Some(callback);
        }
    }
}

extern "C" fn window_did_change_occlusion_state(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let lock = &mut *window_state.lock();
    if lock
        .native_window()
        .occlusionState()
        .contains(NSWindowOcclusionState::Visible)
    {
        lock.move_traffic_light();
        lock.start_display_link();
    } else {
        lock.stop_display_link();
    }
}

extern "C" fn window_did_resize(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    window_state.as_ref().lock().move_traffic_light();
}

extern "C" fn window_will_enter_fullscreen(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    lock.fullscreen_restore_bounds = lock.bounds();
    lock.is_exiting_fullscreen = false;
    lock.pre_fullscreen_traffic_light_frames = lock.traffic_light_frames;
    lock.restore_traffic_light();

    if is_macos_version_at_least(15, 3) {
        lock.native_window().setTitlebarAppearsTransparent(false);
    }
}

extern "C" fn window_will_exit_fullscreen(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    lock.is_exiting_fullscreen = true;

    if is_macos_version_at_least(15, 3) && lock.transparent_titlebar {
        lock.native_window().setTitlebarAppearsTransparent(true);
    }

    lock.move_traffic_light();
}

extern "C" fn window_did_fail_to_exit_fullscreen(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    lock.is_exiting_fullscreen = false;
    lock.restore_traffic_light();
}

extern "C" fn window_did_exit_fullscreen(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    // SAFETY: This method is registered only on GPUI window classes, which initialize
    // WINDOW_STATE_IVAR with an Arc<Mutex<MacWindowState>> during window creation.
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    lock.is_exiting_fullscreen = false;
    // Moving the buttons during the transition captures their fullscreen frames.
    // Keep using the native windowed frames when restoring them on the next entry.
    lock.traffic_light_frames = lock.pre_fullscreen_traffic_light_frames.take();
    lock.move_traffic_light();
}

fn is_macos_version_at_least(major: NSInteger, minor: NSInteger) -> bool {
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
        majorVersion: major,
        minorVersion: minor,
        patchVersion: 0,
    })
}

extern "C" fn window_did_move(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    if let Some(mut callback) = lock.moved_callback.take() {
        drop(lock);
        callback();
        window_state.lock().moved_callback = Some(callback);
    }
}

// Update the window scale factor and drawable size, and call the resize callback if any.
fn update_window_scale_factor(window_state: &Arc<Mutex<MacWindowState>>) {
    let mut lock = window_state.as_ref().lock();
    let scale_factor = lock.scale_factor();
    let size = lock.content_size();
    let drawable_size = size.to_device_pixels(scale_factor);
    if let Some(layer) = lock.renderer.layer() {
        layer.set_contents_scale(scale_factor as f64);
    }

    lock.renderer.update_drawable_size(drawable_size);

    if let Some(mut callback) = lock.resize_callback.take() {
        let content_size = lock.content_size();
        let scale_factor = lock.scale_factor();
        drop(lock);
        callback(content_size, scale_factor);
        window_state.as_ref().lock().resize_callback = Some(callback);
    };
}

extern "C" fn window_did_change_screen(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    lock.start_display_link();
    drop(lock);
    update_window_scale_factor(&window_state);
}

extern "C" fn window_did_change_key_status(this: &AnyObject, selector: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let lock = window_state.lock();
    let is_active = lock.native_window().isKeyWindow();

    // AppKit also unhides the cursor on activation changes, so mirror that here.
    lock.cursor_visible.store(true, Ordering::Relaxed);

    // When opening a pop-up while the application isn't active, Cocoa sends a spurious
    // `windowDidBecomeKey` message to the previous key window even though that window
    // isn't actually key. This causes a bug if the application is later activated while
    // the pop-up is still open, making it impossible to activate the previous key window
    // even if the pop-up gets closed. The only way to activate it again is to de-activate
    // the app and re-activate it, which is a pretty bad UX.
    // The following code detects the spurious event and invokes `resignKeyWindow`:
    // in theory, we're not supposed to invoke this method manually but it balances out
    // the spurious `becomeKeyWindow` event and helps us work around that bug.
    if selector == sel!(windowDidBecomeKey:) && !is_active {
        let native_window = lock.native_window().retain();
        drop(lock);
        native_window.resignKeyWindow();
        return;
    }

    let executor = lock.foreground_executor.clone();
    drop(lock);

    let a11y_events = {
        let mut lock = window_state.lock();
        lock.accesskit_adapter
            .as_mut()
            .and_then(|adapter| adapter.update_view_focus_state(is_active))
    };
    if let Some(events) = a11y_events {
        events.raise();
    }

    // When a window becomes active, trigger an immediate synchronous frame request to prevent
    // tab flicker when switching between windows in native tabs mode.
    //
    // This is only done on subsequent activations (not the first) to ensure the initial focus
    // path is properly established. Without this guard, the focus state would remain unset until
    // the first mouse click, causing keybindings to be non-functional.
    if selector == sel!(windowDidBecomeKey:) && is_active {
        let window_state = unsafe { get_window_state(this) };
        let mut lock = window_state.lock();

        if lock.activated_least_once {
            if let Some(mut callback) = lock.request_frame_callback.take() {
                lock.renderer.set_presents_with_transaction(true);
                lock.stop_display_link();
                lock.frame_requests_paused = false;
                drop(lock);
                callback(Default::default());

                let mut lock = window_state.lock();
                lock.request_frame_callback = Some(callback);
                lock.renderer.set_presents_with_transaction(false);
                if !lock.frame_requests_paused {
                    lock.start_display_link();
                }
            }
        } else {
            lock.activated_least_once = true;
        }
    }

    executor
        .spawn(async move {
            let mut lock = window_state.as_ref().lock();
            if is_active {
                lock.move_traffic_light();
            }

            if let Some(mut callback) = lock.activate_callback.take() {
                drop(lock);
                callback(is_active);
                window_state.lock().activate_callback = Some(callback);
            };
        })
        .detach();
}

extern "C" fn window_should_close(this: &AnyObject, _: Sel, _: *mut AnyObject) -> Bool {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    if let Some(mut callback) = lock.should_close_callback.take() {
        drop(lock);
        let should_close = callback();
        window_state.lock().should_close_callback = Some(callback);
        Bool::new(should_close)
    } else {
        Bool::YES
    }
}

extern "C" fn close_window(this: &NSWindow, _: Sel) {
    unsafe {
        let (close_callback, simple_fullscreen_state) = {
            let window_state = get_window_state(this);
            let mut lock = window_state.as_ref().lock();
            lock.closed.store(true, Ordering::Release);
            (
                lock.close_callback.take(),
                lock.simple_fullscreen_state.take(),
            )
        };

        if simple_fullscreen_state.is_some() {
            pop_simple_fullscreen_presentation_options(this.mtm());
        }

        if let Some(callback) = close_callback {
            callback();
        }

        let _: () = msg_send![super(this, class!(NSWindow)), close];
    }
}

extern "C" fn make_backing_layer(this: &AnyObject, _: Sel) -> *mut AnyObject {
    let window_state = unsafe { get_window_state(this) };
    let window_state = window_state.as_ref().lock();
    window_state.renderer.layer_ptr().cast()
}

extern "C" fn view_did_change_backing_properties(this: &AnyObject, _: Sel) {
    let window_state = unsafe { get_window_state(this) };
    update_window_scale_factor(&window_state);
}

extern "C" fn set_frame_size(this: &NSView, _: Sel, size: NSSize) {
    fn convert(value: NSSize) -> Size<Pixels> {
        Size {
            width: px(value.width as f32),
            height: px(value.height as f32),
        }
    }

    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();

    let new_size = convert(size);
    let old_size = convert(this.frame().size);

    if old_size == new_size {
        return;
    }

    unsafe {
        let _: () = msg_send![super(this, class!(NSView)), setFrameSize: size];
    }

    let scale_factor = lock.scale_factor();
    let drawable_size = new_size.to_device_pixels(scale_factor);
    lock.renderer.update_drawable_size(drawable_size);

    if let Some(mut callback) = lock.resize_callback.take() {
        let content_size = lock.content_size();
        let scale_factor = lock.scale_factor();
        drop(lock);
        callback(content_size, scale_factor);
        window_state.lock().resize_callback = Some(callback);
    };
}

extern "C" fn display_layer(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.lock();
    if let Some(mut callback) = lock.request_frame_callback.take() {
        lock.renderer.set_presents_with_transaction(true);
        lock.stop_display_link();
        lock.frame_requests_paused = false;
        drop(lock);
        callback(Default::default());

        let mut lock = window_state.lock();
        lock.request_frame_callback = Some(callback);
        lock.renderer.set_presents_with_transaction(false);
        if !lock.frame_requests_paused {
            lock.start_display_link();
        }
    }
}

extern "C" fn step(view: *mut c_void) {
    // SAFETY: The frame source is given the view of the window that it belongs to.
    let window_state = unsafe { get_window_state(&*view.cast::<AnyObject>()) };
    let mut lock = window_state.lock();

    if let Some(mut callback) = lock.request_frame_callback.take() {
        drop(lock);
        callback(Default::default());
        window_state.lock().request_frame_callback = Some(callback);
    }
}

/// The range that stands for there being none.
fn missing_range() -> NSRange {
    NSRange::new(NSNotFound as usize, 0)
}

fn range_from_native(range: NSRange) -> Option<Range<usize>> {
    (range.location != NSNotFound as usize).then(|| range.into())
}

extern "C" fn valid_attributes_for_marked_text(
    _: &AnyObject,
    _: Sel,
) -> *mut NSArray<NSAttributedStringKey> {
    Retained::autorelease_ptr(NSArray::new())
}

extern "C" fn has_marked_text(this: &AnyObject, _: Sel) -> Bool {
    let has_marked_text_result =
        with_input_handler(this, |input_handler| input_handler.marked_text_range()).flatten();

    Bool::new(has_marked_text_result.is_some())
}

extern "C" fn marked_range(this: &AnyObject, _: Sel) -> NSRange {
    let marked_range_result =
        with_input_handler(this, |input_handler| input_handler.marked_text_range()).flatten();

    marked_range_result.map_or(missing_range(), |range| range.into())
}

extern "C" fn selected_range(this: &AnyObject, _: Sel) -> NSRange {
    let selected_range_result = with_input_handler(this, |input_handler| {
        input_handler.selected_text_range(false)
    })
    .flatten();

    selected_range_result.map_or(missing_range(), |selection| selection.range.into())
}

extern "C" fn first_rect_for_character_range(
    this: &AnyObject,
    _: Sel,
    range: NSRange,
    _: *mut NSRange,
) -> NSRect {
    let frame = get_frame(this);
    with_input_handler(this, |input_handler| {
        input_handler.bounds_for_range(range_from_native(range)?)
    })
    .flatten()
    .map_or(NSRect::ZERO, |bounds| {
        NSRect::new(
            NSPoint::new(
                frame.origin.x + bounds.origin.x.as_f32() as f64,
                frame.origin.y + frame.size.height
                    - bounds.origin.y.as_f32() as f64
                    - bounds.size.height.as_f32() as f64,
            ),
            NSSize::new(
                bounds.size.width.as_f32() as f64,
                bounds.size.height.as_f32() as f64,
            ),
        )
    })
}

fn get_frame(this: &AnyObject) -> NSRect {
    let state = unsafe { get_window_state(this) };
    let lock = state.lock();
    let window = lock.native_window();
    let mut frame = window.frame();
    if !window
        .styleMask()
        .contains(NSWindowStyleMask::FullSizeContentView)
    {
        frame.origin.y -= frame.size.height - window.contentLayoutRect().size.height;
    }
    frame
}

/// The text that an input method hands over, either plain or with attributes.
fn text_from_input_method(text: Option<&AnyObject>) -> String {
    let Some(text) = text else {
        return String::new();
    };
    if let Some(text) = text.downcast_ref::<NSAttributedString>() {
        text.string().to_string()
    } else if let Some(text) = text.downcast_ref::<NSString>() {
        text.to_string()
    } else {
        log::error!("an input method handed over something that is not text: {text:?}");
        String::new()
    }
}

extern "C" fn insert_text(
    this: &AnyObject,
    _: Sel,
    text: Option<&AnyObject>,
    replacement_range: NSRange,
) {
    let text = text_from_input_method(text);
    let replacement_range = range_from_native(replacement_range);
    with_input_handler(this, |input_handler| {
        input_handler.replace_text_in_range(replacement_range, &text)
    });
}

extern "C" fn set_marked_text(
    this: &AnyObject,
    _: Sel,
    text: Option<&AnyObject>,
    selected_range: NSRange,
    replacement_range: NSRange,
) {
    let text = text_from_input_method(text);
    let selected_range = range_from_native(selected_range);
    let replacement_range = range_from_native(replacement_range);
    with_input_handler(this, |input_handler| {
        input_handler.replace_and_mark_text_in_range(replacement_range, &text, selected_range)
    });
}

extern "C" fn unmark_text(this: &AnyObject, _: Sel) {
    with_input_handler(this, |input_handler| input_handler.unmark_text());
}

extern "C" fn attributed_substring_for_proposed_range(
    this: &AnyObject,
    _: Sel,
    range: NSRange,
    actual_range: *mut NSRange,
) -> *mut NSAttributedString {
    with_input_handler(this, |input_handler| {
        let range = range_from_native(range)?;
        if range.is_empty() {
            return None;
        }
        let mut adjusted: Option<Range<usize>> = None;

        let selected_text = input_handler.text_for_range(range.clone(), &mut adjusted)?;
        if let Some(adjusted) = adjusted
            && adjusted != range
            && !actual_range.is_null()
        {
            // SAFETY: AppKit gives a place to write the range to, or null.
            unsafe { actual_range.write(NSRange::from(adjusted)) };
        }
        Some(NSAttributedString::from_nsstring(&NSString::from_str(
            &selected_text,
        )))
    })
    .flatten()
    .map_or(ptr::null_mut(), Retained::autorelease_ptr)
}

// We ignore which selector it asks us to do because the user may have
// bound the shortcut to something else.
extern "C" fn do_command_by_selector(this: &AnyObject, _: Sel, _: Sel) {
    let state = unsafe { get_window_state(this) };
    let mut lock = state.as_ref().lock();
    let keystroke = lock.keystroke_for_do_command.take();
    let mut event_callback = lock.event_callback.take();
    drop(lock);

    if let Some((keystroke, callback)) = keystroke.zip(event_callback.as_mut()) {
        let handled = (callback)(PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        }));
        state.as_ref().lock().do_command_handled = Some(!handled.propagate);
    }

    state.as_ref().lock().event_callback = event_callback;
}

extern "C" fn view_did_change_effective_appearance(this: &AnyObject, _: Sel) {
    unsafe {
        let state = get_window_state(this);
        let appearance_changed_callback = {
            let mut lock = state.as_ref().lock();
            lock.appearance_changed_callback.take()
        };

        if let Some(mut callback) = appearance_changed_callback {
            callback();
            state.lock().appearance_changed_callback = Some(callback);
        }

        // AppKit can relayout the standard traffic light buttons as part of
        // applying a new appearance, so reapply GPUI's custom position.
        state.lock().move_traffic_light();
    }
}

extern "C" fn accepts_first_mouse(this: &AnyObject, _: Sel, _: *mut AnyObject) -> Bool {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    lock.first_mouse = true;
    Bool::YES
}

// Reports which region of the view AppKit should treat as app-owned titlebar content
// (rather than a system-owned window-move region). When `app_owns_titlebar_drag` is
// true, we claim the entire view so AppKit neither drags the window from the titlebar
// nor waits to disambiguate double-clicks before delivering titlebar clicks (the macOS
// 27 delay); such windows implement dragging themselves via [`Window::start_window_move`].
// Otherwise we return an empty rect so AppKit's native titlebar dragging keeps working.
// This is independent of `NSWindow.isMovable`, so the Window-menu tiling items stay
// enabled regardless.
extern "C" fn opaque_rect_for_window_move_when_in_titlebar(this: &NSView, _: Sel) -> NSRect {
    let window_state = unsafe { get_window_state(this) };
    let app_owns_titlebar_drag = window_state.as_ref().lock().app_owns_titlebar_drag;
    if app_owns_titlebar_drag {
        this.bounds()
    } else {
        NSRect::ZERO
    }
}

extern "C" fn character_index_for_point(this: &AnyObject, _: Sel, position: NSPoint) -> usize {
    let position = screen_point_to_gpui_point(this, position);
    with_input_handler(this, |input_handler| {
        input_handler.character_index_for_point(position)
    })
    .flatten()
    .unwrap_or(NSNotFound as usize)
}

fn screen_point_to_gpui_point(this: &AnyObject, position: NSPoint) -> Point<Pixels> {
    let frame = get_frame(this);
    let window_x = position.x - frame.origin.x;
    let window_y = frame.size.height - (position.y - frame.origin.y);

    point(px(window_x as f32), px(window_y as f32))
}

type DraggingInfo = ProtocolObject<dyn NSDraggingInfo>;

fn is_drag_from_this_window(this: &AnyObject, dragging_info: &DraggingInfo) -> bool {
    dragging_info
        .draggingSource()
        .is_some_and(|source| ptr::eq(&*source, this))
}

extern "C" fn dragging_entered(
    this: &AnyObject,
    _: Sel,
    dragging_info: &DraggingInfo,
) -> NSDragOperation {
    let is_source_window = is_drag_from_this_window(this, dragging_info);
    let window_state = unsafe { get_window_state(this) };
    let position = drag_event_position(&window_state, dragging_info);
    let paths = file_paths(&dragging_info.draggingPasteboard());
    if !paths.is_empty()
        && send_file_drop_event(
            window_state,
            FileDropEvent::Entered {
                position,
                paths: ExternalPaths(paths),
            },
        )
    {
        if is_source_window {
            return NSDragOperation::Move;
        }
        return NSDragOperation::Copy;
    }
    NSDragOperation::None
}

extern "C" fn dragging_updated(
    this: &AnyObject,
    _: Sel,
    dragging_info: &DraggingInfo,
) -> NSDragOperation {
    let is_source_window = is_drag_from_this_window(this, dragging_info);
    let window_state = unsafe { get_window_state(this) };
    let position = drag_event_position(&window_state, dragging_info);
    if send_file_drop_event(window_state, FileDropEvent::Pending { position }) {
        if is_source_window {
            NSDragOperation::Move
        } else {
            NSDragOperation::Copy
        }
    } else {
        NSDragOperation::None
    }
}

extern "C" fn dragging_exited(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    send_file_drop_event(window_state, FileDropEvent::Exited);
}

extern "C" fn perform_drag_operation(
    this: &AnyObject,
    _: Sel,
    dragging_info: &DraggingInfo,
) -> Bool {
    let window_state = unsafe { get_window_state(this) };
    let position = drag_event_position(&window_state, dragging_info);
    Bool::new(send_file_drop_event(
        window_state,
        FileDropEvent::Submit { position },
    ))
}

extern "C" fn conclude_drag_operation(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    send_file_drop_event(window_state, FileDropEvent::Exited);
}

extern "C" fn dragging_session_source_operation_mask(
    _: &AnyObject,
    _: Sel,
    _: *mut AnyObject,
    context: NSDraggingContext,
) -> NSDragOperation {
    let operation = match context {
        NSDraggingContext::OutsideApplication => NSDragOperation::Copy,
        _ => NSDragOperation::Copy | NSDragOperation::Move,
    };
    log::debug!(
        "dragging_session_source_operation_mask: context={context:?}, operation={operation:?}"
    );
    operation
}

extern "C" fn dragging_session_ended(
    this: &AnyObject,
    _: Sel,
    _: *mut AnyObject,
    _: NSPoint,
    operation: NSDragOperation,
) {
    log::debug!("dragging_session_ended operation={operation:?}");
    // SAFETY: AppKit invokes this selector on the GPUIWindow instance registered in build_classes,
    // which always has WINDOW_STATE_IVAR initialized to the owning MacWindowState.
    let window_state = unsafe { get_window_state(this) };
    {
        let mut lock = window_state.lock();
        lock.synthetic_drag_counter += 1;
        lock.last_left_mouse_down_event = None;
    }
    send_file_drop_event(window_state, FileDropEvent::Ended);
}

async fn synthetic_drag(
    window_state: Weak<Mutex<MacWindowState>>,
    drag_id: usize,
    event: MouseMoveEvent,
    executor: BackgroundExecutor,
) {
    loop {
        executor.timer(Duration::from_millis(16)).await;
        if let Some(window_state) = window_state.upgrade() {
            let mut lock = window_state.lock();
            if lock.synthetic_drag_counter == drag_id {
                if let Some(mut callback) = lock.event_callback.take() {
                    drop(lock);
                    callback(PlatformInput::MouseMove(event.clone()));
                    window_state.lock().event_callback = Some(callback);
                }
            } else {
                break;
            }
        }
    }
}

/// Sends the specified FileDropEvent using `PlatformInput::FileDrop` to the window
/// state and updates the window state according to the event passed.
fn send_file_drop_event(
    window_state: Arc<Mutex<MacWindowState>>,
    file_drop_event: FileDropEvent,
) -> bool {
    let external_files_dragged = match file_drop_event {
        FileDropEvent::Entered { .. } => Some(true),
        FileDropEvent::Exited | FileDropEvent::Ended => Some(false),
        _ => None,
    };

    let mut lock = window_state.lock();
    if let Some(mut callback) = lock.event_callback.take() {
        drop(lock);
        callback(PlatformInput::FileDrop(file_drop_event));
        let mut lock = window_state.lock();
        lock.event_callback = Some(callback);
        if let Some(external_files_dragged) = external_files_dragged {
            lock.external_files_dragged = external_files_dragged;
        }
        true
    } else {
        false
    }
}

fn drag_event_position(
    window_state: &Mutex<MacWindowState>,
    dragging_info: &DraggingInfo,
) -> Point<Pixels> {
    convert_mouse_position(
        dragging_info.draggingLocation(),
        window_state.lock().content_size().height,
    )
}

fn with_input_handler<F, R>(window: &AnyObject, f: F) -> Option<R>
where
    F: FnOnce(&mut PlatformInputHandler) -> R,
{
    let window_state = unsafe { get_window_state(window) };
    let mut lock = window_state.as_ref().lock();
    if let Some(mut input_handler) = lock.input_handler.take() {
        drop(lock);
        let result = f(&mut input_handler);
        window_state.lock().input_handler = Some(input_handler);
        Some(result)
    } else {
        None
    }
}

extern "C" fn blurred_view_init_with_frame(
    this: *mut AnyObject,
    _: Sel,
    frame: NSRect,
) -> *mut AnyObject {
    // SAFETY: `this` is a new instance of BLURRED_VIEW_CLASS, whose superclass this initializes.
    // The result is a view, which is what the caller gets to own.
    unsafe {
        let view: *mut AnyObject =
            msg_send![super(this, class!(NSVisualEffectView)), initWithFrame: frame];
        if let Some(view) = view.cast::<NSVisualEffectView>().as_ref() {
            // On macOS 26+, `Selection` no longer vends the `CABackdropLayer` this view relies on.
            view.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
            view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            view.setState(NSVisualEffectState::Active);
        }
        view
    }
}

extern "C" fn blurred_view_update_layer(this: &NSView, _: Sel) {
    unsafe {
        let _: () = msg_send![super(this, class!(NSVisualEffectView)), updateLayer];
    }
    if let Some(layer) = this.layer() {
        remove_layer_background(&layer);
        // Mission Control snapshots omit backdrop layers; keep them reading as a dark surface.
        layer.setBackgroundColor(Some(&NSColor::blackColor().CGColor()));
    }
}

fn remove_layer_background(layer: &CALayer) {
    layer.setBackgroundColor(None);

    if layer.class().name() == c"CAChameleonLayer" {
        // Remove the desktop tinting effect.
        layer.setHidden(true);
        return;
    }

    // SAFETY: The filters are put back as they are, except for the radius of a blur, which is a
    // number.
    unsafe {
        if let Some(filters) = layer.filters() {
            let filters = filters.to_vec();
            let description_contains = |filter: &AnyObject, text: &str| {
                let description: Retained<NSString> = msg_send![filter, description];
                description.to_string().contains(text)
            };
            if let Some(blur) = filters
                .iter()
                .find(|filter| description_contains(filter, "Blur"))
            {
                let _: () = msg_send![
                    &**blur,
                    setValue: &*NSNumber::new_f64(60.),
                    forKey: &*NSString::from_str("inputRadius"),
                ];
                layer.setFilters(Some(&NSArray::from_retained_slice(&filters)));
            }
            // Remove the increased saturation.
            // The effect of a `CAFilter` or `CIFilter` is determined by its name, and the
            // `description` reflects its name and some parameters. Currently `NSVisualEffectView`
            // uses a `CAFilter` named "colorSaturate". If one day they switch to `CIFilter`, the
            // `description` will still contain "Saturat" ("... inputSaturation = ...").
            if let Some(saturation) = filters
                .iter()
                .position(|filter| description_contains(filter, "Saturat"))
            {
                let mut filters = filters;
                filters.remove(saturation);
                layer.setFilters(Some(&NSArray::from_retained_slice(&filters)));
            }
        }

        if let Some(sublayers) = layer.sublayers() {
            for sublayer in &sublayers {
                remove_layer_background(&sublayer);
            }
        }
    }
}

extern "C" fn add_titlebar_accessory_view_controller(
    this: &AnyObject,
    _: Sel,
    view_controller: &NSViewController,
) {
    unsafe {
        let _: () = msg_send![
            super(this, class!(NSWindow)),
            addTitlebarAccessoryViewController: view_controller
        ];
    }

    // Hide the native tab bar and set its height to 0, since we render our own.
    let accessory_view = view_controller.view();
    accessory_view.setHidden(true);
    let mut frame = accessory_view.frame();
    frame.size.height = 0.0;
    accessory_view.setFrame(frame);
}

extern "C" fn move_tab_to_new_window(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    unsafe {
        let _: () =
            msg_send![super(this, class!(NSWindow)), moveTabToNewWindow: None::<&AnyObject>];

        let window_state = get_window_state(this);
        let mut lock = window_state.as_ref().lock();
        if let Some(mut callback) = lock.move_tab_to_new_window_callback.take() {
            drop(lock);
            callback();
            window_state.lock().move_tab_to_new_window_callback = Some(callback);
        }
    }
}

extern "C" fn merge_all_windows(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    unsafe {
        let _: () = msg_send![super(this, class!(NSWindow)), mergeAllWindows: None::<&AnyObject>];

        let window_state = get_window_state(this);
        let mut lock = window_state.as_ref().lock();
        if let Some(mut callback) = lock.merge_all_windows_callback.take() {
            drop(lock);
            callback();
            window_state.lock().merge_all_windows_callback = Some(callback);
        }
    }
}

extern "C" fn select_next_tab(this: &AnyObject, _sel: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    if let Some(mut callback) = lock.select_next_tab_callback.take() {
        drop(lock);
        callback();
        window_state.lock().select_next_tab_callback = Some(callback);
    }
}

extern "C" fn select_previous_tab(this: &AnyObject, _sel: Sel, _: *mut AnyObject) {
    let window_state = unsafe { get_window_state(this) };
    let mut lock = window_state.as_ref().lock();
    if let Some(mut callback) = lock.select_previous_tab_callback.take() {
        drop(lock);
        callback();
        window_state.lock().select_previous_tab_callback = Some(callback);
    }
}

extern "C" fn toggle_tab_bar(this: &AnyObject, _sel: Sel, _: *mut AnyObject) {
    unsafe {
        let _: () = msg_send![super(this, class!(NSWindow)), toggleTabBar: None::<&AnyObject>];

        let window_state = get_window_state(this);
        let mut lock = window_state.as_ref().lock();
        lock.move_traffic_light();

        if let Some(mut callback) = lock.toggle_tab_bar_callback.take() {
            drop(lock);
            callback();
            window_state.lock().toggle_tab_bar_callback = Some(callback);
        }
    }
}
