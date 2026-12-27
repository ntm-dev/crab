use gpui::{
    Capslock, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseExitEvent, MouseMoveEvent, MousePressureEvent, MouseUpEvent,
    NavigationDirection, PinchEvent, Pixels, PlatformInput, PressureStage, ScrollDelta,
    ScrollWheelEvent, TouchPhase, point, px,
};

use crate::{
    LMGetKbdType, TISCopyCurrentKeyboardLayoutInputSource, TISGetInputSourceProperty,
    UCKeyTranslate, convert_mouse_position, kTISPropertyUnicodeKeyLayoutData,
};
use core_foundation::{
    base::{CFRelease, CFTypeRef},
    data::{CFDataGetBytePtr, CFDataRef},
};
use core_graphics::event::CGKeyCode;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventPhase, NSEventType};
use std::{borrow::Cow, ffi::c_void};

const BACKSPACE_KEY: u32 = 0x7f;
const SPACE_KEY: u32 = b' ' as u32;
const ENTER_KEY: u32 = 0x0d;
const NUMPAD_ENTER_KEY: u32 = 0x03;
pub(crate) const ESCAPE_KEY: u32 = 0x1b;
const TAB_KEY: u32 = 0x09;
const SHIFT_TAB_KEY: u32 = 0x19;

pub fn key_to_native(key: &str) -> Cow<'_, str> {
    use objc2_app_kit::*;
    let code = match key {
        "space" => SPACE_KEY,
        "backspace" => BACKSPACE_KEY,
        "escape" => ESCAPE_KEY,
        "up" => NSUpArrowFunctionKey,
        "down" => NSDownArrowFunctionKey,
        "left" => NSLeftArrowFunctionKey,
        "right" => NSRightArrowFunctionKey,
        "pageup" => NSPageUpFunctionKey,
        "pagedown" => NSPageDownFunctionKey,
        "home" => NSHomeFunctionKey,
        "end" => NSEndFunctionKey,
        "delete" => NSDeleteFunctionKey,
        "insert" => NSHelpFunctionKey,
        "f1" => NSF1FunctionKey,
        "f2" => NSF2FunctionKey,
        "f3" => NSF3FunctionKey,
        "f4" => NSF4FunctionKey,
        "f5" => NSF5FunctionKey,
        "f6" => NSF6FunctionKey,
        "f7" => NSF7FunctionKey,
        "f8" => NSF8FunctionKey,
        "f9" => NSF9FunctionKey,
        "f10" => NSF10FunctionKey,
        "f11" => NSF11FunctionKey,
        "f12" => NSF12FunctionKey,
        "f13" => NSF13FunctionKey,
        "f14" => NSF14FunctionKey,
        "f15" => NSF15FunctionKey,
        "f16" => NSF16FunctionKey,
        "f17" => NSF17FunctionKey,
        "f18" => NSF18FunctionKey,
        "f19" => NSF19FunctionKey,
        "f20" => NSF20FunctionKey,
        "f21" => NSF21FunctionKey,
        "f22" => NSF22FunctionKey,
        "f23" => NSF23FunctionKey,
        "f24" => NSF24FunctionKey,
        "f25" => NSF25FunctionKey,
        "f26" => NSF26FunctionKey,
        "f27" => NSF27FunctionKey,
        "f28" => NSF28FunctionKey,
        "f29" => NSF29FunctionKey,
        "f30" => NSF30FunctionKey,
        "f31" => NSF31FunctionKey,
        "f32" => NSF32FunctionKey,
        "f33" => NSF33FunctionKey,
        "f34" => NSF34FunctionKey,
        "f35" => NSF35FunctionKey,
        _ => return Cow::Borrowed(key),
    };
    match char::from_u32(code) {
        Some(code) => Cow::Owned(code.to_string()),
        None => Cow::Borrowed(key),
    }
}

pub(crate) fn modifiers_from_native(flags: NSEventModifierFlags) -> Modifiers {
    Modifiers {
        control: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        shift: flags.contains(NSEventModifierFlags::Shift),
        platform: flags.contains(NSEventModifierFlags::Command),
        function: flags.contains(NSEventModifierFlags::Function),
    }
}

