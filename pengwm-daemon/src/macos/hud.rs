//! Transient workspace pill renderer (Spec 0002).
//! Display identity is matched against live AppKit geometry on the main thread.
//!
//! Updates arrive into a shared `HudSlot`; `notify_main_thread()` coalesces
//! wakeups onto the main dispatch queue, and a single one-shot `NSTimer` hides
//! an active pill when its deadline arrives (0 Hz while idle).

use std::sync::{Arc, Mutex};
use std::time::Instant;

use pengwm_core::command::PillCard;

#[derive(Clone)]
pub enum HudSlot {
    Hide,
    Show {
        cards: Vec<PillCard>,
        expires: Instant,
    },
}

impl HudSlot {
    /// The latest deadline alone determines visibility; there are no stale timers.
    pub fn visible_cards(&self, now: Instant) -> Option<&[PillCard]> {
        match self {
            Self::Show { cards, expires } if now < *expires && !cards.is_empty() => Some(cards),
            _ => None,
        }
    }

    pub fn retain_displays(&mut self, display_ids: &[u32]) {
        if let Self::Show { cards, .. } = self {
            cards.retain(|card| display_ids.contains(&card.display_id));
        }
    }
}

pub type HudSlotRef = Arc<Mutex<HudSlot>>;

#[cfg(not(target_os = "macos"))]
pub fn notify_main_thread() {}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplicationDidChangeScreenParametersNotification, NSBackingStoreType, NSBezierPath,
        NSColor, NSFont, NSScreen, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
        NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSNotification, NSNotificationCenter, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes,
        NSSize, NSString, NSTimer,
    };
    use pengwm_core::command::PillCard;

    use super::{HudSlot, HudSlotRef};
    use crate::macos::{cf, ns_workspace};

    /// Fixed pill geometry (points). Monospaced, CPU-drawn dark translucent capsule, centered.
    const PADDING_X: f64 = 14.0;
    const PADDING_Y: f64 = 7.0;
    const CORNER_RADIUS: f64 = 9.0;
    const FONT_SIZE: f64 = 12.0;
    /// Dead-center: the pill fully covers a mid-screen strip momentarily —
    /// that's the point ("where did things land"), and it's click-through.
    const WINDOW_LEVEL: isize = 3;
    /// Clamp the one-shot expiry timer interval so early macOS timer wakeups
    /// never cause a tight reschedule spin right around `expires`.
    const MIN_TIMER_INTERVAL_SECS: f64 = 0.005;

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
            cf::dispatch_main_async(drain_trampoline);
        }
    }

    struct HudPanel {
        window: Retained<HudWindow>,
        pill_view: Retained<HudPillView>,
        label: Retained<NSTextField>,
    }

    impl HudPanel {
        fn close_and_order_out(self) {
            self.window.orderOut(None);
            self.window.close();
        }
    }

    define_class!(
        /// Plain, non-layer-backed `NSView` that CPU-draws the pill's dark
        /// translucent capsule and subtle hairline border via `NSBezierPath`,
        /// avoiding `NSVisualEffectView` / `setWantsLayer(true)` so flashing a
        /// pill never loads `AGXMetalG16X` or SwiftUI/CoreUI vibrancy state.
        #[unsafe(super = NSView)]
        #[thread_kind = MainThreadOnly]
        #[name = "PengwmHudPillView"]
        struct HudPillView;

        // SAFETY: NSObjectProtocol imposes no runtime requirements.
        unsafe impl NSObjectProtocol for HudPillView {}

        impl HudPillView {
            // SAFETY: matches `drawRect:` — AppKit calls this on the main thread
            // whenever the view needs repainting.
            #[unsafe(method(drawRect:))]
            unsafe fn draw_rect(&self, _dirty_rect: NSRect) {
                let bounds = self.bounds();
                let fill = NSColor::colorWithSRGBRed_green_blue_alpha(
                    28.0 / 255.0,
                    28.0 / 255.0,
                    30.0 / 255.0,
                    0.88,
                );
                fill.setFill();
                let capsule = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    bounds,
                    CORNER_RADIUS,
                    CORNER_RADIUS,
                );
                capsule.fill();

                if bounds.size.width > 1.0 && bounds.size.height > 1.0 {
                    let stroke_rect = NSRect::new(
                        NSPoint::new(bounds.origin.x + 0.5, bounds.origin.y + 0.5),
                        NSSize::new(bounds.size.width - 1.0, bounds.size.height - 1.0),
                    );
                    let border_radius = (CORNER_RADIUS - 0.5).max(0.0);
                    let border = NSColor::colorWithWhite_alpha(1.0, 0.14);
                    border.setStroke();
                    let outline = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        stroke_rect,
                        border_radius,
                        border_radius,
                    );
                    outline.setLineWidth(1.0);
                    outline.stroke();
                }
            }
        }
    );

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

        /// Order out, close, and clear every pill window so WindowServer
        /// backing stores are released while idle. Idempotent.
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
            self.panels.clear();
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
                let (window, pill_view, label) = build_panel(mtm, label, center);
                self.panels.insert(
                    card.display_id,
                    HudPanel {
                        window,
                        pill_view,
                        label,
                    },
                );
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
        // Resize first so `HudPillView`'s bounds reflect the new dimensions,
        // then mark the full new bounds dirty and display so `drawRect:`
        // repaints the entire capsule and hairline border without stale corners.
        // Re-centered per size so shorter/longer text never leaves the pill off-center.
        panel
            .window
            .setFrame_display(pill_frame(width, height, center), false);
        panel.pill_view.setNeedsDisplay(true);
        panel.window.displayIfNeeded();
    }

    /// Create the borderless window and plain CPU-drawn `HudPillView` backing for one pill.
    fn build_panel(
        mtm: MainThreadMarker,
        label: Retained<NSTextField>,
        center: (f64, f64),
    ) -> (
        Retained<HudWindow>,
        Retained<HudPillView>,
        Retained<NSTextField>,
    ) {
        let text_size = label.frame().size;
        let width = text_size.width + PADDING_X * 2.0;
        let height = text_size.height + PADDING_Y * 2.0;

        let pill_view: Retained<HudPillView> = unsafe {
            let allocated = HudPillView::alloc(mtm);
            msg_send![
                allocated,
                initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height))
            ]
        };

        label.setFrameOrigin(NSPoint::new(PADDING_X, PADDING_Y));
        pill_view.addSubview(&label);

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
        window.setContentView(Some(&pill_view));
        window.orderFrontRegardless();
        (window, pill_view, label)
    }

    pub(super) struct DrainState {
        pub(super) slot: HudSlotRef,
        pub(super) panels: HudPanels,
        pub(super) applied: Option<Vec<PillCard>>,
        pub(super) geometry: Vec<(u32, NSRect)>,
        pub(super) expire_timer: Option<Retained<NSTimer>>,
        pub(super) screen_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    }

    impl Drop for DrainState {
        fn drop(&mut self) {
            objc2::rc::autoreleasepool(|_| {
                if let Some(observer) = self.screen_observer.take() {
                    unsafe {
                        NSNotificationCenter::defaultCenter().removeObserver(observer.as_ref());
                    }
                }
                hide_and_clear(self);
            });
        }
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
                let geometry: Vec<(u32, NSRect)> = ns_workspace::screen_geometries_on_main(mtm)
                    .into_iter()
                    .map(|screen| (screen.display_id, screen.frame))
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
                        let remaining_secs = expires
                            .saturating_duration_since(now)
                            .as_secs_f64()
                            .max(MIN_TIMER_INTERVAL_SECS);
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

        // Drop any prior DrainState before registering a new observer so
        // double-init never leaks or double-subscribes.
        stop_main_thread_drain();

        let observer = objc2::rc::autoreleasepool(|_| unsafe {
            let block = RcBlock::new(|_note: core::ptr::NonNull<NSNotification>| {
                notify_main_thread();
            });
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
                None,
                &block,
            )
        });

        DRAIN.with(|cell| {
            *cell.borrow_mut() = Some(DrainState {
                slot,
                panels: HudPanels::new(),
                applied: None,
                geometry: Vec::new(),
                expire_timer: None,
                screen_observer: Some(observer),
            });
        });

        drain_main_thread();
    }

    /// Tear down main-thread HUD draining, unregistering its notification
    /// observer, invalidating any expiry timer, and hiding panels.
    pub fn stop_main_thread_drain() {
        let old = DRAIN.with(|cell| cell.borrow_mut().take());
        drop(old);
    }
}

#[cfg(target_os = "macos")]
pub use imp::{notify_main_thread, start_main_thread_drain, stop_main_thread_drain};

#[cfg(test)]
#[path = "tests/hud.rs"]
mod tests;
