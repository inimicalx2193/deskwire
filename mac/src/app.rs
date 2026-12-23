//! The window: shows the picture and pointer, and collects input. Closing it
//! disconnects and leaves only the menu bar icon.
//!
//! Everything here runs on the main thread. Other threads use the functions
//! near the end, which hand their work over.

use crate::{net, popup::Popup};
use block2::RcBlock;
use deskwire_core::{
    files::{size_text, worth_sending},
    input_map::{modifier_bit, scan_code, to_host, Held, Wheel, CAPS_LOCK},
    secure::{pair, Identity, Key},
    wire::{clip_messages, Msg},
    PORT,
};
use dispatch2::DispatchQueue;
use objc2::{
    define_class, msg_send, rc::Retained, runtime::AnyObject, runtime::Bool, runtime::ProtocolObject, sel, AnyThread, DefinedClass,
    MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_quartz_core::{kCAGravityResizeAspect, CALayer, CATransaction};
use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    ptr::{null_mut, NonNull},
    sync::mpsc,
};

pub struct Pointer {
    pub w: u16,
    pub h: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    pub rgba: Vec<u8>,
}

struct Ui {
    window: Retained<NSWindow>,
    view: Retained<View>,
    layer: Retained<CALayer>,
    _delegate: Retained<Delegate>,
    menu_bar: MenuBar,
    popup: Popup,
    /// Shown while Windows ignores input, for the reason in `blocked`.
    notice: Popup,
    blocked: Cell<u8>,
    /// Close the window once it has left full screen.
    closing: Cell<bool>,
    host: Cell<(u16, u16)>,
    held: RefCell<Held>,
    wheel: RefCell<Wheel>,
    pointer: RefCell<Option<Pointer>>,
    pointer_visible: Cell<bool>,
    /// Clipboard version already shared, in either direction.
    clip_seen: Cell<isize>,
}

/// The menu bar icon and the parts of its menu that change.
struct MenuBar {
    item: Retained<NSStatusItem>,
    status: Retained<NSMenuItem>,
    disconnect: Retained<NSMenuItem>,
}

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
}

fn with_ui(f: impl FnOnce(&Ui)) {
    UI.with(|u| {
        if let Some(u) = u.get() {
            f(u);
        }
    });
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DeskwireView"]
    #[ivars = RefCell<Option<Retained<NSCursor>>>]
    struct View;

    impl View {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if let Some(c) = &*self.ivars().borrow() {
                self.addCursorRect_cursor(self.bounds(), c);
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, e: &NSEvent) {
            self.moved(e);
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            self.moved(e);
        }
        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, e: &NSEvent) {
            self.moved(e);
        }
        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, e: &NSEvent) {
            self.moved(e);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            self.button(e, 0, true);
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, e: &NSEvent) {
            self.button(e, 0, false);
        }
        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, e: &NSEvent) {
            self.button(e, 1, true);
        }
        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, e: &NSEvent) {
            self.button(e, 1, false);
        }
        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, e: &NSEvent) {
            self.button(e, e.buttonNumber(), true);
        }
        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, e: &NSEvent) {
            self.button(e, e.buttonNumber(), false);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, e: &NSEvent) {
            with_ui(|ui| {
                let d = (e.scrollingDeltaX(), e.scrollingDeltaY());
                let w = ui.wheel.borrow_mut().add(d.0, d.1, e.hasPreciseScrollingDeltas());
                if let Some((dx, dy)) = w {
                    net::send(Msg::Wheel { dx, dy });
                }
            });
        }
    }
);

