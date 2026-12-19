//! CPU-drawn and layer-composited dropdown view, text styling, IOSurface row
//! strip pool, and direct-draw fallback hover indicator.

use std::cell::{Cell, OnceCell, RefCell};

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSEvent, NSFont, NSFontAttributeName, NSFontWeightMedium,
    NSForegroundColorAttributeName, NSGraphicsContext, NSLineBreakMode, NSMutableParagraphStyle,
    NSParagraphStyleAttributeName, NSStringDrawing, NSTextAlignment, NSView,
};
use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize, NSString};

use super::dismiss::DismissCause;
use super::layer::{without_implicit_animations, CaLayer};
use super::surface::IoSurface;
use super::{appkit_rect, dismiss_on_main, DropdownTarget};
use crate::macos::{menubar_layout as layout, overlay};

const COUNT_RESERVED_WIDTH: f64 = 28.0;
const CHECKMARK_RESERVED_WIDTH: f64 = 14.0;
const LOCKED_RESERVED_WIDTH: f64 = 44.0;
const INLINE_SLOT_GAP: f64 = 4.0;
const SUBITEM_INDENT: f64 = 12.0;
const SEPARATOR_EXTRA_INSET: f64 = 6.0;
const HOVER_CORNER_RADIUS: f64 = 6.0;
const DROPDOWN_CAPSULE_ALPHA: f64 = 0.94;

pub(super) struct ViewIvars {
    artwork: DropdownArtwork,
    scroll: Cell<f64>,
    scrolling: RefCell<Option<ScrollArtwork>>,
    highlight: OnceCell<Retained<DropdownIndicator>>,
    target: Retained<DropdownTarget>,
}

impl ViewIvars {
    // Keep raw trackpad deltas in scroll. Only the displayed position is
    // pixel-aligned, and the direct-draw fallback uses the raw value.
    fn displayed_scroll(&self) -> f64 {
        let raw = self.scroll.get();
        self.scrolling.borrow().as_ref().map_or(raw, |tiles| {
            self.artwork.layout.displayed_scroll(raw, tiles.scale)
        })
    }
}

struct DropdownArtwork {
    layout: layout::DropdownLayout,
    styles: DrawTextStyles,
}

/// Layer-composited scrolling surface: a clipped viewport layer holding a small
/// pool of fixed-size IOSurface-backed row strips, plus hover and thumb layers.
/// Scrolling moves the viewport's bounds and repaints at most the strips that
/// entered the viewport, so memory is bounded by the viewport, not the list.
struct ScrollArtwork {
    viewport: CaLayer,
    hover: CaLayer,
    thumb: CaLayer,
    tiles: RefCell<Vec<TileLayer>>,
    scale: f64,
}

struct TileLayer {
    layer: CaLayer,
    surface: IoSurface,
    index: Option<usize>,
}

struct DrawTextStyles {
    action: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    workspace_active: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    checkmark: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    count: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    subitem: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
    info: Retained<NSDictionary<NSAttributedStringKey, AnyObject>>,
}

impl DrawTextStyles {
    fn new() -> Self {
        let regular_13 = NSFont::systemFontOfSize(13.0);
        // SAFETY: `NSFontWeightMedium` is an AppKit extern constant initialized with AppKit.
        let medium_13 = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium });
        let regular_12 = NSFont::systemFontOfSize(12.0);

        let white = NSColor::whiteColor();
        let muted_count = NSColor::colorWithWhite_alpha(1.0, 0.45);
        let muted_subitem = NSColor::colorWithWhite_alpha(1.0, 0.58);
        let muted_info = NSColor::colorWithWhite_alpha(1.0, 0.55);

        Self {
            action: build_text_attrs(&regular_13, &white, NSTextAlignment::Left),
            workspace_active: build_text_attrs(&medium_13, &white, NSTextAlignment::Left),
            checkmark: build_text_attrs(&medium_13, &white, NSTextAlignment::Right),
            count: build_text_attrs(&regular_12, &muted_count, NSTextAlignment::Right),
            subitem: build_text_attrs(&regular_12, &muted_subitem, NSTextAlignment::Left),
            info: build_text_attrs(&regular_12, &muted_info, NSTextAlignment::Left),
        }
    }
}

