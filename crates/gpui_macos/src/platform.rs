use crate::{
    MacActivity, MacDispatcher, MacDisplay, MacKeyboardLayout, MacKeyboardMapper, MacWindow,
    events::{key_to_native, modifiers_to_native},
    instance_variable,
    pasteboard::Pasteboard,
    renderer, set_active_window_cursor_style,
    window_appearance::{native_appearance_name, window_appearance_from_native},
};
use anyhow::{Context as _, anyhow};
use block2::RcBlock;
use core_foundation::{
    base::{CFType, CFTypeRef, OSStatus, TCFType},
    boolean::CFBoolean,
    data::CFData,
    dictionary::{CFDictionary, CFDictionaryRef, CFMutableDictionary},
    runloop::CFRunLoopRun,
    string::{CFString, CFStringRef},
};
use ctor::ctor;
use dispatch2::DispatchQueue;
use futures::channel::oneshot;
use gpui::{
    Action, ActivityGuard, AnyWindowHandle, BackgroundExecutor, ClipboardItem, CursorStyle,
    ForegroundExecutor, KeyContext, Keymap, Menu, MenuItem, OsMenu, OwnedMenu, PathPromptOptions,
    Platform, PlatformDisplay, PlatformKeyboardLayout, PlatformKeyboardMapper, PlatformTextSystem,
    PlatformWindow, Result, SystemMenuType, Task, ThermalState, WindowAppearance, WindowKind,
    WindowParams, popup::PopupNotSupportedError,
};
use gpui_util::{ResultExt, new_std_command};
use itertools::Itertools;
use objc2::{
    ClassType, MainThreadMarker, class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
    sel,
};
use objc2_app_kit::{
    NSAppearance, NSApplication, NSApplicationActivationPolicy, NSApplicationTerminateReply,
    NSControlStateValueOn, NSCursor, NSDocumentController, NSMenu, NSMenuItem, NSModalResponse,
    NSModalResponseOK, NSOpenPanel, NSSavePanel, NSScroller, NSScrollerStyle,
    NSTextInputContextKeyboardSelectionDidChangeNotification, NSWorkspace,
    NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidWakeNotification,
    NSWorkspaceSessionDidBecomeActiveNotification,
};
use objc2_foundation::{
    NSActivityOptions, NSArray, NSBundle, NSError, NSInteger, NSNotificationCenter, NSProcessInfo,
    NSProcessInfoThermalState, NSProcessInfoThermalStateDidChangeNotification, NSString, NSURL,
    NSUserDefaults,
};
use parking_lot::Mutex;
use semver::Version;
use std::{
    cell::Cell,
    ffi::{CStr, OsStr, c_void},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    rc::Rc,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

// Dock menu item tags live above this offset so they can be told apart from menu bar tags.
const DOCK_MENU_TAG_OFFSET: NSInteger = 1 << 32;

const MAC_PLATFORM_IVAR: &CStr = c"platform";
static mut APP_CLASS: *const AnyClass = ptr::null();
static mut APP_DELEGATE_CLASS: *const AnyClass = ptr::null();

#[ctor(unsafe)]
unsafe fn build_classes() {
    unsafe {
        APP_CLASS = {
            let mut decl = ClassBuilder::new(c"GPUIApplication", NSApplication::class()).unwrap();
            decl.add_ivar::<*mut c_void>(MAC_PLATFORM_IVAR);
            decl.register()
        }
    };
    unsafe {
        APP_DELEGATE_CLASS = {
            let mut decl =
                ClassBuilder::new(c"GPUIApplicationDelegate", class!(NSResponder)).unwrap();
            decl.add_ivar::<*mut c_void>(MAC_PLATFORM_IVAR);
            decl.add_method(
                sel!(applicationWillFinishLaunching:),
                will_finish_launching as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(applicationDidFinishLaunching:),
                did_finish_launching as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(applicationShouldHandleReopen:hasVisibleWindows:),
                should_handle_reopen as extern "C" fn(_, _, _, _) -> _,
            );
            decl.add_method(
                sel!(applicationShouldTerminate:),
                should_terminate as extern "C" fn(_, _, _) -> _,
            );
            decl.add_method(
                sel!(applicationWillTerminate:),
                will_terminate as extern "C" fn(_, _, _),
            );
            // Cut, copy, paste, select all, undo and redo are here so that OS save panels have the
            // correct key commands.
            for action in [
                sel!(handleGPUIMenuItem:),
                sel!(cut:),
                sel!(copy:),
                sel!(paste:),
                sel!(selectAll:),
                sel!(undo:),
                sel!(redo:),
            ] {
                decl.add_method(action, handle_menu_item as extern "C" fn(_, _, _));
            }
            decl.add_method(
                sel!(validateMenuItem:),
                validate_menu_item as extern "C" fn(_, _, _) -> _,
            );
            decl.add_method(
                sel!(menuWillOpen:),
                menu_will_open as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(applicationDockMenu:),
                handle_dock_menu as extern "C" fn(_, _, _) -> _,
            );
            decl.add_method(
                sel!(application:openURLs:),
                open_urls as extern "C" fn(_, _, _, _),
            );

            decl.add_method(
                sel!(onKeyboardLayoutChange:),
                on_keyboard_layout_change as extern "C" fn(_, _, _),
            );

            decl.add_method(
                sel!(onThermalStateChange:),
                on_thermal_state_change as extern "C" fn(_, _, _),
            );

            decl.add_method(
                sel!(onSystemWake:),
                on_system_wake as extern "C" fn(_, _, _),
            );
            decl.add_method(
                sel!(onFrameSourceWake:),
                on_frame_source_wake as extern "C" fn(_, _, _),
            );

            decl.register()
        }
    }
}

/// The application object, which this makes a `GPUIApplication` if it is the first to ask for it.
fn shared_application(_: MainThreadMarker) -> Retained<NSApplication> {
    // SAFETY: APP_CLASS is a subclass of NSApplication that is registered before `main`, and we
    // are on the main thread.
    unsafe {
        let class: &AnyClass = &*APP_CLASS;
        msg_send![class, sharedApplication]
    }
}

fn application_delegate(application: &NSApplication) -> Option<Retained<AnyObject>> {
    // SAFETY: The property holds an object or nil.
    unsafe { msg_send![application, delegate] }
}

pub struct MacPlatform(Mutex<MacPlatformState>, MainThreadMarker);

pub(crate) struct MacPlatformState {
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    renderer_context: renderer::Context,
    headless: bool,
    general_pasteboard: Pasteboard,
    find_pasteboard: Pasteboard,
    reopen: Option<Box<dyn FnMut()>>,
    on_keyboard_layout_change: Option<Box<dyn FnMut()>>,
    on_thermal_state_change: Option<Box<dyn FnMut()>>,
    on_system_wake: Option<Box<dyn FnMut()>>,
    system_wake_observer_registered: bool,
    quit: Option<Box<dyn FnMut() -> bool>>,
    menu_command: Option<Box<dyn FnMut(&dyn Action)>>,
    validate_menu_command: Option<Box<dyn FnMut(&dyn Action) -> bool>>,
    will_open_menu: Option<Box<dyn FnMut()>>,
    menu_actions: Vec<Box<dyn Action>>,
    dock_menu_actions: Vec<Box<dyn Action>>,
    open_urls: Option<Box<dyn FnMut(Vec<String>)>>,
    finish_launching: Option<Box<dyn FnOnce()>>,
    dock_menu: Option<Retained<NSMenu>>,
    menus: Option<Vec<OwnedMenu>>,
    keyboard_mapper: Rc<MacKeyboardMapper>,
    /// Mirrors `[NSCursor setHiddenUntilMouseMoves:]` state, which AppKit doesn't expose.
    cursor_visible: Arc<AtomicBool>,
    system_notifications: crate::system_notifications::SystemNotificationState,
}

impl MacPlatform {
    pub fn new(headless: bool) -> Self {
        let marker = MainThreadMarker::new().expect("Mac platform not created on main thread");
        let dispatcher = Arc::new(MacDispatcher::new());

        #[cfg(feature = "font-kit")]
        let text_system = Arc::new(crate::MacTextSystem::new());

        #[cfg(not(feature = "font-kit"))]
        let text_system = {
            if !headless {
                log::warn!(
                    "gpui_macos was compiled without the `font-kit` feature, so no text will be rendered."
                );
            }
            Arc::new(gpui::NoopTextSystem::new())
        };

        let keyboard_layout = MacKeyboardLayout::new();
        let keyboard_mapper = Rc::new(MacKeyboardMapper::new(keyboard_layout.id()));

        let state = Mutex::new(MacPlatformState {
            headless,
            text_system,
            background_executor: BackgroundExecutor::new(dispatcher.clone()),
            foreground_executor: ForegroundExecutor::new(dispatcher),
            renderer_context: renderer::Context::default(),
            general_pasteboard: Pasteboard::general(),
            find_pasteboard: Pasteboard::find(),
            reopen: None,
            quit: None,
            menu_command: None,
            validate_menu_command: None,
            will_open_menu: None,
            menu_actions: Default::default(),
            dock_menu_actions: Default::default(),
            open_urls: None,
            finish_launching: None,
            dock_menu: None,
            on_keyboard_layout_change: None,
            on_thermal_state_change: None,
            on_system_wake: None,
            system_wake_observer_registered: false,
            menus: None,
            keyboard_mapper,
            cursor_visible: Arc::new(AtomicBool::new(true)),
            system_notifications: crate::system_notifications::SystemNotificationState::new(),
        });
        Self(state, marker)
    }

    fn create_menu_bar(
        &self,
        menus: &[Menu],
        delegate: Option<&AnyObject>,
        actions: &mut Vec<Box<dyn Action>>,
        keymap: &Keymap,
    ) -> Retained<NSMenu> {
        let application_menu = self.create_menu(delegate);

        for menu_config in menus {
            let menu = self.create_menu(delegate);
            let menu_title = NSString::from_str(&menu_config.name);
            menu.setTitle(&menu_title);

            for item_config in &menu_config.items {
                menu.addItem(&self.create_menu_item(item_config, delegate, actions, 0, keymap));
            }

            let menu_item = NSMenuItem::new(self.1);
            menu_item.setTitle(&menu_title);
            menu_item.setSubmenu(Some(&menu));
            application_menu.addItem(&menu_item);

            if menu_config.window_menu {
                shared_application(self.1).setWindowsMenu(Some(&menu));
            }
        }

        application_menu
    }

    fn create_dock_menu(
        &self,
        menu_items: Vec<MenuItem>,
        delegate: Option<&AnyObject>,
        actions: &mut Vec<Box<dyn Action>>,
        keymap: &Keymap,
    ) -> Retained<NSMenu> {
        let dock_menu = self.create_menu(delegate);
        for item_config in menu_items {
            dock_menu.addItem(&self.create_menu_item(
                &item_config,
                delegate,
                actions,
                DOCK_MENU_TAG_OFFSET,
                keymap,
            ));
        }

        dock_menu
    }

    fn create_menu(&self, delegate: Option<&AnyObject>) -> Retained<NSMenu> {
        let menu = NSMenu::new(self.1);
        // SAFETY: The delegate is the app delegate, whose class implements the methods of
        // NSMenuDelegate that it cares about. It lives as long as the application.
        unsafe {
            let _: () = msg_send![&menu, setDelegate: delegate];
        }
        menu
    }

    fn create_menu_item(
        &self,
        item: &MenuItem,
        delegate: Option<&AnyObject>,
        actions: &mut Vec<Box<dyn Action>>,
        tag_offset: NSInteger,
        keymap: &Keymap,
    ) -> Retained<NSMenuItem> {
        static DEFAULT_CONTEXT: OnceLock<Vec<KeyContext>> = OnceLock::new();

        match item {
            MenuItem::Separator => NSMenuItem::separatorItem(self.1),
            MenuItem::Action {
                name,
                action,
                os_action,
                checked,
                disabled,
            } => {
                // Note that this is intentionally using earlier bindings, whereas typically
                // later ones take display precedence. See the discussion on
                // https://github.com/zed-industries/zed/issues/23621
                let keystrokes = keymap
                    .bindings_for_action(action.as_ref())
                    .find_or_first(|binding| {
                        binding.predicate().is_none_or(|predicate| {
                            predicate.eval(DEFAULT_CONTEXT.get_or_init(|| {
                                let mut workspace_context = KeyContext::new_with_defaults();
                                workspace_context.add("Workspace");
                                let mut pane_context = KeyContext::new_with_defaults();
                                pane_context.add("Pane");
                                let mut editor_context = KeyContext::new_with_defaults();
                                editor_context.add("Editor");

                                pane_context.extend(&editor_context);
                                workspace_context.extend(&pane_context);
                                vec![workspace_context]
                            }))
                        })
                    })
                    .map(|binding| binding.keystrokes());

                let selector = match os_action {
                    Some(gpui::OsAction::Cut) => sel!(cut:),
                    Some(gpui::OsAction::Copy) => sel!(copy:),
                    Some(gpui::OsAction::Paste) => sel!(paste:),
                    Some(gpui::OsAction::SelectAll) => sel!(selectAll:),
                    // "undo:" and "redo:" are always disabled in our case, as
                    // we don't have a NSTextView/NSTextField to enable them on.
                    Some(gpui::OsAction::Undo) => sel!(handleGPUIMenuItem:),
                    Some(gpui::OsAction::Redo) => sel!(handleGPUIMenuItem:),
                    None => sel!(handleGPUIMenuItem:),
                };

                let keystroke = match keystrokes {
                    Some([keystroke]) => Some(keystroke),
                    _ => None,
                };
                let key_equivalent = keystroke.map_or(Default::default(), |keystroke| {
                    key_to_native(keystroke.key())
                });
                // SAFETY: The app delegate has a method for each of the selectors, and all of them
                // take the menu item.
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        self.1.alloc(),
                        &NSString::from_str(name),
                        Some(selector),
                        &NSString::from_str(&key_equivalent),
                    )
                };
                if let Some(keystroke) = keystroke {
                    if Self::os_version() >= Version::new(12, 0, 0) {
                        item.setAllowsAutomaticKeyEquivalentLocalization(false);
                    }
                    item.setKeyEquivalentModifierMask(modifiers_to_native(keystroke.modifiers()));
                }

                if *checked {
                    item.setState(NSControlStateValueOn);
                }
                item.setEnabled(!*disabled);

                item.setTag(tag_offset + actions.len() as NSInteger);
                actions.push(action.boxed_clone());
                item
            }
            MenuItem::Submenu(Menu {
                name,
                items,
                disabled,
                ..
            }) => {
                let menu_item = NSMenuItem::new(self.1);
                let submenu = self.create_menu(delegate);
                for item in items {
                    submenu.addItem(
                        &self.create_menu_item(item, delegate, actions, tag_offset, keymap),
                    );
                }
                menu_item.setSubmenu(Some(&submenu));
                menu_item.setEnabled(!*disabled);
                menu_item.setTitle(&NSString::from_str(name));
                menu_item
            }
            MenuItem::SystemMenu(OsMenu { name, menu_type }) => {
                let menu_item = NSMenuItem::new(self.1);
                let submenu = self.create_menu(delegate);
                menu_item.setSubmenu(Some(&submenu));
                menu_item.setTitle(&NSString::from_str(name));

                match menu_type {
                    SystemMenuType::Services => {
                        shared_application(self.1).setServicesMenu(Some(&submenu));
                    }
                }

                menu_item
            }
        }
    }

    fn os_version() -> Version {
        let version = NSProcessInfo::processInfo().operatingSystemVersion();
        Version::new(
            version.majorVersion as u64,
            version.minorVersion as u64,
            version.patchVersion as u64,
        )
    }
}