impl View {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(None));
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn moved(&self, e: &NSEvent) {
        let p = self.convertPoint_fromView(e.locationInWindow(), None);
        let size = self.bounds().size;
        with_ui(|ui| {
            // Mac views count upwards from the bottom.
            let (x, y) = to_host((p.x, size.height - p.y), (size.width, size.height), ui.host.get());
            net::send(Msg::MouseMove { x, y });
        });
    }

    fn button(&self, e: &NSEvent, button: isize, down: bool) {
        self.moved(e);
        if let Ok(button) = u8::try_from(button) {
            net::send(Msg::MouseButton { button, down });
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DeskwireDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn quit_with_window(&self, _: &NSApplication) -> bool {
            false
        }

        /// Opening the app again, or clicking its Dock icon.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _: &NSApplication, _: bool) -> bool {
            with_ui(open_window);
            true
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _: &NSWindow) -> bool {
            with_ui(close_window);
            false
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn left_full_screen(&self, _: &NSNotification) {
            with_ui(|ui| {
                if ui.closing.replace(false) {
                    close_window(ui);
                }
            });
        }
        #[unsafe(method(windowDidBecomeKey:))]
        fn became_key(&self, _: &NSNotification) {
            // Runs before any key press, so a paste gets the newest text.
            with_ui(share_clipboard);
        }

        #[unsafe(method(windowDidResignKey:))]
        fn resigned_key(&self, _: &NSNotification) {
            with_ui(release_keys);
        }

        #[unsafe(method(windowDidResize:))]
        fn resized(&self, _: &NSNotification) {
            with_ui(draw_pointer);
        }
    }

    impl Delegate {
        #[unsafe(method(openWindow:))]
        fn open_window(&self, _: Option<&AnyObject>) {
            with_ui(open_window);
        }

        #[unsafe(method(disconnect:))]
        fn disconnect(&self, _: Option<&AnyObject>) {
            with_ui(close_window);
        }

        #[unsafe(method(forgetHost:))]
        fn forget_host(&self, _: Option<&AnyObject>) {
            if let Ok(me) = identity() {
                let _ = me.forget_host();
            }
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

fn open_window(ui: &Ui) {
    let app = NSApplication::sharedApplication(ui.window.mtm());
    ui.closing.set(false);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    net::set_wanted(true);
    ui.window.makeKeyAndOrderFront(None);
    #[allow(deprecated)] // its replacement needs macOS 14
    app.activateIgnoringOtherApps(true);
}

/// Disconnects and hides the window and the Dock icon.
fn close_window(ui: &Ui) {
    if ui.window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        // Hiding it now would leave an empty full-screen space behind.
        if !ui.closing.replace(true) {
            ui.window.toggleFullScreen(None);
        }
        return;
    }
    release_keys(ui);
    net::set_wanted(false);
    ui.window.orderOut(None);
    unsafe { ui.layer.setContents(None) };
    NSApplication::sharedApplication(ui.window.mtm()).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

fn send_key((scan, extended, down): (u8, bool, bool)) {
    net::send(Msg::Key { scan, extended, down });
}

fn release_keys(ui: &Ui) {
    let keys = ui.held.borrow_mut().release_all();
    keys.into_iter().for_each(send_key);
}

/// Handles a key event. Returns true when the Mac should not see it too.
fn key_event(ui: &Ui, e: &NSEvent) -> bool {
    if !ui.window.isKeyWindow() {
        return false;
    }
    let (code, flags) = (e.keyCode(), e.modifierFlags());
    match e.r#type() {
        NSEventType::KeyDown => {
            let command = flags.contains(NSEventModifierFlags::Command);
            let control = flags.contains(NSEventModifierFlags::Control);
            // Kept for the Mac: Cmd+Q quits, Ctrl+Cmd+F toggles full screen.
            if command && (code == 12 || control && code == 3) {
                return false;
            }
            let k = ui.held.borrow_mut().change(code, true);
            k.into_iter().for_each(send_key);
        }
        NSEventType::KeyUp => {
            let k = ui.held.borrow_mut().change(code, false);
            k.into_iter().for_each(send_key);
        }
        NSEventType::FlagsChanged if code == CAPS_LOCK => {
            // Macs report one event per press, so send a whole key press.
            if let Some((scan, ext)) = scan_code(code) {
                send_key((scan, ext, true));
                send_key((scan, ext, false));
            }
        }
        NSEventType::FlagsChanged => {
            if let Some(bit) = modifier_bit(code) {
                let k = ui.held.borrow_mut().change(code, flags.0 & bit != 0);
                k.into_iter().for_each(send_key);
            }
        }
        _ => return false,
    }
    true
}

/// Sends text and files copied on this Mac. Only called while the window is in use.
fn share_clipboard(ui: &Ui) {
    let pb = NSPasteboard::generalPasteboard();
    let n = pb.changeCount();
    if n == ui.clip_seen.get() || !ui.window.isKeyWindow() {
        return;
    }
    // Password managers mark what they copy with this type.
    let private = NSArray::from_slice(&[ns_string!("org.nspasteboard.ConcealedType")]);
    if pb.availableTypeFromArray(&private).is_some() {
        ui.clip_seen.set(n);
        return;
    }
    // Files come first: Finder also puts their names there as text.
    let files = copied_files(&pb);
    if !files.is_empty() {
        let files = worth_sending(files, &received());
        if files.is_empty() {
            net::offer_files(None);
            ui.clip_seen.set(n);
        } else if net::offer_files(Some(files)) {
            ui.clip_seen.set(n);
        }
        return;
    }
    net::offer_files(None);
    let text = pb.stringForType(unsafe { NSPasteboardTypeString });
    let sent = clip_messages(&text.map(|t| t.to_string()).unwrap_or_default()).into_iter().all(net::send);
    // Without a connection, try again once there is one.
    if sent {
        ui.clip_seen.set(n);
    }
}

fn copied_files(pb: &NSPasteboard) -> Vec<PathBuf> {
    let items = pb.pasteboardItems().map(|i| i.to_vec()).unwrap_or_default();
    items
        .iter()
        .filter_map(|i| i.stringForType(ns_string!("public.file-url")))
        .filter_map(|s| NSURL::URLWithString(&s)?.path())
        .map(|p| PathBuf::from(p.to_string()))
        .collect()
}

/// Builds the Mac cursor from the host's pointer, at the picture's scale.
fn draw_pointer(ui: &Ui) {
    let size = ui.view.bounds().size;
    let (hw, hh) = ui.host.get();
    let scale = (size.width / hw as f64).min(size.height / hh as f64);
    let blank = Pointer { w: 1, h: 1, hot_x: 0, hot_y: 0, rgba: vec![0; 4] };
    let pointer = ui.pointer.borrow();
    let Some(p) = (if ui.pointer_visible.get() { pointer.as_ref() } else { Some(&blank) }) else { return };
    if let Some(c) = cursor(p, scale) {
        *ui.view.ivars().borrow_mut() = Some(c);
        ui.window.invalidateCursorRectsForView(&ui.view);
    }
}

fn cursor(p: &Pointer, scale: f64) -> Option<Retained<NSCursor>> {
    let (w, h) = (p.w as isize, p.h as isize);
    if w == 0 || h == 0 || p.rgba.len() != (w * h * 4) as usize || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let size = NSSize::new((w as f64 * scale).max(1.0), (h as f64 * scale).max(1.0));
    unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), null_mut(), w, h, 8, 4, true, false,
            NSDeviceRGBColorSpace, NSBitmapFormat::AlphaNonpremultiplied, w * 4, 32,
        )?;
        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(p.rgba.as_ptr(), data, p.rgba.len());
        rep.setSize(size);
        let image = NSImage::initWithSize(NSImage::alloc(), size);
        image.addRepresentation(&rep);
        let hot = NSPoint::new(p.hot_x as f64 * scale, p.hot_y as f64 * scale);
        Some(NSCursor::initWithImage_hotSpot(NSCursor::alloc(), &image, hot))
    }
}