fn build_text_attrs(
    font: &NSFont,
    color: &NSColor,
    alignment: NSTextAlignment,
) -> Retained<NSDictionary<NSAttributedStringKey, AnyObject>> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    paragraph.setAlignment(alignment);

    // SAFETY: `NSAttributedStringKey` keys match `NSFont`, `NSColor`, and `NSParagraphStyle` values.
    unsafe {
        let keys = [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ];
        let objects: [&AnyObject; 3] = [
            &*((font as *const NSFont).cast::<AnyObject>()),
            &*((color as *const NSColor).cast::<AnyObject>()),
            &*((&*paragraph as *const NSMutableParagraphStyle).cast::<AnyObject>()),
        ];
        NSDictionary::from_slices(&keys, &objects)
    }
}

/// Draws a single line vertically centered in `[row_y, row_y + row_height)`.
unsafe fn draw_single_line(
    text: &str,
    x: f64,
    width: f64,
    row_y: f64,
    row_height: f64,
    attrs: &NSDictionary<NSAttributedStringKey, AnyObject>,
) {
    if width <= 0.0 || text.is_empty() {
        return;
    }
    let ns_text = NSString::from_str(text);
    let measured = ns_text.sizeWithAttributes(Some(attrs));
    let line_height = measured.height.max(1.0).min(row_height);
    let draw_y = row_y + (row_height - line_height) * 0.5;
    ns_text.drawInRect_withAttributes(
        NSRect::new(NSPoint::new(x, draw_y), NSSize::new(width, line_height)),
        Some(attrs),
    );
}

/// Draws one right-aligned inline slot and advances `right_cursor` leftward past it.
unsafe fn draw_right_slot(
    text: &str,
    reserved_width: f64,
    right_cursor: &mut f64,
    row_y: f64,
    row_height: f64,
    attrs: &NSDictionary<NSAttributedStringKey, AnyObject>,
) {
    let slot_x = (*right_cursor - reserved_width).max(layout::ITEM_PADDING_X);
    let slot_w = (*right_cursor - slot_x).max(0.0);
    draw_single_line(text, slot_x, slot_w, row_y, row_height, attrs);
    *right_cursor = (slot_x - INLINE_SLOT_GAP).max(layout::ITEM_PADDING_X);
}

impl DropdownArtwork {
    // SAFETY: requires a current flipped AppKit graphics context.
    unsafe fn draw_rows(&self, top: f64, height: f64) {
        let styles = &self.styles;
        let row_right = self.layout.row_right_edge();
        let text_right = (row_right - (layout::ITEM_PADDING_X - layout::PADDING_X)).max(0.0);

        let rows = &self.layout.rows;
        let first = rows.partition_point(|row| row.top + row.height <= top);
        for row in &rows[first..] {
            let y = row.top - top;
            if y >= height {
                break;
            }

            match row.kind {
                layout::RowKind::Separator => {
                    let sep_x = layout::PADDING_X + SEPARATOR_EXTRA_INSET;
                    let sep_w = (row_right - SEPARATOR_EXTRA_INSET - sep_x).max(0.0);
                    let sep_y = y + (row.height - 1.0) * 0.5;
                    NSColor::colorWithWhite_alpha(1.0, 0.12).setFill();
                    NSBezierPath::fillRect(NSRect::new(
                        NSPoint::new(sep_x, sep_y),
                        NSSize::new(sep_w, 1.0),
                    ));
                }
                layout::RowKind::Workspace { ws_idx } => {
                    let Some(ws) = self.layout.workspace_row(ws_idx) else {
                        continue;
                    };
                    let label_attrs = if ws.active {
                        &styles.workspace_active
                    } else {
                        &styles.action
                    };
                    let mut right_cursor = text_right;
                    if let Some(n) = ws.count {
                        let mut count_buf = [0u8; 20];
                        let count_str = layout::format_count(n, &mut count_buf);
                        draw_right_slot(
                            count_str,
                            COUNT_RESERVED_WIDTH,
                            &mut right_cursor,
                            y,
                            row.height,
                            &styles.count,
                        );
                    }
                    if ws.active {
                        draw_right_slot(
                            "\u{2713}",
                            CHECKMARK_RESERVED_WIDTH,
                            &mut right_cursor,
                            y,
                            row.height,
                            &styles.checkmark,
                        );
                    }
                    if ws.locked {
                        draw_right_slot(
                            layout::LOCKED_LABEL,
                            LOCKED_RESERVED_WIDTH,
                            &mut right_cursor,
                            y,
                            row.height,
                            &styles.count,
                        );
                    }
                    let label_w = (right_cursor - layout::ITEM_PADDING_X).max(0.0);
                    draw_single_line(
                        ws.label,
                        layout::ITEM_PADDING_X,
                        label_w,
                        y,
                        row.height,
                        label_attrs,
                    );
                }
                layout::RowKind::Action(_) => {
                    let label = self.layout.row_label(row.kind).unwrap_or("");
                    let label_w = (text_right - layout::ITEM_PADDING_X).max(0.0);
                    draw_single_line(
                        label,
                        layout::ITEM_PADDING_X,
                        label_w,
                        y,
                        row.height,
                        &styles.action,
                    );
                }
                layout::RowKind::SubItem { .. } | layout::RowKind::EmptySubItem => {
                    let label = self.layout.row_label(row.kind).unwrap_or("");
                    let x = layout::ITEM_PADDING_X + SUBITEM_INDENT;
                    let label_w = (text_right - x).max(0.0);
                    draw_single_line(label, x, label_w, y, row.height, &styles.subitem);
                }
                layout::RowKind::Info(_) => {
                    let label = self.layout.row_label(row.kind).unwrap_or("");
                    let label_w = (text_right - layout::ITEM_PADDING_X).max(0.0);
                    draw_single_line(
                        label,
                        layout::ITEM_PADDING_X,
                        label_w,
                        y,
                        row.height,
                        &styles.info,
                    );
                }
            }
        }
    }
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    #[name = "PengwmDropdownView"]
    pub(super) struct DropdownView;