impl Platform for MacPlatform {
    fn background_executor(&self) -> BackgroundExecutor {
        self.0.lock().background_executor.clone()
    }

    fn foreground_executor(&self) -> gpui::ForegroundExecutor {
        self.0.lock().foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.0.lock().text_system.clone()
    }

    fn run(&self, on_finish_launching: Box<dyn FnOnce()>) {
        let mut state = self.0.lock();
        if state.headless {
            drop(state);
            on_finish_launching();
            unsafe { CFRunLoopRun() };
        } else {
            state.finish_launching = Some(on_finish_launching);
            drop(state);
        }

        let app = shared_application(self.1);
        // SAFETY: Both classes have the instance variable, and it is only read while the
        // application runs, during which `self` is borrowed. The application does not retain its
        // delegate, which the variable here keeps alive for as long.
        unsafe {
            let delegate_class: &AnyClass = &*APP_DELEGATE_CLASS;
            let app_delegate: Retained<AnyObject> = msg_send![delegate_class, new];
            let _: () = msg_send![&app, setDelegate: &*app_delegate];

            let platform_of_app = instance_variable::<*mut c_void>(&app, MAC_PLATFORM_IVAR);
            let platform_of_delegate =
                instance_variable::<*mut c_void>(&app_delegate, MAC_PLATFORM_IVAR);
            let self_ptr = self as *const Self as *mut c_void;
            *platform_of_app = self_ptr;
            *platform_of_delegate = self_ptr;

            autoreleasepool(|_| app.run());

            *platform_of_app = ptr::null_mut();
            *platform_of_delegate = ptr::null_mut();
        }
    }