fn on_main(f: impl FnOnce(&Ui) + Send + 'static) {
    DispatchQueue::main().exec_async(move || with_ui(f));
}

pub fn show(s: net::Surface) {
    on_main(move |ui| {
        let s = s;
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        unsafe { ui.layer.setContents(Some(&s.0)) };
        CATransaction::commit();
    });
}

pub fn set_status(connected: bool, text: String) {
    on_main(move |ui| {
        let title = if connected { "Deskwire".into() } else { format!("Deskwire: {text}") };
        ui.window.setTitle(&NSString::from_str(&title));
        ui.menu_bar.status.setTitle(&NSString::from_str(&text));
        ui.menu_bar.disconnect.setEnabled(connected);
        if let Some(b) = ui.menu_bar.item.button(ui.window.mtm()) {
            b.setAppearsDisabled(!connected);
        }
    });
}

/// Shows how far a file copy is.
pub fn copying(title: &'static str, percent: u8, total: u64) {
    on_main(move |ui| ui.popup.progress(&ui.window, title, &format!("{percent}% of {}", size_text(total)), percent));
}

/// Shows how a file copy ended.
pub fn copied(title: &'static str, detail: String) {
    on_main(move |ui| ui.popup.finish(&ui.window, title, &detail));
}

pub fn hide_copy() {
    on_main(|ui| ui.popup.hide());
}

