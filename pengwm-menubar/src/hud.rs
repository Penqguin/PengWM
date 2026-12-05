//! Transient workspace pill renderer (Spec 0002).
//! Display identity is matched against live AppKit geometry on the main thread.
//!
//! Updates arrive via the connection thread into a shared `HudSlot`
//! (the enum lives in `main.rs` — the connection thread is not
//! macOS-gated); `notify_main_thread()` coalesces wakeups onto the main
//! dispatch queue, and a single one-shot `NSTimer` hides an active pill
//! when its deadline arrives (0 Hz while idle).

#[cfg(not(target_os = "macos"))]
pub fn notify_main_thread() {}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use block2::RcBlock;
    use objc2::encode::{Encoding, RefEncode};
    use objc2::rc::Retained;
    use objc2::runtime::NSObjectProtocol;
    use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplicationDidChangeScreenParametersNotification, NSBackingStoreType, NSColor, NSFont,
        NSScreen, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSNotification, NSNotificationCenter, NSNumber, NSPoint, NSRect, NSRunLoop,
        NSRunLoopCommonModes, NSSize, NSString, NSTimer,
    };
    use pengwm_core::command::PillCard;

    use crate::{HudSlot, HudSlotRef};

    /// Fixed pill geometry (points). Cross-reference the daemon-side spec
    /// screenshot expectations: monospaced, dark surface, centered.
    const PADDING_X: f64 = 14.0;
    const PADDING_Y: f64 = 7.0;
    const CORNER_RADIUS: f64 = 9.0;
    const FONT_SIZE: f64 = 12.0;
    /// Dead-center: the pill fully covers a mid-screen strip momentarily —
    /// that's the point ("where did things land"), and it's click-through.
    const WINDOW_LEVEL: isize = 3;

    #[repr(C)]
    struct DispatchQueueS {
        _opaque: [u8; 0],
    }

    extern "C" {
        static _dispatch_main_q: DispatchQueueS;
        fn dispatch_async_f(
            queue: *const DispatchQueueS,
            context: *mut core::ffi::c_void,
            work: extern "C" fn(*mut core::ffi::c_void),
        );
    }

    #[repr(C)]
    struct CGColor {
        _priv: [u8; 0],
    }

    // SAFETY: `CGColorRef` (`struct CGColor *`) is an opaque CoreGraphics type
    // whose Objective-C type encoding for pointers is `^{CGColor=}`.
    unsafe impl RefEncode for CGColor {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
    }

    static DRAIN_PENDING: AtomicBool = AtomicBool::new(false);

    extern "C" fn drain_trampoline(_context: *mut core::ffi::c_void) {
        // Clear before reading HudSlot so any concurrent write + notify after
        // this point either is seen by drain_main_thread() or schedules another pass.
        DRAIN_PENDING.store(false, Ordering::SeqCst);
        drain_main_thread();
    }

    /// Wake the main thread to drain `HudSlot` (coalesced; safe from any thread).
    pub fn notify_main_thread() {
        if !DRAIN_PENDING.swap(true, Ordering::SeqCst) {
            unsafe {
                dispatch_async_f(
                    core::ptr::addr_of!(_dispatch_main_q),
                    core::ptr::null_mut(),
                    drain_trampoline,
                );
            }
        }
    }

    struct HudPanel {
        window: Retained<HudWindow>,
        label: Retained<NSTextField>,
    }

    impl HudPanel {
        fn close_and_order_out(self) {
            self.window.orderOut(None);
            self.window.close();
        }
    }

    define_class!(
        /// An `NSWindow` that refuses AppKit's frame-sanity clamp. With real
        /// screen-list maintenance this should never trigger, but the cost
        /// is nil and the failure mode it guards (a clamp dragging the pill
        /// to the primary) was expensive to diagnose twice.
        #[unsafe(super = NSWindow)]
        #[thread_kind = MainThreadOnly]
        #[name = "PengwmHudWindow"]
        struct HudWindow;

        // SAFETY: NSObjectProtocol imposes no runtime requirements.
        unsafe impl NSObjectProtocol for HudWindow {}

        impl HudWindow {
            // SAFETY: matches `constrainFrameRect:toScreen:` — the hook
            // AppKit calls to validate a window frame against a screen.
            #[unsafe(method(constrainFrameRect:toScreen:))]
            unsafe fn constrain_frame_rect(
                &self,
                frame_rect: NSRect,
                _screen: Option<&NSScreen>,
            ) -> NSRect {
                frame_rect
            }
        }
    );

    /// One panel per display id, created lazily on show, restyled in place
    /// across flashes, and closed + dropped on hide so no backing store lingers.
    pub struct HudPanels {
        panels: HashMap<u32, HudPanel>,
    }

    impl HudPanels {
        pub fn new() -> Self {
            Self {
                panels: HashMap::new(),
            }
        }

        pub fn is_empty(&self) -> bool {
            self.panels.is_empty()
        }

        /// Draw every card using already-captured screen geometry (main thread only).
        pub fn show(
            &mut self,
            cards: &[PillCard],
            screens: &[(u32, NSRect)],
            mtm: MainThreadMarker,
        ) {
            let live: HashSet<u32> = cards.iter().map(|c| c.display_id).collect();
            let stale: Vec<u32> = self
                .panels
                .keys()
                .copied()
                .filter(|id| !live.contains(id))
                .collect();
            for id in stale {
                if let Some(panel) = self.panels.remove(&id) {
                    panel.close_and_order_out();
                }
            }
            for card in cards {
                self.show_card(card, screens, mtm);
            }
        }

        /// Order out, close, and drop every pill window so WindowServer backing
        /// stores are released while idle. Idempotent.
        pub fn hide(&mut self) {
            if self.panels.is_empty() {
                return;
            }
            if MainThreadMarker::new().is_none() {
                log::debug!("hud hide skipped: not on the main thread");
                return;
            }
            for (_, panel) in self.panels.drain() {
                panel.close_and_order_out();
            }
        }

        fn show_card(&mut self, card: &PillCard, screens: &[(u32, NSRect)], mtm: MainThreadMarker) {
            let center = screens
                .iter()
                .find(|(id, _)| *id != 0 && *id == card.display_id)
                .map(|(_, frame)| {
                    (
                        frame.origin.x + frame.size.width / 2.0,
                        frame.origin.y + frame.size.height / 2.0,
                    )
                });
            let Some(center) = center else {
                if let Some(panel) = self.panels.remove(&card.display_id) {
                    panel.close_and_order_out();
                }
                return;
            };
            let Some(panel) = self.panels.get_mut(&card.display_id) else {
                let label = build_label(mtm, &card.label(), card.focused);
                let Some((window, label)) = build_panel(mtm, label, center) else {
                    log::warn!("hud panel creation failed for display {}", card.display_id);
                    return;
                };
                self.panels
                    .insert(card.display_id, HudPanel { window, label });
                return;
            };
            refit_panel(panel, &card.label(), card.focused, center);
            panel.window.orderFrontRegardless();
        }
    }

    impl Default for HudPanels {
        fn default() -> Self {
            Self::new()
        }
    }

    /// A monospaced, non-editable label. White on the focused monitor's
    /// pill, softened gray on the others — the accent is the color, not a
    /// size/weight difference that would retrigger layout between flashes.
    fn build_label(mtm: MainThreadMarker, text: &str, focused: bool) -> Retained<NSTextField> {
        let title = NSString::from_str(text);
        let label = NSTextField::labelWithString(&title, mtm);
        let font = NSFont::monospacedSystemFontOfSize_weight(FONT_SIZE, 0.0);
        label.setFont(Some(&font));
        let color = if focused {
            NSColor::whiteColor()
        } else {
            NSColor::colorWithWhite_alpha(0.65, 1.0)
        };
        label.setTextColor(Some(&color));
        label.sizeToFit();
        label
    }

    /// The pill's frame: `size` centered on the display whose usable-area
    /// center in AppKit space is `center` (bottom-left origin).
    fn pill_frame(width: f64, height: f64, center: (f64, f64)) -> NSRect {
        NSRect::new(
            NSPoint::new(center.0 - width / 2.0, center.1 - height / 2.0),
            NSSize::new(width, height),
        )
    }

    fn refit_panel(panel: &mut HudPanel, text: &str, focused: bool, center: (f64, f64)) {
        let label_text = NSString::from_str(text);
        panel.label.setStringValue(&label_text);
        // The focused accent lives in the label color, not the window —
        // refresh it, since the same panel may switch roles between flashes.
        let color = if focused {
            NSColor::whiteColor()
        } else {
            NSColor::colorWithWhite_alpha(0.65, 1.0)
        };
        panel.label.setTextColor(Some(&color));
        panel.label.sizeToFit();
        let text_size = panel.label.frame().size;
        let width = text_size.width + PADDING_X * 2.0;
        let height = text_size.height + PADDING_Y * 2.0;
        panel
            .label
            .setFrameOrigin(NSPoint::new(PADDING_X, PADDING_Y));
        // The window resizes its content view to fill on setFrame, so the
        // container view (and the rounded clipping) tracks the new capsule.
        // No display flag: the next run-loop pass draws it — pills flash,
        // they don't animate. Re-centered per size so a shorter text never
        // leaves the pill off-center.
        panel
            .window
            .setFrame_display(pill_frame(width, height, center), false);
    }

    /// Create the borderless window and rounded dark translucent backing view for one pill.
    fn build_panel(
        mtm: MainThreadMarker,
        label: Retained<NSTextField>,
        center: (f64, f64),
    ) -> Option<(Retained<HudWindow>, Retained<NSTextField>)> {
        let text_size = label.frame().size;
        let width = text_size.width + PADDING_X * 2.0;
        let height = text_size.height + PADDING_Y * 2.0;

        let container = NSView::new(mtm);
        container.setWantsLayer(true);
        let layer: Option<Retained<objc2::runtime::AnyObject>> =
            unsafe { msg_send![&container, layer] };
        if let Some(layer) = layer {
            let bg = NSColor::colorWithSRGBRed_green_blue_alpha(0.10, 0.10, 0.12, 0.90);
            unsafe {
                let cg_color: *const CGColor = msg_send![&*bg, CGColor];
                let _: () = msg_send![&layer, setBackgroundColor: cg_color];
                let _: () = msg_send![&layer, setCornerRadius: CORNER_RADIUS];
                let _: () = msg_send![&layer, setMasksToBounds: true];
            }
        }
        container.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(width, height),
        ));

        label.setFrameOrigin(NSPoint::new(PADDING_X, PADDING_Y));
        container.addSubview(&label);

        let frame = pill_frame(width, height, center);
        let window: Retained<HudWindow> = unsafe {
            let allocated = HudWindow::alloc(mtm);
            msg_send![allocated, initWithContentRect: frame, styleMask: NSWindowStyleMask::Borderless, backing: NSBackingStoreType::Buffered, defer: false]
        };
        // Retained<HudWindow> owns the sole +1 reference; prevent AppKit from
        // sending an extra -release when close() tears down the backing store.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setLevel(WINDOW_LEVEL);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary,
        );
        window.setIgnoresMouseEvents(true);
        window.setContentView(Some(&container));
        window.orderFrontRegardless();
        Some((window, label.clone()))
    }

    struct DrainState {
        slot: HudSlotRef,
        panels: HudPanels,
        applied: Option<Vec<PillCard>>,
        geometry: Vec<(u32, NSRect)>,
        expire_timer: Option<Retained<NSTimer>>,
    }

    thread_local! {
        static DRAIN: RefCell<Option<DrainState>> = const { RefCell::new(None) };
    }

    fn hide_and_clear(state: &mut DrainState) {
        if let Some(timer) = state.expire_timer.take() {
            timer.invalidate();
        }
        if state.applied.is_some() || !state.panels.is_empty() {
            state.applied = None;
            state.geometry.clear();
            state.panels.hide();
        }
    }

    fn drain_main_thread() {
        objc2::rc::autoreleasepool(|_| {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            DRAIN.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let Some(state) = borrow.as_mut() else {
                    return;
                };

                // Fast path when idle or expired: never touch NSScreen::screens().
                let now = Instant::now();
                let is_active = {
                    let mut slot = state.slot.lock().unwrap();
                    if slot.visible_cards(now).is_some() {
                        true
                    } else {
                        *slot = HudSlot::Hide;
                        false
                    }
                };
                if !is_active {
                    hide_and_clear(state);
                    return;
                }

                // Active and unexpired: read live AppKit screens once inside autoreleasepool.
                let geometry: Vec<(u32, NSRect)> = NSScreen::screens(mtm)
                    .iter()
                    .map(|screen| {
                        let description: *mut objc2::runtime::AnyObject =
                            unsafe { msg_send![&*screen, deviceDescription] };
                        let id: u32 = if description.is_null() {
                            0
                        } else {
                            let key = NSString::from_str("NSScreenNumber");
                            let number: Option<Retained<NSNumber>> =
                                unsafe { msg_send![description, objectForKey: &*key] };
                            number
                                .map(|n| unsafe { msg_send![&*n, unsignedIntValue] })
                                .unwrap_or(0)
                        };
                        (id, screen.frame())
                    })
                    .collect();

                let display_ids: Vec<u32> = geometry.iter().map(|(id, _)| *id).collect();
                // Prune unplugged displays permanently: a replug must wait for a new flash.
                let (latest, now) = {
                    let mut slot = state.slot.lock().unwrap();
                    slot.retain_displays(&display_ids);
                    let now = Instant::now();
                    if slot.visible_cards(now).is_none() {
                        *slot = HudSlot::Hide;
                    }
                    (slot.clone(), now)
                };

                match latest {
                    HudSlot::Show { cards, expires } if now < expires && !cards.is_empty() => {
                        if state.applied.as_deref() != Some(cards.as_slice())
                            || state.geometry != geometry
                        {
                            state.geometry = geometry;
                            state.applied = Some(cards.clone());
                            state.panels.show(&cards, &state.geometry, mtm);
                        }
                        if let Some(old) = state.expire_timer.take() {
                            old.invalidate();
                        }
                        let remaining_secs = expires.saturating_duration_since(now).as_secs_f64();
                        let block = RcBlock::new(|_timer: core::ptr::NonNull<NSTimer>| {
                            drain_main_thread();
                        });
                        let timer = unsafe {
                            let timer = NSTimer::timerWithTimeInterval_repeats_block(
                                remaining_secs,
                                false,
                                &block,
                            );
                            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                            timer
                        };
                        state.expire_timer = Some(timer);
                    }
                    _ => hide_and_clear(state),
                }
            });
        });
    }

    /// Initialize main-thread HUD draining and observe display parameter changes.
    pub fn start_main_thread_drain(slot: HudSlotRef) {
        let Some(_) = MainThreadMarker::new() else {
            log::warn!("hud drain not started: not on the main thread");
            return;
        };

        let observer = unsafe {
            let block = RcBlock::new(|_note: core::ptr::NonNull<NSNotification>| {
                notify_main_thread();
            });
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
                None,
                &block,
            )
        };
        // Lives for the entire process alongside NSApplication / NSStatusItem.
        std::mem::forget(observer);

        DRAIN.with(|cell| {
            *cell.borrow_mut() = Some(DrainState {
                slot,
                panels: HudPanels::new(),
                applied: None,
                geometry: Vec::new(),
                expire_timer: None,
            });
        });

        drain_main_thread();
    }
}

#[cfg(target_os = "macos")]
pub use imp::{notify_main_thread, start_main_thread_drain};