    fn quit(&self) {
        // Quitting the app causes us to close windows, which invokes `Window::on_close` callbacks
        // synchronously before this method terminates. If we call `Platform::quit` while holding a
        // borrow of the app state (which most of the time we will do), we will end up
        // double-borrowing the app state in the `on_close` callbacks for our open windows. To solve
        // this, we make quitting the application asynchronous so that we aren't holding borrows to
        // the app state on the stack when we actually terminate the app.

        unsafe {
            DispatchQueue::main().exec_async_f(ptr::null_mut(), quit);
        }

        extern "C" fn quit(_: *mut c_void) {
            if let Some(marker) = MainThreadMarker::new() {
                shared_application(marker).terminate(None);
            }
        }
    }

    fn restart(
        &self,
        binary_path: Option<PathBuf>,
        arguments: Vec<std::ffi::OsString>,
    ) -> anyhow::Result<()> {
        use std::os::unix::process::CommandExt as _;

        let app_pid = std::process::id().to_string();
        let app_path = binary_path
            .or_else(|| {
                self.app_path()
                    .ok()
                    // When the app is not bundled, `app_path` returns the
                    // directory containing the executable. Disregard this
                    // and get the path to the executable itself.
                    .and_then(|path| (path.extension()?.to_str()? == "app").then_some(path))
            })
            .unwrap_or_else(|| std::env::current_exe().unwrap());

        // Wait until this process has exited and then re-open this path.
        let script = r#"
            while kill -0 $0 2> /dev/null; do
                sleep 0.1
            done
            app_path="$1"
            shift
            if (($# > 0)); then
                open "$app_path" --args "$@"
            else
                open "$app_path"
            fi
        "#;

        #[allow(
            clippy::disallowed_methods,
            reason = "We are restarting ourselves, using std command thus is fine"
        )]
        let _restart_process = new_std_command("/bin/bash")
            .arg("-c")
            .arg(script)
            .arg(app_pid)
            .arg(app_path)
            .args(arguments)
            .process_group(0)
            .spawn()
            .context("failed to spawn restart script")?;
        self.quit();
        Ok(())
    }