pub fn copy_disconnected() {
    on_main(|ui| ui.popup.disconnected(&ui.window));
}

pub fn set_blocked(why: u8) {
    on_main(move |ui| {
        ui.blocked.set(why);
        show_blocked(ui);
    });
}

/// Explains why input does nothing, but only while Deskwire is in use.
fn show_blocked(ui: &Ui) {
    let (title, detail) = match ui.blocked.get() {
        _ if !ui.window.isKeyWindow() => return ui.notice.hide(),
        0 => return ui.notice.hide(),
        1 => ("An administrator window is in front", "Deskwire can't control it yet. To allow that, open Deskwire on the Windows computer and turn on control of Task Manager."),
        _ => ("Windows needs you at the computer", "It is locked or showing an admin prompt. To control those from here, turn that on in Deskwire on Windows."),
    };
    ui.notice.finish(&ui.window, title, detail);
}

/// Puts received files on the clipboard, ready to paste in Finder.
pub fn set_copied_files(paths: Vec<PathBuf>) {
    on_main(move |ui| {
        let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
            .iter()
            .map(|p| ProtocolObject::from_retained(NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()))))
            .collect();
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        pb.writeObjects(&NSArray::from_retained_slice(&urls));
        ui.clip_seen.set(pb.changeCount());
    });
}

pub fn set_host_size(w: u16, h: u16) {
    on_main(move |ui| {
        ui.host.set((w.max(1), h.max(1)));
        draw_pointer(ui);
        share_clipboard(ui);
    });
}

pub fn set_pointer(p: Pointer) {
    on_main(move |ui| {
        *ui.pointer.borrow_mut() = Some(p);
        draw_pointer(ui);
    });
}

pub fn set_pointer_visible(v: bool) {
    on_main(move |ui| {
        ui.pointer_visible.set(v);
        draw_pointer(ui);
    });
}

pub fn set_clipboard(text: String) {
    on_main(move |ui| {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        pb.setString_forType(&NSString::from_str(&text), unsafe { NSPasteboardTypeString });
        ui.clip_seen.set(pb.changeCount());
    });
}

/// The folder with this Mac's keys and the files it received.
fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".deskwire")
}

fn received() -> PathBuf {
    home().join("received")
}

fn identity() -> std::io::Result<Identity> {
    Identity::load(&home())
}

/// Asks for the address and pairing code. None means the user chose `cancel`.
fn ask(mtm: MainThreadMarker, note: &str, addr: &str, cancel: &NSString) -> Option<(String, String)> {
    let field = |text: &str, hint: &str, y: f64| {
        let f = NSTextField::textFieldWithString(&NSString::from_str(text), mtm);
        f.setPlaceholderString(Some(&NSString::from_str(hint)));
        f.setFrame(NSRect::new(NSPoint::new(0.0, y), NSSize::new(300.0, 24.0)));
        f
    };
    let (a, c) = (field(addr, "Address, such as 192.168.1.20", 32.0), field("", "Pairing code", 0.0));
    let both = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 56.0)));
    both.addSubview(&a);
    both.addSubview(&c);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(ns_string!("Connect to your Windows computer"));
    alert.setInformativeText(&NSString::from_str(note));
    alert.addButtonWithTitle(ns_string!("Pair"));
    alert.addButtonWithTitle(cancel);
    alert.setAccessoryView(Some(&both));
    (alert.runModal() == NSAlertFirstButtonReturn).then(|| (a.stringValue().to_string(), c.stringValue().to_string()))
}

/// Returns the paired host, pairing first if needed.
fn choose_host(mtm: MainThreadMarker, me: &Identity) -> Option<(String, Key)> {
    if let Some(h) = me.host() {
        return Some(h);
    }
    let note = "Open Deskwire on the Windows computer and click Pair a device. Then enter the address and code it shows.";
    pair_with(mtm, me, note.into(), String::new(), ns_string!("Quit"))
}