    unsafe impl NSObjectProtocol for DropdownView {}

    impl DropdownView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        // Layer-composited dropdowns style the capsule through layer
        // properties, so AppKit allocates no window-sized backing store for it.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            self.ivars()
                .scrolling
                .try_borrow()
                .is_ok_and(|scrolling| scrolling.is_some())
        }

        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            if let Some(layer) = CaLayer::from_view(self) {
                layer.style_capsule();
            }
        }

        #[unsafe(method(drawRect:))]
        unsafe fn draw_rect(&self, _dirty_rect: NSRect) {
            autoreleasepool(|_| {
                let bounds = self.bounds();
                let capsule =
                    overlay::fill_capsule(bounds, DROPDOWN_CAPSULE_ALPHA, layout::CORNER_RADIUS);

                NSGraphicsContext::saveGraphicsState_class();
                capsule.addClip();

                let iv = self.ivars();
                if iv.scrolling.borrow().is_none() {
                    let scroll = iv.displayed_scroll();
                    iv.artwork.draw_rows(scroll, bounds.size.height);
                    if let Some(thumb) = iv.artwork.layout.scroll_thumb_rect(scroll) {
                        draw_indicator(appkit_rect(thumb), 0.28, layout::SCROLL_TRACK_WIDTH / 2.0);
                    }
                }

                NSGraphicsContext::restoreGraphicsState_class();
                overlay::stroke_capsule_border(bounds, layout::CORNER_RADIUS);
            });
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.update_hover_from_event(event);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.update_hover_from_event(event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.update_highlight(None);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let iv = self.ivars();
            let Some(idx) = iv
                .artwork
                .layout
                .hit_test(point.x, point.y, iv.displayed_scroll())
            else {
                return;
            };
            let Some(action) = iv.artwork.layout.rows[idx].kind.action() else {
                return;
            };
            // Keep `self` alive across synchronous panel close and `target` alive for the action.
            let _keep_view = self.retain();
            let target = iv.target.clone();
            dismiss_on_main(DismissCause::DropdownClick, None);
            target.execute_action(action);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let iv = self.ivars();
            if !iv.artwork.layout.is_scrollable() {
                return;
            }
            let raw_delta = event.scrollingDeltaY();
            let delta = if event.hasPreciseScrollingDeltas() {
                raw_delta
            } else {
                raw_delta * 10.0
            };
            self.set_scroll(iv.scroll.get() - delta);
            self.update_hover_from_event(event);
        }
    }
);