    fn activate(&self, ignoring_other_apps: bool) {
        // This is deprecated, but its replacement `activate` leaves the application behind the
        // active one when it is started from a terminal, on macOS 15 too.
        //
        // SAFETY: The method takes a boolean.
        unsafe {
            let _: () = msg_send![
                &shared_application(self.1),
                activateIgnoringOtherApps: ignoring_other_apps
            ];
        }
    }

    fn hide(&self) {
        shared_application(self.1).hide(None);
    }

    fn hide_other_apps(&self) {
        shared_application(self.1).hideOtherApplications(None);
    }

    fn unhide_other_apps(&self) {
        shared_application(self.1).unhideAllApplications(None);
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        MacDisplay::primary().map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        MacDisplay::all()
            .map(|screen| Rc::new(screen) as Rc<_>)
            .collect()
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        MacWindow::active_window(self.1)
    }

    // Returns the windows ordered front-to-back, meaning that the active
    // window is the first one in the returned vec.
    fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        Some(MacWindow::ordered_windows(self.1))
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        // Native popups are not implemented on macOS yet. Rejecting lets callers fall back to
        // gpui's in-window popovers.
        if let WindowKind::AnchoredPopup(_) = options.kind {
            return Err(PopupNotSupportedError.into());
        }

        let (cursor_visible, foreground_executor, background_executor, renderer_context) = {
            let guard = self.0.lock();
            (
                guard.cursor_visible.clone(),
                guard.foreground_executor.clone(),
                guard.background_executor.clone(),
                guard.renderer_context.clone(),
            )
        };