/// Waits while the user pairs with a host that no longer knows this Mac.
/// Returns None if they cancelled, which also closes the window. Not for the
/// main thread.
pub fn pair_again(me: Identity, addr: String) -> Option<(String, Key)> {
    let (tx, rx) = mpsc::channel();
    on_main(move |ui| {
        release_keys(ui);
        // The old picture would look as if it were still live.
        unsafe { ui.layer.setContents(None) };
        let note = "The Windows computer no longer recognises this Mac, so they need pairing again. This happens once after \
            you turn control of Task Manager on or off. On the Windows computer, open Deskwire and click Pair a device. Then enter the code it shows.";
        let short = addr.strip_suffix(&format!(":{PORT}")).unwrap_or(&addr).to_string();
        let new = pair_with(ui.window.mtm(), &me, note.into(), short, ns_string!("Cancel"));
        if new.is_none() {
            // Leaving full screen takes a moment, so stop connecting first.
            net::set_wanted(false);
            close_window(ui);
        }
        let _ = tx.send(new);
    });
    rx.recv().ok().flatten()
}

/// Asks until pairing works or the user gives up.
fn pair_with(mtm: MainThreadMarker, me: &Identity, mut note: String, mut last: String, cancel: &NSString) -> Option<(String, Key)> {
    loop {
        let (addr, code) = ask(mtm, &note, &last, cancel)?;
        last = addr.trim().to_string();
        let full = if last.contains(':') { last.clone() } else { format!("{last}:{PORT}") };
        match net::dial(&full).and_then(|s| pair(s, me, &code)).and_then(|k| me.set_host(&full, &k).map(|_| k)) {
            Ok(k) => return Some((full, k)),
            Err(e) => note = format!("That did not work: {e}. Check the address and code, then try again."),
        }
    }
}

fn menu(mtm: MainThreadMarker, delegate: &Delegate) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);
    let add = |title: &NSString| {
        let item = NSMenuItem::new(mtm);
        let m = NSMenu::initWithTitle(NSMenu::alloc(mtm), title);
        item.setSubmenu(Some(&m));
        bar.addItem(&item);
        m
    };
    unsafe {
        let app = add(ns_string!("Deskwire"));
        let forget = app.addItemWithTitle_action_keyEquivalent(ns_string!("Forget This Computer and Quit"), Some(sel!(forgetHost:)), ns_string!(""));
        forget.setTarget(Some(delegate));
        app.addItemWithTitle_action_keyEquivalent(ns_string!("Quit Deskwire"), Some(sel!(terminate:)), ns_string!("q"));
        // Makes the usual shortcuts work in the pairing window.
        let edit = add(ns_string!("Edit"));
        edit.addItemWithTitle_action_keyEquivalent(ns_string!("Cut"), Some(sel!(cut:)), ns_string!("x"));
        edit.addItemWithTitle_action_keyEquivalent(ns_string!("Copy"), Some(sel!(copy:)), ns_string!("c"));
        edit.addItemWithTitle_action_keyEquivalent(ns_string!("Paste"), Some(sel!(paste:)), ns_string!("v"));
        edit.addItemWithTitle_action_keyEquivalent(ns_string!("Select All"), Some(sel!(selectAll:)), ns_string!("a"));
        let view = add(ns_string!("View"));
        let full = view.addItemWithTitle_action_keyEquivalent(ns_string!("Toggle Full Screen"), Some(sel!(toggleFullScreen:)), ns_string!("f"));
        full.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
    }
    bar
}

/// The two panes of the app icon in one colour. macOS picks the colour to
/// suit the menu bar, and draws this again at whatever sharpness it needs.
fn menu_bar_picture() -> Retained<NSImage> {
    let pane = |x: f64, y: f64, w: f64, h: f64, r: f64| {
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)), r, r)
    };
    let draw = RcBlock::new(move |_: NSRect| -> Bool {
        let Some(g) = NSGraphicsContext::currentContext() else { return Bool::NO };
        NSColor::blackColor().set();
        let back = pane(1.75, 2.75, 9.5, 7.5, 1.75);
        back.setLineWidth(1.5);
        back.stroke();
        // A gap around the front pane.
        g.setCompositingOperation(NSCompositingOperation::Clear);
        pane(5.0, 6.0, 14.0, 11.0, 3.0).fill();
        g.setCompositingOperation(NSCompositingOperation::SourceOver);
        pane(6.5, 7.5, 10.5, 8.0, 2.0).fill();
        Bool::YES
    });
    let picture = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(18.0, 18.0), true, &draw);
    picture.setTemplate(true);
    picture.setAccessibilityDescription(Some(ns_string!("Deskwire")));
    picture
}