impl DropdownView {
    pub(super) fn new(
        mtm: MainThreadMarker,
        view_rect: NSRect,
        dropdown_layout: layout::DropdownLayout,
        target: Retained<DropdownTarget>,
    ) -> Retained<Self> {
        let artwork = DropdownArtwork {
            layout: dropdown_layout,
            styles: DrawTextStyles::new(),
        };
        let allocated = Self::alloc(mtm).set_ivars(ViewIvars {
            artwork,
            scroll: Cell::new(0.0),
            scrolling: RefCell::new(None),
            highlight: OnceCell::new(),
            target,
        });
        unsafe { msg_send![super(allocated), initWithFrame: view_rect] }
    }

    pub(super) fn install_scroll_artwork(&self, scale: f64) {
        let iv = self.ivars();
        let layout = &iv.artwork.layout;
        // AppKit flips the root for this top-down view. Keep the viewport
        // unflipped so layers and hit-testing share the same coordinates.
        self.setWantsLayer(true);
        let root = CaLayer::from_view(self).filter(CaLayer::is_flipped);
        let Some(root) = root else {
            self.setWantsLayer(false);
            return;
        };
        let viewport_frame = NSRect::new(
            NSPoint::ZERO,
            NSSize::new(layout.row_right_edge(), layout.viewport_height),
        );
        let artwork = ScrollArtwork {
            viewport: CaLayer::row_viewport(viewport_frame),
            hover: CaLayer::indicator(0.12, HOVER_CORNER_RADIUS),
            thumb: CaLayer::indicator(0.28, layout::SCROLL_TRACK_WIDTH / 2.0),
            tiles: RefCell::new(Vec::with_capacity(layout.max_resident_tiles())),
            scale,
        };
        without_implicit_animations(|| {
            root.style_capsule();
            root.add_sublayer(&artwork.viewport);
            root.add_sublayer(&artwork.hover);
            root.add_sublayer(&artwork.thumb);
        });
        if artwork.position(&iv.artwork, 0.0).is_some() {
            iv.scrolling.replace(Some(artwork));
        } else {
            self.teardown_scroll_layer(Some(&root));
        }
    }

    fn teardown_scroll_layer(&self, root: Option<&CaLayer>) {
        let owned;
        let layer = match root {
            Some(layer) => Some(layer),
            None => {
                owned = CaLayer::from_view(self);
                owned.as_ref()
            }
        };
        if let Some(root) = layer {
            without_implicit_animations(|| {
                root.remove_sublayers();
                root.reset_capsule();
            });
        }
        self.setWantsLayer(false);
    }

    fn set_scroll(&self, proposed: f64) {
        let iv = self.ivars();
        let next = iv.artwork.layout.clamp_scroll(proposed);
        if iv.scroll.replace(next) == next {
            return;
        }
        let displayed = iv.displayed_scroll();
        let positioned = iv
            .scrolling
            .borrow()
            .as_ref()
            .is_some_and(|scrolling| scrolling.position(&iv.artwork, displayed).is_some());
        if !positioned {
            // Surface allocation failed: fall back to repainting the panel directly.
            if iv.scrolling.take().is_some() {
                self.teardown_scroll_layer(None);
            }
            self.setNeedsDisplay(true);
        }
    }

    fn update_hover_from_event(&self, event: &NSEvent) {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let iv = self.ivars();
        let scroll = iv.displayed_scroll();
        let layout = &iv.artwork.layout;
        let highlight = layout
            .hit_test(point.x, point.y, scroll)
            .and_then(|index| layout.hover_highlight_rect(index, scroll));
        self.update_highlight(highlight.map(appkit_rect));
    }

    fn update_highlight(&self, frame: Option<NSRect>) {
        let iv = self.ivars();
        if let Some(scrolling) = iv.scrolling.borrow().as_ref() {
            scrolling.set_hover(frame);
            return;
        }
        let highlight = &iv.highlight;
        if let Some(view) = highlight.get() {
            view.update(frame);
        } else if let Some(frame) = frame {
            // Create the row-sized backing only when it has something to show.
            let view = highlight
                .get_or_init(|| DropdownIndicator::new(self.mtm(), 0.12, HOVER_CORNER_RADIUS));
            view.update(Some(frame));
            self.addSubview(view);
        }
    }
}