/// The mask that a menu item takes for the modifiers of its shortcut.
pub(crate) fn modifiers_to_native(modifiers: &Modifiers) -> NSEventModifierFlags {
    let mut mask = NSEventModifierFlags::empty();
    mask.set(NSEventModifierFlags::Command, modifiers.platform);
    mask.set(NSEventModifierFlags::Control, modifiers.control);
    mask.set(NSEventModifierFlags::Option, modifiers.alt);
    mask.set(NSEventModifierFlags::Shift, modifiers.shift);
    mask
}

fn read_modifiers(native_event: &NSEvent) -> Modifiers {
    modifiers_from_native(native_event.modifierFlags())
}

fn read_mouse_button(native_event: &NSEvent) -> Option<MouseButton> {
    match native_event.buttonNumber() {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Right),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Navigate(NavigationDirection::Back)),
        4 => Some(MouseButton::Navigate(NavigationDirection::Forward)),
        // Other mouse buttons aren't tracked currently
        _ => None,
    }
}

fn read_touch_phase(native_event: &NSEvent) -> TouchPhase {
    match native_event.phase() {
        NSEventPhase::MayBegin | NSEventPhase::Began => TouchPhase::Started,
        NSEventPhase::Ended => TouchPhase::Ended,
        _ => TouchPhase::Moved,
    }
}

pub(crate) fn platform_input_from_native(
    native_event: &NSEvent,
    window_height: Option<Pixels>,
) -> Option<PlatformInput> {
    let position =
        |window_height| convert_mouse_position(native_event.locationInWindow(), window_height);

    match native_event.r#type() {
        NSEventType::FlagsChanged => Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
            modifiers: read_modifiers(native_event),
            capslock: Capslock {
                on: native_event
                    .modifierFlags()
                    .contains(NSEventModifierFlags::CapsLock),
            },
        })),
        NSEventType::KeyDown => Some(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: parse_keystroke(native_event),
            is_held: native_event.isARepeat(),
            prefer_character_input: false,
        })),
        NSEventType::KeyUp => Some(PlatformInput::KeyUp(KeyUpEvent {
            keystroke: parse_keystroke(native_event),
        })),
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
            let button = read_mouse_button(native_event)?;
            window_height.map(|window_height| {
                PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position: position(window_height),
                    modifiers: read_modifiers(native_event),
                    click_count: native_event.clickCount() as usize,
                    first_mouse: false,
                })
            })
        }
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
            let button = read_mouse_button(native_event)?;
            window_height.map(|window_height| {
                PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position: position(window_height),
                    modifiers: read_modifiers(native_event),
                    click_count: native_event.clickCount() as usize,
                })
            })
        }
        NSEventType::Pressure => window_height.map(|window_height| {
            PlatformInput::MousePressure(MousePressureEvent {
                stage: match native_event.stage() {
                    1 => PressureStage::Normal,
                    2 => PressureStage::Force,
                    _ => PressureStage::Zero,
                },
                pressure: native_event.pressure(),
                modifiers: read_modifiers(native_event),
                position: position(window_height),
            })
        }),
        // Some mice (like Logitech MX Master) send navigation buttons as swipe events
        NSEventType::Swipe => {
            if native_event.phase() != NSEventPhase::Ended {
                return None;
            }
            let direction = match native_event.deltaX() {
                x if x > 0.0 => NavigationDirection::Back,
                x if x < 0.0 => NavigationDirection::Forward,
                _ => return None,
            };
            window_height.map(|window_height| {
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Navigate(direction),
                    position: position(window_height),
                    modifiers: read_modifiers(native_event),
                    click_count: 1,
                    first_mouse: false,
                })
            })
        }
        NSEventType::Magnify => window_height.map(|window_height| {
            PlatformInput::Pinch(PinchEvent {
                position: position(window_height),
                delta: native_event.magnification() as f32,
                modifiers: read_modifiers(native_event),
                phase: read_touch_phase(native_event),
            })
        }),
        NSEventType::ScrollWheel => window_height.map(|window_height| {
            let raw_data = point(
                native_event.scrollingDeltaX() as f32,
                native_event.scrollingDeltaY() as f32,
            );

            let delta = if native_event.hasPreciseScrollingDeltas() {
                ScrollDelta::Pixels(raw_data.map(px))
            } else {
                ScrollDelta::Lines(raw_data)
            };

            PlatformInput::ScrollWheel(ScrollWheelEvent {
                position: position(window_height),
                delta,
                touch_phase: read_touch_phase(native_event),
                modifiers: read_modifiers(native_event),
            })
        }),
        NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => {
            let pressed_button = read_mouse_button(native_event)?;
            window_height.map(|window_height| {
                PlatformInput::MouseMove(MouseMoveEvent {
                    pressed_button: Some(pressed_button),
                    position: position(window_height),
                    modifiers: read_modifiers(native_event),
                })
            })
        }
        NSEventType::MouseMoved => window_height.map(|window_height| {
            PlatformInput::MouseMove(MouseMoveEvent {
                position: position(window_height),
                pressed_button: None,
                modifiers: read_modifiers(native_event),
            })
        }),
        NSEventType::MouseExited => window_height.map(|window_height| {
            PlatformInput::MouseExited(MouseExitEvent {
                position: position(window_height),
                pressed_button: None,
                modifiers: read_modifiers(native_event),
            })
        }),
        _ => None,
    }
}

