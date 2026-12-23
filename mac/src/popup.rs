//! A small panel in the corner of the screen, for file copies and for telling
//! people why input does nothing. It stays above other apps, as people often
//! switch to Finder while they wait, and it never takes clicks or the keyboard.

use objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

const WIDTH: f64 = 340.0;
const HEIGHT: f64 = 88.0;
const MARGIN: f64 = 16.0;

pub struct Popup {
    panel: Retained<NSPanel>,
    title: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    bar: Retained<NSProgressIndicator>,
    /// Its place in the corner, counted from the top.
    place: f64,
    /// A copy is under way.
    busy: Cell<bool>,
    until: Cell<Option<Instant>>,
}

fn rect(y: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(MARGIN, y), NSSize::new(WIDTH - 2.0 * MARGIN, height))
}

impl Popup {
    pub fn new(mtm: MainThreadMarker, place: f64) -> Self {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, HEIGHT));
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(NSPanel::alloc(mtm), frame, style, NSBackingStoreType::Buffered, false);
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSStatusWindowLevel);
        panel.setHidesOnDeactivate(false);
        panel.setIgnoresMouseEvents(true);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        // Also over full-screen windows, and on whichever desktop is in view.
        panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);

        let back = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
        back.setMaterial(NSVisualEffectMaterial::Popover);
        back.setState(NSVisualEffectState::Active);
        back.setWantsLayer(true);
        if let Some(l) = back.layer() {
            l.setCornerRadius(14.0);
            l.setMasksToBounds(true);
        }
        let title = NSTextField::labelWithString(ns_string!(""), mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        title.setFrame(rect(58.0, 18.0));
        let detail = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
        detail.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        detail.setTextColor(Some(&NSColor::secondaryLabelColor()));
        detail.setSelectable(false);
        detail.setFrame(rect(24.0, 32.0));
        let bar = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm), rect(14.0, 12.0));
        bar.setIndeterminate(false);
        bar.setMinValue(0.0);
        bar.setMaxValue(100.0);
        back.addSubview(&title);
        back.addSubview(&detail);
        back.addSubview(&bar);
        panel.setContentView(Some(&back));
        Self { panel, title, detail, bar, place, busy: Cell::new(false), until: Cell::new(None) }
    }

    fn show(&self, over: &NSWindow, title: &str, detail: &str, seconds: u64) {
        self.title.setStringValue(&NSString::from_str(title));
        self.detail.setStringValue(&NSString::from_str(detail));
        self.until.set(Some(Instant::now() + Duration::from_secs(seconds)));
        if !self.panel.isVisible() {
            // The top right corner of the screen that Deskwire is on.
            if let Some(s) = over.screen().or_else(|| NSScreen::mainScreen(over.mtm())) {
                let f = s.visibleFrame();
                let x = f.origin.x + f.size.width - WIDTH - MARGIN;
                let y = f.origin.y + f.size.height - (HEIGHT + MARGIN) * (self.place + 1.0);
                self.panel.setFrameOrigin(NSPoint::new(x, y));
            }
            self.panel.orderFrontRegardless();
        }
    }

    pub fn progress(&self, over: &NSWindow, title: &str, detail: &str, percent: u8) {
        self.busy.set(true);
        self.bar.setHidden(false);
        self.bar.setDoubleValue(percent as f64);
        // Goes away by itself if the copy stalls for good.
        self.show(over, title, detail, 30);
    }

    pub fn finish(&self, over: &NSWindow, title: &str, detail: &str) {
        self.busy.set(false);
        self.bar.setHidden(true);
        self.show(over, title, detail, 6);
    }

    /// The connection ended, and with it any copy under way.
    pub fn disconnected(&self, over: &NSWindow) {
        if self.busy.get() {
            self.finish(over, "Files not copied", "The connection ended. Copy them again once connected.");
        }
    }

    pub fn hide(&self) {
        self.busy.set(false);
        self.until.set(None);
        self.panel.orderOut(None);
    }

    /// Hides the panel when its time is up. Called a few times a second.
    pub fn tick(&self) {
        if self.until.get().is_some_and(|t| Instant::now() >= t) {
            self.hide();
        }
    }
}