        Ok(Box::new(MacWindow::open(
            handle,
            options,
            cursor_visible,
            foreground_executor,
            background_executor,
            renderer_context,
            self.1,
        )))
    }

    fn window_appearance(&self) -> WindowAppearance {
        window_appearance_from_native(&shared_application(self.1).effectiveAppearance())
    }

    fn set_window_appearance(&self, appearance: Option<WindowAppearance>) {
        // `None` clears the override by setting a nil appearance, so the app
        // falls back to tracking the system-wide light/dark setting.
        let appearance = appearance.and_then(|appearance| {
            NSAppearance::appearanceNamed(native_appearance_name(appearance))
        });
        shared_application(self.1).setAppearance(appearance.as_deref());
    }

    fn open_url(&self, url: &str) {
        let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
            log::error!("Failed to create NSURL from string: {}", url);
            return;
        };
        if !NSWorkspace::sharedWorkspace().openURL(&ns_url) {
            log::error!("No application opened the URL: {}", url);
        }
    }

    fn register_url_scheme(&self, scheme: &str) -> Task<anyhow::Result<()>> {
        // API only available post Monterey
        // https://developer.apple.com/documentation/appkit/nsworkspace/3753004-setdefaultapplicationaturl
        let (done_tx, done_rx) = oneshot::channel();
        if Self::os_version() < Version::new(12, 0, 0) {
            return Task::ready(Err(anyhow!(
                "macOS 12.0 or later is required to register URL schemes"
            )));
        }

        let Some(bundle_id) = NSBundle::mainBundle().bundleIdentifier() else {
            return Task::ready(Err(anyhow!("Can only register URL scheme in bundled apps")));
        };

        let workspace = NSWorkspace::sharedWorkspace();
        let Some(app) = workspace.URLForApplicationWithBundleIdentifier(&bundle_id) else {
            return Task::ready(Err(anyhow!(
                "Cannot register URL scheme until app is installed"
            )));
        };
        let done_tx = Cell::new(Some(done_tx));
        let block = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: The error is nil or an object that lives for the duration of the call.
            let result = match unsafe { error.as_ref() } {
                None => Ok(()),
                Some(error) => Err(anyhow!(
                    "Failed to register: {}",
                    error.localizedDescription()
                )),
            };

            if let Some(done_tx) = done_tx.take() {
                let _ = done_tx.send(result);
            }
        });
        workspace.setDefaultApplicationAtURL_toOpenURLsWithScheme_completionHandler(
            &app,
            &NSString::from_str(scheme),
            Some(&block),
        );

        self.background_executor()
            .spawn(async { done_rx.await.map_err(|e| anyhow!(e))? })
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.0.lock().open_urls = Some(callback);
    }

    fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        let (done_tx, done_rx) = oneshot::channel();
        let marker = self.1;
        self.foreground_executor()
            .spawn(async move {
                let panel = NSOpenPanel::openPanel(marker);
                panel.setCanChooseDirectories(options.directories);
                panel.setCanChooseFiles(options.files);
                panel.setAllowsMultipleSelection(options.multiple);

                panel.setCanCreateDirectories(true);
                panel.setResolvesAliases(false);
                if let Some(prompt) = options.prompt {
                    panel.setPrompt(Some(&NSString::from_str(&prompt)));
                }

                let done_tx = Cell::new(Some(done_tx));
                let block = RcBlock::new({
                    let panel = panel.clone();
                    move |response: NSModalResponse| {
                        let result = (response == NSModalResponseOK).then(|| {
                            panel
                                .URLs()
                                .iter()
                                .filter(|url| url.isFileURL())
                                .filter_map(|url| ns_url_to_path(&url).log_err())
                                .collect()
                        });

                        if let Some(done_tx) = done_tx.take() {
                            let _ = done_tx.send(Ok(result));
                        }
                    }
                });
                panel.beginWithCompletionHandler(&block);
            })
            .detach();
        done_rx
    }

    fn prompt_for_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        let directory = directory.to_owned();
        let suggested_name = suggested_name.map(|s| s.to_owned());
        let (done_tx, done_rx) = oneshot::channel();
        let marker = self.1;
        self.foreground_executor()
            .spawn(async move {
                let panel = NSSavePanel::savePanel(marker);
                let path = NSString::from_str(&directory.to_string_lossy());
                panel.setDirectoryURL(Some(&NSURL::fileURLWithPath_isDirectory(&path, true)));

                if let Some(suggested_name) = suggested_name {
                    panel.setNameFieldStringValue(&NSString::from_str(&suggested_name));
                }

                let done_tx = Cell::new(Some(done_tx));
                let block = RcBlock::new({
                    let panel = panel.clone();
                    move |response: NSModalResponse| {
                        let url = (response == NSModalResponseOK)
                            .then(|| panel.URL())
                            .flatten()
                            .filter(|url| url.isFileURL());
                        let result = url.and_then(|url| {
                            let mut result = ns_url_to_path(&url).log_err()?;
                            let Some(filename) = result.file_name() else {
                                return Some(result);
                            };
                            let chunks = filename
                                .as_bytes()
                                .split(|&b| b == b'.')
                                .collect::<Vec<_>>();

                            // https://github.com/zed-industries/zed/issues/16969
                            // Workaround a bug in macOS Sequoia that adds an extra file-extension
                            // sometimes. e.g. `a.sql` becomes `a.sql.s` or `a.txtx` becomes `a.txtx.txt`
                            //
                            // This is conditional on OS version because I'd like to get rid of it, so that
                            // you can manually create a file called `a.sql.s`. That said it seems better
                            // to break that use-case than breaking `a.sql`.
                            if chunks.len() == 3
                                && chunks[1].starts_with(chunks[2])
                                && Self::os_version() >= Version::new(15, 0, 0)
                            {
                                let new_filename = OsStr::from_bytes(
                                    &filename.as_bytes()[..chunks[0].len() + 1 + chunks[1].len()],
                                )
                                .to_owned();
                                result.set_file_name(&new_filename);
                            }
                            Some(result)
                        });

                        if let Some(done_tx) = done_tx.take() {
                            let _ = done_tx.send(Ok(result));
                        }
                    }
                });
                panel.beginWithCompletionHandler(&block);
            })
            .detach();

        done_rx
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        true
    }

    fn reveal_path(&self, path: &Path) {
        let path = path.to_path_buf();
        self.0
            .lock()
            .background_executor
            .spawn(async move {
                let full_path = NSString::from_str(path.to_str().unwrap_or(""));
                if !NSWorkspace::sharedWorkspace()
                    .selectFile_inFileViewerRootedAtPath(Some(&full_path), &NSString::new())
                {
                    log::error!("Finder did not reveal the path: {}", path.display());
                }
            })
            .detach();
    }

    fn open_with_system(&self, path: &Path) {
        let path = path.to_owned();
        self.0
            .lock()
            .background_executor
            .spawn(async move {
                #[allow(
                    clippy::disallowed_methods,
                    reason = "running on a background thread, so blocking is fine"
                )]
                new_std_command("open")
                    .arg("--")
                    .arg(path)
                    .status()
                    .context("invoking open command")
                    .log_err();
            })
            .detach();
    }

    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.lock().quit = Some(callback);
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.0.lock().reopen = Some(callback);
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.0.lock().on_keyboard_layout_change = Some(callback);
    }

    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
        self.0.lock().menu_command = Some(callback);
    }

    fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>) {
        self.0.lock().will_open_menu = Some(callback);
    }

    fn on_validate_app_menu_command(&self, callback: Box<dyn FnMut(&dyn Action) -> bool>) {
        self.0.lock().validate_menu_command = Some(callback);
    }

    fn on_thermal_state_change(&self, callback: Box<dyn FnMut()>) {
        self.0.lock().on_thermal_state_change = Some(callback);
    }

    fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
        let mut state = self.0.lock();
        state.on_system_wake = Some(callback);
        if state.system_wake_observer_registered {
            return;
        }
        drop(state);

        if let Some(delegate) = application_delegate(&shared_application(self.1)) {
            // SAFETY: The delegate is the one that `run` sets, which has the methods.
            unsafe { register_system_wake_observer(&delegate) };
            self.0.lock().system_wake_observer_registered = true;
        }
    }

    fn thermal_state(&self) -> ThermalState {
        match NSProcessInfo::processInfo().thermalState() {
            NSProcessInfoThermalState::Fair => ThermalState::Fair,
            NSProcessInfoThermalState::Serious => ThermalState::Serious,
            NSProcessInfoThermalState::Critical => ThermalState::Critical,
            _ => ThermalState::Nominal,
        }
    }

    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<ActivityGuard>> {
        Task::ready(Ok(MacActivity::begin(
            reason,
            NSActivityOptions::UserInitiated,
        )))
    }

    fn show_system_notification(&self, notification: gpui::SystemNotification) {
        let mut state = self.0.lock();
        let executor = state.foreground_executor.clone();
        state.system_notifications.show(&executor, notification);
    }

    fn request_system_notification_permission(&self) -> oneshot::Receiver<bool> {
        let mut state = self.0.lock();
        let executor = state.foreground_executor.clone();
        state.system_notifications.request_permission(&executor)
    }

    fn dismiss_system_notification(&self, tag: &str) {
        let mut state = self.0.lock();
        let executor = state.foreground_executor.clone();
        state.system_notifications.dismiss(&executor, tag);
    }

    fn on_system_notification_response(
        &self,
        callback: Box<dyn FnMut(gpui::SystemNotificationResponse)>,
    ) {
        let mut state = self.0.lock();
        let executor = state.foreground_executor.clone();
        state.system_notifications.on_response(&executor, callback);
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(MacKeyboardLayout::new())
    }

    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        self.0.lock().keyboard_mapper.clone()
    }

    fn app_path(&self) -> Result<PathBuf> {
        Ok(PathBuf::from(
            NSBundle::mainBundle().bundlePath().to_string(),
        ))
    }

    fn set_menus(&self, menus: Vec<Menu>, keymap: &Keymap) {
        let app = shared_application(self.1);
        let delegate = application_delegate(&app);
        let mut state = self.0.lock();
        let actions = &mut state.menu_actions;
        actions.clear();
        let menu = self.create_menu_bar(&menus, delegate.as_deref(), actions, keymap);
        drop(state);
        app.setMainMenu(Some(&menu));
        // When running outside an app bundle, AppKit replaces the application
        // menu's title with the process name. Setting it again after the
        // menu is installed makes the configured name stick.
        if let Some(application_menu) = menus.first()
            && let Some(submenu) = menu.itemAtIndex(0).and_then(|item| item.submenu())
        {
            submenu.setTitle(&NSString::from_str(&application_menu.name));
        }
        self.0.lock().menus = Some(menus.into_iter().map(|menu| menu.owned()).collect());
    }

    fn get_menus(&self) -> Option<Vec<OwnedMenu>> {
        self.0.lock().menus.clone()
    }

    fn set_dock_menu(&self, menu: Vec<MenuItem>, keymap: &Keymap) {
        let delegate = application_delegate(&shared_application(self.1));
        let mut state = self.0.lock();
        let actions = &mut state.dock_menu_actions;
        actions.clear();
        let dock_menu = self.create_dock_menu(menu, delegate.as_deref(), actions, keymap);
        state.dock_menu = Some(dock_menu);
    }

    fn add_recent_document(&self, path: &Path) {
        if let Some(path_str) = path.to_str() {
            NSDocumentController::sharedDocumentController(self.1)
                .noteNewRecentDocumentURL(&NSURL::fileURLWithPath(&NSString::from_str(path_str)));
        }
    }

    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        let url = NSBundle::mainBundle()
            .URLForAuxiliaryExecutable(&NSString::from_str(name))
            .context("resource not found")?;
        ns_url_to_path(&url)
    }

    /// Match cursor style to one of the styles available
    /// in macOS's [NSCursor](https://developer.apple.com/documentation/appkit/nscursor).
    fn set_cursor_style(&self, style: CursorStyle) {
        unsafe {
            set_active_window_cursor_style(style);
        }
    }

    fn hide_cursor_until_mouse_moves(&self) {
        let cursor_visible = self.0.lock().cursor_visible.clone();
        if !cursor_visible.swap(false, Ordering::Relaxed) {
            return;
        }
        NSCursor::setHiddenUntilMouseMoves(true);
    }

    fn is_cursor_visible(&self) -> bool {
        self.0.lock().cursor_visible.load(Ordering::Relaxed)
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        NSScroller::preferredScrollerStyle(self.1) == NSScrollerStyle::Overlay
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        let state = self.0.lock();
        state.general_pasteboard.read()
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        let state = self.0.lock();
        state.general_pasteboard.write(item);
    }

    fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
        let state = self.0.lock();
        state.find_pasteboard.read()
    }

    fn write_to_find_pasteboard(&self, item: ClipboardItem) {
        let state = self.0.lock();
        state.find_pasteboard.write(item);
    }

    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        let url = url.to_string();
        let username = username.to_string();
        let password = password.to_vec();
        self.background_executor().spawn(async move {
            unsafe {
                use security::*;

                let url = CFString::from(url.as_str());
                let username = CFString::from(username.as_str());
                let password = CFData::from_buffer(&password);

                // First, check if there are already credentials for the given server. If so, then
                // update the username and password.
                let mut verb = "updating";
                let mut query_attrs = CFMutableDictionary::with_capacity(2);
                query_attrs.set(kSecClass as *const _, kSecClassInternetPassword as *const _);
                query_attrs.set(kSecAttrServer as *const _, url.as_CFTypeRef());

                let mut attrs = CFMutableDictionary::with_capacity(4);
                attrs.set(kSecClass as *const _, kSecClassInternetPassword as *const _);
                attrs.set(kSecAttrServer as *const _, url.as_CFTypeRef());
                attrs.set(kSecAttrAccount as *const _, username.as_CFTypeRef());
                attrs.set(kSecValueData as *const _, password.as_CFTypeRef());

                let mut status = SecItemUpdate(
                    query_attrs.as_concrete_TypeRef(),
                    attrs.as_concrete_TypeRef(),
                );

                // If there were no existing credentials for the given server, then create them.
                if status == errSecItemNotFound {
                    verb = "creating";
                    status = SecItemAdd(attrs.as_concrete_TypeRef(), ptr::null_mut());
                }
                anyhow::ensure!(status == errSecSuccess, "{verb} password failed: {status}");
            }
            Ok(())
        })
    }

    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        let url = url.to_string();
        self.background_executor().spawn(async move {
            let url = CFString::from(url.as_str());
            let cf_true = CFBoolean::true_value().as_CFTypeRef();

            unsafe {
                use security::*;

                // Find any credentials for the given server URL.
                let mut attrs = CFMutableDictionary::with_capacity(5);
                attrs.set(kSecClass as *const _, kSecClassInternetPassword as *const _);
                attrs.set(kSecAttrServer as *const _, url.as_CFTypeRef());
                attrs.set(kSecReturnAttributes as *const _, cf_true);
                attrs.set(kSecReturnData as *const _, cf_true);

                let mut result = CFTypeRef::from(ptr::null());
                let status = SecItemCopyMatching(attrs.as_concrete_TypeRef(), &mut result);
                match status {
                    security::errSecSuccess => {}
                    security::errSecItemNotFound | security::errSecUserCanceled => return Ok(None),
                    _ => anyhow::bail!("reading password failed: {status}"),
                }

                let result = CFType::wrap_under_create_rule(result)
                    .downcast::<CFDictionary>()
                    .context("keychain item was not a dictionary")?;
                let username = result
                    .find(kSecAttrAccount as *const _)
                    .context("account was missing from keychain item")?;
                let username = CFType::wrap_under_get_rule(*username)
                    .downcast::<CFString>()
                    .context("account was not a string")?;
                let password = result
                    .find(kSecValueData as *const _)
                    .context("password was missing from keychain item")?;
                let password = CFType::wrap_under_get_rule(*password)
                    .downcast::<CFData>()
                    .context("password was not a string")?;

                Ok(Some((username.to_string(), password.bytes().to_vec())))
            }
        })
    }

    fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
        let url = url.to_string();

        self.background_executor().spawn(async move {
            unsafe {
                use security::*;

                let url = CFString::from(url.as_str());
                let mut query_attrs = CFMutableDictionary::with_capacity(2);
                query_attrs.set(kSecClass as *const _, kSecClassInternetPassword as *const _);
                query_attrs.set(kSecAttrServer as *const _, url.as_CFTypeRef());

                let status = SecItemDelete(query_attrs.as_concrete_TypeRef());
                anyhow::ensure!(status == errSecSuccess, "delete password failed: {status}");
            }
            Ok(())
        })
    }
}