fn menu_bar(mtm: MainThreadMarker, delegate: &Delegate) -> MenuBar {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    if let Some(b) = item.button(mtm) {
        b.setImage(Some(&menu_bar_picture()));
        b.setAppearsDisabled(true);
    }
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let add = |title: &NSString, action| unsafe {
        let i = menu.addItemWithTitle_action_keyEquivalent(title, action, ns_string!(""));
        i.setTarget(Some(delegate));
        i
    };
    let status = add(ns_string!("Connecting"), None);
    status.setEnabled(false);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(ns_string!("Open Deskwire"), Some(sel!(openWindow:)));
    let disconnect = add(ns_string!("Disconnect"), Some(sel!(disconnect:)));
    disconnect.setEnabled(false);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add(ns_string!("Forget This Computer and Quit"), Some(sel!(forgetHost:)));
    let quit = add(ns_string!("Quit Deskwire"), Some(sel!(terminate:)));
    unsafe { quit.setTarget(Some(&NSApplication::sharedApplication(mtm))) };
    item.setMenu(Some(&menu));
    MenuBar { item, status, disconnect }
}

fn build(mtm: MainThreadMarker, delegate: Retained<Delegate>) -> Ui {
    let area = NSScreen::mainScreen(mtm).map_or(NSSize::new(1280.0, 800.0), |s| s.visibleFrame().size);
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(area.width * 0.9, area.height * 0.9));
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable;
    let window = unsafe {
        let w = NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), frame, style, NSBackingStoreType::Buffered, false);
        w.setReleasedWhenClosed(false);
        w
    };
    let view = View::new(mtm, frame);
    let layer = CALayer::new();
    layer.setContentsGravity(unsafe { kCAGravityResizeAspect });
    // Set before setWantsLayer, so the view leaves the layer's picture alone.
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    window.setBackgroundColor(Some(&NSColor::blackColor()));
    window.setContentView(Some(&view));
    window.setAcceptsMouseMovedEvents(true);
    window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    window.setTitle(ns_string!("Deskwire: connecting"));
    window.center();
    let menu_bar = menu_bar(mtm, &delegate);
    Ui {
        window,
        view,
        layer,
        _delegate: delegate,
        menu_bar,
        popup: Popup::new(mtm, 0.0),
        notice: Popup::new(mtm, 1.0),
        blocked: Cell::new(0),
        closing: Cell::new(false),
        host: Cell::new((1920, 1080)),
        held: RefCell::default(),
        wheel: RefCell::default(),
        pointer: RefCell::default(),
        pointer_visible: Cell::new(true),
        clip_seen: Cell::new(-1),
    }
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let delegate = Delegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setMainMenu(Some(&menu(mtm, &delegate)));
    #[allow(deprecated)] // its replacement needs macOS 14
    app.activateIgnoringOtherApps(true);

    let me = match identity() {
        Ok(me) => me,
        Err(e) => {
            let alert = NSAlert::new(mtm);
            alert.setMessageText(ns_string!("Deskwire could not read its keys"));
            alert.setInformativeText(&NSString::from_str(&e.to_string()));
            alert.runModal();
            return;
        }
    };
    let Some((addr, key)) = choose_host(mtm, &me) else { return };

    let ui = build(mtm, delegate);
    let (window, view) = (ui.window.clone(), ui.view.clone());
    UI.with(|u| u.set(ui).ok());
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));

    // A monitor sees every key first, including releases while Cmd is held,
    // which AppKit does not pass on to views.
    let keys = RcBlock::new(|e: NonNull<NSEvent>| -> *mut NSEvent {
        let mut take = false;
        with_ui(|ui| take = key_event(ui, unsafe { e.as_ref() }));
        if take { null_mut() } else { e.as_ptr() }
    });
    let mask = NSEventMask::KeyDown | NSEventMask::KeyUp | NSEventMask::FlagsChanged;
    let _monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &keys) };
    let poll = RcBlock::new(|_: NonNull<NSTimer>| {
        with_ui(share_clipboard);
        with_ui(|ui| ui.popup.tick());
        with_ui(show_blocked);
    });
    let _timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.3, true, &poll) };

    std::thread::spawn(move || net::run(me, addr, key, received()));
    app.run();
}