impl ScrollArtwork {
    fn position(&self, artwork: &DropdownArtwork, scroll: f64) -> Option<()> {
        let layout = &artwork.layout;

        let visible = layout.scroll_tiles(scroll);
        let mut tiles = self.tiles.borrow_mut();
        without_implicit_animations(|| {
            for tile in tiles.iter_mut() {
                if tile.index.is_some_and(|index| !visible.contains(&index)) {
                    tile.layer.set_contents(None);
                    tile.index = None;
                    tile.layer.set_hidden(true);
                }
            }
            for index in visible {
                if tiles.iter().any(|tile| tile.index == Some(index)) {
                    continue;
                }
                // Keep the layer pool bounded by the visible range.
                let slot = match tiles.iter().position(|tile| tile.index.is_none()) {
                    Some(slot) => slot,
                    None => {
                        let tile = TileLayer::new(layout, self.scale)?;
                        self.viewport.add_sublayer(&tile.layer);
                        tiles.push(tile);
                        tiles.len() - 1
                    }
                };
                let tile = &mut tiles[slot];
                tile.paint(artwork, index, self.scale)?;
                tile.layer
                    .set_origin(0.0, index as f64 * layout::ROW_TILE_HEIGHT);
                tile.layer.set_hidden(false);
                tile.index = Some(index);
            }
            let width = layout.row_right_edge();
            self.viewport.set_bounds(NSRect::new(
                NSPoint::new(0.0, scroll),
                NSSize::new(width, layout.viewport_height),
            ));
            self.thumb
                .place_indicator(layout.scroll_thumb_rect(scroll).map(appkit_rect));
            Some(())
        })
    }

    fn set_hover(&self, frame: Option<NSRect>) {
        without_implicit_animations(|| {
            self.hover.place_indicator(frame);
        });
    }
}

impl TileLayer {
    fn new(layout: &layout::DropdownLayout, scale: f64) -> Option<Self> {
        let width = layout.row_right_edge();
        let surface = IoSurface::new(
            (width * scale).ceil() as usize,
            (layout::ROW_TILE_HEIGHT * scale).ceil() as usize,
        )?;
        let layer = CaLayer::new();
        layer.set_scale(scale);
        layer.set_frame(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(width, layout::ROW_TILE_HEIGHT),
        ));
        layer.set_hidden(true);
        Some(Self {
            layer,
            surface,
            index: None,
        })
    }

    fn paint(&mut self, artwork: &DropdownArtwork, index: usize, scale: f64) -> Option<()> {
        let top = index as f64 * layout::ROW_TILE_HEIGHT;
        let painted = self.surface.paint(scale, || {
            // SAFETY: invoked with the strip's graphics context current.
            autoreleasepool(|_| unsafe { artwork.draw_rows(top, layout::ROW_TILE_HEIGHT) });
        });
        painted.then(|| {
            self.layer.set_contents(Some(self.surface.as_object()));
        })
    }
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = (f64, f64)]
    #[name = "PengwmDropdownIndicator"]
    struct DropdownIndicator;

    unsafe impl NSObjectProtocol for DropdownIndicator {}

    impl DropdownIndicator {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let &(alpha, radius) = self.ivars();
            draw_indicator(self.bounds(), alpha, radius);
        }
    }
);

fn draw_indicator(rect: NSRect, alpha: f64, radius: f64) {
    NSColor::colorWithWhite_alpha(1.0, alpha).setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, radius, radius).fill();
}

impl DropdownIndicator {
    fn new(mtm: MainThreadMarker, alpha: f64, radius: f64) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars((alpha, radius));
        let view: Retained<Self> =
            unsafe { msg_send![super(allocated), initWithFrame: NSRect::ZERO] };
        // Move a row-sized backing on hover. Repainting the dropdown's buffered
        // panel on every transition accumulates graphics surfaces on macOS 27.
        view.setWantsLayer(true);
        view.setHidden(true);
        view
    }

    fn update(&self, frame: Option<NSRect>) {
        if let Some(frame) = frame {
            if frame != self.frame() {
                self.setFrame(frame);
            }
            if self.isHidden() {
                self.setHidden(false);
            }
        } else if !self.isHidden() {
            self.setHidden(true);
        }
    }
}