unsafe fn get_mac_platform(object: &AnyObject) -> &MacPlatform {
    unsafe {
        let platform_ptr = *instance_variable::<*mut c_void>(object, MAC_PLATFORM_IVAR);
        assert!(!platform_ptr.is_null());
        &*(platform_ptr as *const MacPlatform)
    }
}

extern "C" fn will_finish_launching(_this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let user_defaults = NSUserDefaults::standardUserDefaults();

    // The autofill heuristic controller causes slowdown and high CPU usage.
    // We don't know exactly why. This disables the full heuristic controller.
    //
    // Adapted from: https://github.com/ghostty-org/ghostty/pull/8625
    let name = NSString::from_str("NSAutoFillHeuristicControllerEnabled");
    if user_defaults.objectForKey(&name).is_none() {
        user_defaults.setBool_forKey(false, &name);
    }
}

extern "C" fn did_finish_launching(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let platform = unsafe { get_mac_platform(this) };
    shared_application(platform.1).setActivationPolicy(NSApplicationActivationPolicy::Regular);

    // SAFETY: The class of `this` has a method for each of the selectors, and the object lives as
    // long as the application.
    unsafe {
        let notification_center = NSNotificationCenter::defaultCenter();
        notification_center.addObserver_selector_name_object(
            this,
            sel!(onKeyboardLayoutChange:),
            Some(NSTextInputContextKeyboardSelectionDidChangeNotification),
            None,
        );
        notification_center.addObserver_selector_name_object(
            this,
            sel!(onThermalStateChange:),
            Some(NSProcessInfoThermalStateDidChangeNotification),
            Some(&NSProcessInfo::processInfo()),
        );
    }

    let callback = {
        let mut state = platform.0.lock();
        if !state.system_wake_observer_registered {
            unsafe { register_system_wake_observer(this) };
            state.system_wake_observer_registered = true;
        }
        state.finish_launching.take()
    };
    if let Some(callback) = callback {
        callback();
    }
}