fn parse_keystroke(native_event: &NSEvent) -> Keystroke {
    {
        use objc2_app_kit::*;

        let first_char = native_event
            .charactersIgnoringModifiers()
            .and_then(|characters| characters.to_string().chars().next())
            .map(u32::from);
        let mut key_char = None;

        let Modifiers {
            control,
            alt,
            mut shift,
            platform: command,
            function,
        } = read_modifiers(native_event);
        let function = function
            && first_char
                .is_none_or(|ch| !(NSUpArrowFunctionKey..=NSModeSwitchFunctionKey).contains(&ch));

        #[allow(non_upper_case_globals)]
        let key = match first_char {
            Some(SPACE_KEY) => {
                key_char = Some(" ".to_string());
                "space".to_string()
            }
            Some(TAB_KEY) => {
                key_char = Some("\t".to_string());
                "tab".to_string()
            }
            Some(ENTER_KEY) | Some(NUMPAD_ENTER_KEY) => {
                key_char = Some("\n".to_string());
                "enter".to_string()
            }
            Some(BACKSPACE_KEY) => "backspace".to_string(),
            Some(ESCAPE_KEY) => "escape".to_string(),
            Some(SHIFT_TAB_KEY) => "tab".to_string(),
            Some(NSUpArrowFunctionKey) => "up".to_string(),
            Some(NSDownArrowFunctionKey) => "down".to_string(),
            Some(NSLeftArrowFunctionKey) => "left".to_string(),
            Some(NSRightArrowFunctionKey) => "right".to_string(),
            Some(NSPageUpFunctionKey) => "pageup".to_string(),
            Some(NSPageDownFunctionKey) => "pagedown".to_string(),
            Some(NSHomeFunctionKey) => "home".to_string(),
            Some(NSEndFunctionKey) => "end".to_string(),
            Some(NSDeleteFunctionKey) => "delete".to_string(),
            // Observed Insert==NSHelpFunctionKey not NSInsertFunctionKey.
            Some(NSHelpFunctionKey) => "insert".to_string(),
            Some(NSF1FunctionKey) => "f1".to_string(),
            Some(NSF2FunctionKey) => "f2".to_string(),
            Some(NSF3FunctionKey) => "f3".to_string(),
            Some(NSF4FunctionKey) => "f4".to_string(),
            Some(NSF5FunctionKey) => "f5".to_string(),
            Some(NSF6FunctionKey) => "f6".to_string(),
            Some(NSF7FunctionKey) => "f7".to_string(),
            Some(NSF8FunctionKey) => "f8".to_string(),
            Some(NSF9FunctionKey) => "f9".to_string(),
            Some(NSF10FunctionKey) => "f10".to_string(),
            Some(NSF11FunctionKey) => "f11".to_string(),
            Some(NSF12FunctionKey) => "f12".to_string(),
            Some(NSF13FunctionKey) => "f13".to_string(),
            Some(NSF14FunctionKey) => "f14".to_string(),
            Some(NSF15FunctionKey) => "f15".to_string(),
            Some(NSF16FunctionKey) => "f16".to_string(),
            Some(NSF17FunctionKey) => "f17".to_string(),
            Some(NSF18FunctionKey) => "f18".to_string(),
            Some(NSF19FunctionKey) => "f19".to_string(),
            Some(NSF20FunctionKey) => "f20".to_string(),
            Some(NSF21FunctionKey) => "f21".to_string(),
            Some(NSF22FunctionKey) => "f22".to_string(),
            Some(NSF23FunctionKey) => "f23".to_string(),
            Some(NSF24FunctionKey) => "f24".to_string(),
            Some(NSF25FunctionKey) => "f25".to_string(),
            Some(NSF26FunctionKey) => "f26".to_string(),
            Some(NSF27FunctionKey) => "f27".to_string(),
            Some(NSF28FunctionKey) => "f28".to_string(),
            Some(NSF29FunctionKey) => "f29".to_string(),
            Some(NSF30FunctionKey) => "f30".to_string(),
            Some(NSF31FunctionKey) => "f31".to_string(),
            Some(NSF32FunctionKey) => "f32".to_string(),
            Some(NSF33FunctionKey) => "f33".to_string(),
            Some(NSF34FunctionKey) => "f34".to_string(),
            Some(NSF35FunctionKey) => "f35".to_string(),
            _ => {
                // Cases to test when modifying this:
                //
                //           qwerty key | none | cmd   | cmd-shift
                // * Armenian         s | ս    | cmd-s | cmd-shift-s  (layout is non-ASCII, so we use cmd layout)
                // * Dvorak+QWERTY    s | o    | cmd-s | cmd-shift-s  (layout switches on cmd)
                // * Ukrainian+QWERTY s | с    | cmd-s | cmd-shift-s  (macOS reports cmd-s instead of cmd-S)
                // * Czech            7 | ý    | cmd-ý | cmd-7        (layout has shifted numbers)
                // * Norwegian        7 | 7    | cmd-7 | cmd-/        (macOS reports cmd-shift-7 instead of cmd-/)
                // * Russian          7 | 7    | cmd-7 | cmd-&        (shift-7 is . but when cmd is down, should use cmd layout)
                // * German QWERTZ    ; | ö    | cmd-ö | cmd-Ö        (Zed's shift special case only applies to a-z)
                //
                let mut chars_ignoring_modifiers =
                    chars_for_modified_key(native_event.keyCode(), NO_MOD);
                let mut chars_with_shift =
                    chars_for_modified_key(native_event.keyCode(), SHIFT_MOD);
                let always_use_cmd_layout = always_use_command_layout();

                // Handle Dvorak+QWERTY / Russian / Armenian
                if command || always_use_cmd_layout {
                    let chars_with_cmd = chars_for_modified_key(native_event.keyCode(), CMD_MOD);
                    let chars_with_both =
                        chars_for_modified_key(native_event.keyCode(), CMD_MOD | SHIFT_MOD);

                    // We don't do this in the case that the shifted command key generates
                    // the same character as the unshifted command key (Norwegian, e.g.)
                    if chars_with_both != chars_with_cmd {
                        chars_with_shift = chars_with_both;

                    // Handle edge-case where cmd-shift-s reports cmd-s instead of
                    // cmd-shift-s (Ukrainian, etc.)
                    } else if chars_with_cmd.to_ascii_uppercase() != chars_with_cmd {
                        chars_with_shift = chars_with_cmd.to_ascii_uppercase();
                    }
                    chars_ignoring_modifiers = chars_with_cmd;
                }

                if !control && !command && !function {
                    let mut mods = NO_MOD;
                    if shift {
                        mods |= SHIFT_MOD;
                    }
                    if alt {
                        mods |= OPTION_MOD;
                    }

                    key_char = Some(chars_for_modified_key(native_event.keyCode(), mods));
                }

                if shift
                    && chars_ignoring_modifiers
                        .chars()
                        .all(|c| c.is_ascii_lowercase())
                {
                    chars_ignoring_modifiers
                } else if shift {
                    shift = false;
                    chars_with_shift
                } else {
                    chars_ignoring_modifiers
                }
            }
        };

        Keystroke {
            modifiers: Modifiers {
                control,
                alt,
                shift,
                platform: command,
                function,
            },
            key,
            key_char,
        }
    }
}