/// # Safety
///
/// `observer` must implement `onSystemWake:` and `onFrameSourceWake:`, and live as long as the
/// application.
unsafe fn register_system_wake_observer(observer: &AnyObject) {
    unsafe {
        let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();
        workspace_center.addObserver_selector_name_object(
            observer,
            sel!(onSystemWake:),
            Some(NSWorkspaceDidWakeNotification),
            None,
        );
        // Display sleep and user switching can stop CVDisplayLink without a window event.
        for name in [
            NSWorkspaceDidWakeNotification,
            NSWorkspaceScreensDidWakeNotification,
            NSWorkspaceSessionDidBecomeActiveNotification,
        ] {
            workspace_center.addObserver_selector_name_object(
                observer,
                sel!(onFrameSourceWake:),
                Some(name),
                None,
            );
        }
    }
}

extern "C" fn should_handle_reopen(
    this: &AnyObject,
    _: Sel,
    _: *mut AnyObject,
    has_open_windows: Bool,
) -> Bool {
    if !has_open_windows.as_bool() {
        let platform = unsafe { get_mac_platform(this) };
        let mut lock = platform.0.lock();
        if let Some(mut callback) = lock.reopen.take() {
            drop(lock);
            callback();
            platform.0.lock().reopen.get_or_insert(callback);
        }
    }
    // The method used to be declared without a result, which AppKit read from whatever was left in
    // the register. This is what an application without the method gets.
    Bool::YES
}

extern "C" fn should_terminate(
    this: &AnyObject,
    _: Sel,
    _: *mut AnyObject,
) -> NSApplicationTerminateReply {
    let platform = unsafe { get_mac_platform(this) };
    let mut lock = platform.0.lock();
    if let Some(mut callback) = lock.quit.take() {
        drop(lock);
        // NSTerminateLater keeps this frame on the stack, so a borrowed app
        // state could not be retried here; applicationWillTerminate: tries again.
        if !callback() {
            log::warn!("app state was borrowed while terminating; shutdown deferred");
        }
        platform.0.lock().quit.get_or_insert(callback);
    }
    NSApplicationTerminateReply::TerminateNow
}

extern "C" fn will_terminate(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let platform = unsafe { get_mac_platform(this) };
    let mut lock = platform.0.lock();
    if let Some(mut callback) = lock.quit.take() {
        drop(lock);
        callback();
        platform.0.lock().quit.get_or_insert(callback);
    }
}

extern "C" fn on_keyboard_layout_change(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let platform = unsafe { get_mac_platform(this) };
    let mut lock = platform.0.lock();
    let keyboard_layout = MacKeyboardLayout::new();
    lock.keyboard_mapper = Rc::new(MacKeyboardMapper::new(keyboard_layout.id()));
    if let Some(mut callback) = lock.on_keyboard_layout_change.take() {
        drop(lock);
        callback();
        platform
            .0
            .lock()
            .on_keyboard_layout_change
            .get_or_insert(callback);
    }
}

extern "C" fn on_thermal_state_change(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    // Defer to the next run loop iteration to avoid re-entrant borrows of the App RefCell,
    // as NSNotificationCenter delivers this notification synchronously and it may fire while
    // the App is already borrowed (same pattern as quit() above).
    let platform = unsafe { get_mac_platform(this) };
    let platform_ptr = platform as *const MacPlatform as *mut c_void;
    unsafe {
        DispatchQueue::main().exec_async_f(platform_ptr, on_thermal_state_change);
    }

    extern "C" fn on_thermal_state_change(context: *mut c_void) {
        let platform = unsafe { &*(context as *const MacPlatform) };
        let mut lock = platform.0.lock();
        if let Some(mut callback) = lock.on_thermal_state_change.take() {
            drop(lock);
            callback();
            platform
                .0
                .lock()
                .on_thermal_state_change
                .get_or_insert(callback);
        }
    }
}

extern "C" fn on_frame_source_wake(_: &AnyObject, _: Sel, _: *mut AnyObject) {
    // Do not restart links inside an AppKit callback holding a window lock.
    unsafe {
        DispatchQueue::main().exec_async_f(std::ptr::null_mut(), restart);
    }
    extern "C" fn restart(_: *mut c_void) {
        if let Some(marker) = MainThreadMarker::new() {
            MacWindow::restart_frame_sources(marker);
        }
    }
}