fn always_use_command_layout() -> bool {
    if chars_for_modified_key(0, NO_MOD).is_ascii() {
        return false;
    }

    chars_for_modified_key(0, CMD_MOD).is_ascii()
}

const NO_MOD: u32 = 0;
const CMD_MOD: u32 = 1;
const SHIFT_MOD: u32 = 2;
const OPTION_MOD: u32 = 8;

fn chars_for_modified_key(code: CGKeyCode, modifiers: u32) -> String {
    // Values from: https://github.com/phracker/MacOSX-SDKs/blob/master/MacOSX10.6.sdk/System/Library/Frameworks/Carbon.framework/Versions/A/Frameworks/HIToolbox.framework/Versions/A/Headers/Events.h#L126
    // shifted >> 8 for UCKeyTranslate
    const CG_SPACE_KEY: u16 = 49;
    // https://github.com/phracker/MacOSX-SDKs/blob/master/MacOSX10.6.sdk/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/CarbonCore.framework/Versions/A/Headers/UnicodeUtilities.h#L278
    #[allow(non_upper_case_globals)]
    const kUCKeyActionDown: u16 = 0;
    #[allow(non_upper_case_globals)]
    const kUCKeyTranslateNoDeadKeysMask: u32 = 0;

    let keyboard_type = unsafe { LMGetKbdType() as u32 };
    const BUFFER_SIZE: usize = 4;
    let mut dead_key_state = 0;
    let mut buffer: [u16; BUFFER_SIZE] = [0; BUFFER_SIZE];
    let mut buffer_size: usize = 0;

    let keyboard = unsafe { TISCopyCurrentKeyboardLayoutInputSource() };
    if keyboard.is_null() {
        return "".to_string();
    }
    let layout_data = unsafe {
        TISGetInputSourceProperty(keyboard, kTISPropertyUnicodeKeyLayoutData as *const c_void)
            as CFDataRef
    };
    if layout_data.is_null() {
        unsafe { CFRelease(keyboard as CFTypeRef) };
        return "".to_string();
    }
    let keyboard_layout = unsafe { CFDataGetBytePtr(layout_data) };

    unsafe {
        UCKeyTranslate(
            keyboard_layout as *const c_void,
            code,
            kUCKeyActionDown,
            modifiers,
            keyboard_type,
            kUCKeyTranslateNoDeadKeysMask,
            &mut dead_key_state,
            BUFFER_SIZE,
            &mut buffer_size as *mut usize,
            &mut buffer as *mut u16,
        );
        if dead_key_state != 0 {
            UCKeyTranslate(
                keyboard_layout as *const c_void,
                CG_SPACE_KEY,
                kUCKeyActionDown,
                modifiers,
                keyboard_type,
                kUCKeyTranslateNoDeadKeysMask,
                &mut dead_key_state,
                BUFFER_SIZE,
                &mut buffer_size as *mut usize,
                &mut buffer as *mut u16,
            );
        }
        CFRelease(keyboard as CFTypeRef);
    }
    String::from_utf16(&buffer[..buffer_size]).unwrap_or_default()
}