extern "C" fn on_system_wake(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    // SAFETY: this is the registered app delegate carrying MAC_PLATFORM_IVAR.
    let platform = unsafe { get_mac_platform(this) };
    let platform_ptr = platform as *const MacPlatform as *mut c_void;
    // SAFETY: platform lives for the process lifetime while callbacks are registered.
    unsafe {
        DispatchQueue::main().exec_async_f(platform_ptr, on_system_wake);
    }

    extern "C" fn on_system_wake(context: *mut c_void) {
        // SAFETY: context is the MacPlatform pointer queued above.
        let platform = unsafe { &*(context as *const MacPlatform) };
        let mut lock = platform.0.lock();
        if let Some(mut callback) = lock.on_system_wake.take() {
            drop(lock);
            callback();
            platform.0.lock().on_system_wake.get_or_insert(callback);
        }
    }
}

extern "C" fn open_urls(this: &AnyObject, _: Sel, _: *mut AnyObject, urls: &NSArray<NSURL>) {
    let urls = urls
        .iter()
        .filter_map(|url| {
            let string = url.absoluteString();
            if string.is_none() {
                log::error!("asked to open a URL that has no absolute form: {url:?}");
            }
            Some(string?.to_string())
        })
        .collect::<Vec<_>>();
    let platform = unsafe { get_mac_platform(this) };
    let mut lock = platform.0.lock();
    if let Some(mut callback) = lock.open_urls.take() {
        drop(lock);
        callback(urls);
        platform.0.lock().open_urls.get_or_insert(callback);
    }
}

fn menu_action_for_tag(state: &MacPlatformState, tag: NSInteger) -> Option<Box<dyn Action>> {
    let (actions, index) = if tag >= DOCK_MENU_TAG_OFFSET {
        (&state.dock_menu_actions, tag - DOCK_MENU_TAG_OFFSET)
    } else {
        (&state.menu_actions, tag)
    };
    let index = usize::try_from(index).ok()?;
    actions.get(index).map(|action| action.boxed_clone())
}

/// The tag of what a menu action is sent by, which need not be one of our menu items: anything can
/// send `copy:` along the responder chain.
fn sender_tag(sender: Option<&AnyObject>) -> Option<NSInteger> {
    Some(sender?.downcast_ref::<NSMenuItem>()?.tag())
}

extern "C" fn handle_menu_item(this: &AnyObject, _: Sel, item: Option<&AnyObject>) {
    let platform = unsafe { get_mac_platform(this) };
    let mut lock = platform.0.lock();
    let Some(action) = sender_tag(item).and_then(|tag| menu_action_for_tag(&lock, tag)) else {
        return;
    };
    if let Some(mut callback) = lock.menu_command.take() {
        drop(lock);
        callback(&*action);
        platform.0.lock().menu_command.get_or_insert(callback);
    }
}

extern "C" fn validate_menu_item(this: &AnyObject, _: Sel, item: Option<&AnyObject>) -> Bool {
    let mut result = false;
    let platform = unsafe { get_mac_platform(this) };
    let mut lock = platform.0.lock();
    let Some(action) = sender_tag(item).and_then(|tag| menu_action_for_tag(&lock, tag)) else {
        return Bool::NO;
    };
    if let Some(mut callback) = lock.validate_menu_command.take() {
        drop(lock);
        result = callback(action.as_ref());
        platform
            .0
            .lock()
            .validate_menu_command
            .get_or_insert(callback);
    }
    Bool::new(result)
}

extern "C" fn menu_will_open(this: &AnyObject, _: Sel, _: *mut AnyObject) {
    let platform = unsafe { get_mac_platform(this) };
    let mut lock = platform.0.lock();
    if let Some(mut callback) = lock.will_open_menu.take() {
        drop(lock);
        callback();
        platform.0.lock().will_open_menu.get_or_insert(callback);
    }
}

extern "C" fn handle_dock_menu(this: &AnyObject, _: Sel, _: *mut AnyObject) -> *const NSMenu {
    let platform = unsafe { get_mac_platform(this) };
    let state = platform.0.lock();
    state
        .dock_menu
        .as_ref()
        .map_or(ptr::null(), Retained::as_ptr)
}

pub(crate) fn ns_url_to_path(url: &NSURL) -> Result<PathBuf> {
    url.to_file_path()
        .with_context(|| format!("url is not a file path: {url:?}"))
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    pub(super) fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    pub(super) fn TISCopyCurrentKeyboardInputSource() -> *mut c_void;
    pub(super) fn TISGetInputSourceProperty(
        inputSource: *mut c_void,
        propertyKey: *const c_void,
    ) -> *mut c_void;

    pub(super) fn UCKeyTranslate(
        keyLayoutPtr: *const ::std::os::raw::c_void,
        virtualKeyCode: u16,
        keyAction: u16,
        modifierKeyState: u32,
        keyboardType: u32,
        keyTranslateOptions: u32,
        deadKeyState: *mut u32,
        maxStringLength: usize,
        actualStringLength: *mut usize,
        unicodeString: *mut u16,
    ) -> u32;
    pub(super) fn LMGetKbdType() -> u16;
    pub(super) static kTISPropertyUnicodeKeyLayoutData: CFStringRef;
    pub(super) static kTISPropertyInputSourceID: CFStringRef;
    pub(super) static kTISPropertyLocalizedName: CFStringRef;
    pub(super) static kTISPropertyInputSourceIsASCIICapable: CFStringRef;
    pub(super) static kTISPropertyInputSourceType: CFStringRef;
    pub(super) static kTISTypeKeyboardInputMode: CFStringRef;
}

mod security {
    #![allow(non_upper_case_globals)]
    use super::*;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        pub static kSecClass: CFStringRef;
        pub static kSecClassInternetPassword: CFStringRef;
        pub static kSecAttrServer: CFStringRef;
        pub static kSecAttrAccount: CFStringRef;
        pub static kSecValueData: CFStringRef;
        pub static kSecReturnAttributes: CFStringRef;
        pub static kSecReturnData: CFStringRef;

        pub fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        pub fn SecItemUpdate(query: CFDictionaryRef, attributes: CFDictionaryRef) -> OSStatus;
        pub fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
        pub fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    }

    pub const errSecSuccess: OSStatus = 0;
    pub const errSecUserCanceled: OSStatus = -128;
    pub const errSecItemNotFound: OSStatus = -25300;
}
