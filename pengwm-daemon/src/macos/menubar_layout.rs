//! Pure, platform-independent layout, row-building, scrolling, hit-testing,
//! and display-clamping logic for ADR-0015's CPU-drawn Menubar dropdown.

use std::sync::Arc;

use pengwm_core::command::BarState;

/// Fixed width of the dropdown panel in points.
pub const PANEL_WIDTH: f64 = 248.0;
/// Corner radius of the outer capsule and hover highlight pill in points.
pub const CORNER_RADIUS: f64 = 10.0;
/// Horizontal outer padding inside the panel capsule in points.
pub const PADDING_X: f64 = 6.0;
/// Vertical outer padding at the top and bottom of the panel content in points.
pub const PADDING_Y: f64 = 6.0;
/// Horizontal text inset within each row in points.
pub const ITEM_PADDING_X: f64 = 10.0;
/// Standard height of primary action, workspace, and info rows in points.
pub const ROW_HEIGHT: f64 = 24.0;
/// Height of indented window sub-rows in points.
pub const SUBROW_HEIGHT: f64 = 20.0;
/// Height of horizontal divider rows in points.
pub const SEPARATOR_HEIGHT: f64 = 9.0;
/// Vertical gap between the status bar button and the dropdown top edge in points.
pub const MENU_GAP_Y: f64 = 4.0;
/// Minimum margin between the dropdown panel and any display edge in points.
pub const SCREEN_EDGE_MARGIN: f64 = 6.0;
/// Maximum fraction of usable display height the dropdown viewport may occupy.
pub const MAX_HEIGHT_RATIO: f64 = 0.70;
/// Bound the number of full-resolution strips even on very tall displays.
pub const MAX_VIEWPORT_HEIGHT: f64 = 400.0;
/// Width of the CPU-drawn scroll thumb track in points.
pub const SCROLL_TRACK_WIDTH: f64 = 4.0;
/// Inset from the panel's right edge to the scroll thumb track in points.
pub const SCROLL_TRACK_MARGIN: f64 = 3.0;
/// Minimum height of the scroll thumb in points so it remains visible on long lists.
pub const SCROLL_THUMB_MIN_HEIGHT: f64 = 24.0;
/// Height of one strip of cached menu rows in points. Small strips keep the
/// maximum allocation within two strips of the viewport height.
pub const ROW_TILE_HEIGHT: f64 = 128.0;

/// Axis-aligned 2D rectangle used for pure layout and coordinate-conversion math.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect2D {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect2D {
    /// Constructs a `Rect2D` from origin and size.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` when `(x, y)` lies within the half-open rectangle
    /// `[self.x, self.x + self.width) × [self.y, self.y + self.height)`.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

/// Action triggered when a clickable dropdown row is activated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropdownAction {
    OpenAccessibility,
    RunUpdateNow,
    SkipUpdate,
    SwitchWorkspace(u32),
    Quit,
}

/// Static action row kind with compile-time label and action mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticAction {
    OpenAccessibility,
    RunUpdateNow,
    SkipUpdate,
    Quit,
}

impl StaticAction {
    /// Returns the static display label for this action row.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenAccessibility => "PengWM needs Accessibility \u{26A0}",
            Self::RunUpdateNow => "Update now\u{2026}",
            Self::SkipUpdate => "Skip this version",
            Self::Quit => "Quit PengWM",
        }
    }

    /// Returns the [`DropdownAction`] invoked when this row is clicked.
    pub const fn action(self) -> DropdownAction {
        match self {
            Self::OpenAccessibility => DropdownAction::OpenAccessibility,
            Self::RunUpdateNow => DropdownAction::RunUpdateNow,
            Self::SkipUpdate => DropdownAction::SkipUpdate,
            Self::Quit => DropdownAction::Quit,
        }
    }
}

/// Static or single-header info row tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoKind {
    WaitingForAccessibility,
    UpdateAvailable,
    Starting,
    NoWorkspaces,
}

/// Visual and interactive kind of a single row in the menubar dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Action(StaticAction),
    Workspace { ws_idx: u32 },
    SubItem { ws_idx: u32, win_idx: u32 },
    EmptySubItem,
    Info(InfoKind),
    Separator,
}

impl RowKind {
    /// Returns the action invoked by clicking this row, or `None` for non-clickable rows.
    pub fn action(&self) -> Option<DropdownAction> {
        match self {
            Self::Action(kind) => Some(kind.action()),
            Self::Workspace { ws_idx } => {
                ws_idx.checked_add(1).map(DropdownAction::SwitchWorkspace)
            }
            Self::SubItem { .. } | Self::EmptySubItem | Self::Info(_) | Self::Separator => None,
        }
    }

    /// Returns the vertical height in points reserved for this row kind.
    pub const fn height(&self) -> f64 {
        match self {
            Self::Action(_) | Self::Workspace { .. } | Self::Info(_) => ROW_HEIGHT,
            Self::SubItem { .. } | Self::EmptySubItem => SUBROW_HEIGHT,
            Self::Separator => SEPARATOR_HEIGHT,
        }
    }
}

/// Positioned row entry inside the dropdown's top-down content coordinate space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowLayout {
    pub kind: RowKind,
    pub top: f64,
    pub height: f64,
}

/// Borrowed workspace row metadata resolved from the retained [`BarState`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceRow<'a> {
    pub label: &'a str,
    pub active: bool,
    pub count: Option<usize>,
    pub id: u32,
}

/// Computed dropdown dimensions, row positions, scroll bounds, and optional frozen snapshot.
#[derive(Debug, Clone)]
pub struct DropdownLayout {
    pub rows: Vec<RowLayout>,
    pub width: f64,
    pub content_height: f64,
    pub viewport_height: f64,
    pub max_scroll: f64,
    snapshot: Option<Arc<BarState>>,
    update_label: Option<String>,
}

impl DropdownLayout {
    /// Returns the retained [`BarState`] snapshot, present only when populated workspace
    /// rows reference it.
    #[cfg(test)]
    pub fn snapshot(&self) -> Option<&Arc<BarState>> {
        self.snapshot.as_ref()
    }

    /// Borrows the display label for any text-bearing row kind without allocating.
    pub fn row_label(&self, kind: RowKind) -> Option<&str> {
        match kind {
            RowKind::Action(action) => Some(action.label()),
            RowKind::Workspace { ws_idx } => self
                .snapshot
                .as_deref()
                .and_then(|s| s.workspaces.get(ws_idx as usize))
                .map(|ws| ws.name.as_str()),
            RowKind::SubItem { ws_idx, win_idx } => self
                .snapshot
                .as_deref()
                .and_then(|s| s.workspaces.get(ws_idx as usize))
                .and_then(|ws| ws.windows.get(win_idx as usize))
                .map(AsRef::as_ref),
            RowKind::EmptySubItem => Some("(empty)"),
            RowKind::Info(InfoKind::WaitingForAccessibility) => {
                Some("Waiting for Accessibility\u{2026}")
            }
            RowKind::Info(InfoKind::UpdateAvailable) => self.update_label.as_deref(),
            RowKind::Info(InfoKind::Starting) => Some("Starting PengWM\u{2026}"),
            RowKind::Info(InfoKind::NoWorkspaces) => Some("No workspaces"),
            RowKind::Separator => None,
        }
    }

    /// Borrows workspace row metadata for `ws_idx` from the retained snapshot.
    pub fn workspace_row(&self, ws_idx: u32) -> Option<WorkspaceRow<'_>> {
        let ws = self.snapshot.as_deref()?.workspaces.get(ws_idx as usize)?;
        Some(WorkspaceRow {
            label: &ws.name,
            active: ws.active,
            count: (ws.window_count > 0).then_some(ws.window_count),
            id: ws_idx.checked_add(1)?,
        })
    }

    /// Returns `true` when content overflows the clamped viewport enough to scroll.
    pub fn is_scrollable(&self) -> bool {
        self.max_scroll > 0.5
    }

    /// Clamps a scroll offset into `[0.0, self.max_scroll]`, treating non-finite inputs as `0.0`.
    pub fn clamp_scroll(&self, offset: f64) -> f64 {
        if !offset.is_finite() {
            return 0.0;
        }
        offset.clamp(0.0, self.max_scroll)
    }

    /// Share a pixel-aligned offset between the strips, thumb, hover and clicks.
    pub fn displayed_scroll(&self, offset: f64, scale: f64) -> f64 {
        self.clamp_scroll((offset * scale).round() / scale)
    }

    /// Tiles that intersect the viewport at `scroll`. No adjacent tiles are
    /// prefetched: each resident strip is a full-resolution raster, so only the
    /// visible ones are kept.
    pub fn scroll_tiles(&self, scroll: f64) -> std::ops::Range<usize> {
        let scroll = self.clamp_scroll(scroll);
        let first = (scroll / ROW_TILE_HEIGHT) as usize;
        let visible_end = ((scroll + self.viewport_height) / ROW_TILE_HEIGHT).ceil() as usize;
        let content_end = (self.content_height / ROW_TILE_HEIGHT).ceil() as usize;
        first..visible_end.min(content_end)
    }

    /// A partially scrolled viewport can straddle one additional strip.
    pub fn max_resident_tiles(&self) -> usize {
        let visible = (self.viewport_height / ROW_TILE_HEIGHT).ceil() as usize;
        visible + usize::from(self.is_scrollable())
    }

    /// Returns the exclusive right-edge x-coordinate of actionable rows and hover pills,
    /// leaving a clean gutter for the scroll thumb when the list is scrollable.
    pub fn row_right_edge(&self) -> f64 {
        if self.is_scrollable() {
            (self.width - SCROLL_TRACK_MARGIN * 2.0 - SCROLL_TRACK_WIDTH).max(PADDING_X)
        } else {
            (self.width - PADDING_X).max(PADDING_X)
        }
    }

    /// Bounds of the hover highlight inside the visible viewport and scroll gutter.
    pub fn hover_highlight_rect(&self, index: usize, scroll: f64) -> Option<Rect2D> {
        let row = self.rows.get(index)?;
        row.kind.action()?;
        let row_y = row.top - self.clamp_scroll(scroll);
        let top = (row_y + 1.0).max(0.0);
        let bottom = (row_y + row.height - 1.0).min(self.viewport_height);
        let width = self.row_right_edge() - PADDING_X;
        (top < bottom && width > 0.0).then(|| Rect2D::new(PADDING_X, top, width, bottom - top))
    }

    /// Returns the index in `self.rows` for a clickable row under `(view_x, view_y_from_top)`,
    /// accounting for horizontal padding, scroll gutter, viewport bounds, and scroll offset.
    pub fn hit_test(&self, view_x: f64, view_y_from_top: f64, scroll_offset: f64) -> Option<usize> {
        if !view_x.is_finite() || !view_y_from_top.is_finite() {
            return None;
        }
        if view_x < PADDING_X || view_x >= self.row_right_edge() {
            return None;
        }
        if view_y_from_top < 0.0 || view_y_from_top >= self.viewport_height {
            return None;
        }
        let content_y = view_y_from_top + self.clamp_scroll(scroll_offset);
        self.rows
            .iter()
            .position(|row| content_y >= row.top && content_y < row.top + row.height)
            .filter(|&idx| self.rows[idx].kind.action().is_some())
    }

    /// Computes the top-down scroll thumb rect along the right edge, or `None` when not scrollable.
    pub fn scroll_thumb_rect(&self, scroll_offset: f64) -> Option<Rect2D> {
        if !self.is_scrollable() {
            return None;
        }
        let track_top = PADDING_Y;
        let track_height = (self.viewport_height - PADDING_Y * 2.0).max(0.0);
        if track_height <= 0.0 || self.content_height <= 0.0 {
            return None;
        }

        // Keep the thumb within the padded track even if the viewport is shorter than MIN_HEIGHT.
        let proportional_height = track_height * (self.viewport_height / self.content_height);
        let thumb_height = proportional_height
            .max(SCROLL_THUMB_MIN_HEIGHT)
            .min(track_height);
        let clamped = self.clamp_scroll(scroll_offset);
        let ratio = if self.max_scroll > 0.0 {
            clamped / self.max_scroll
        } else {
            0.0
        };
        let thumb_y = track_top + ratio * (track_height - thumb_height).max(0.0);
        let thumb_x = self.width - SCROLL_TRACK_MARGIN - SCROLL_TRACK_WIDTH;

        Some(Rect2D::new(
            thumb_x,
            thumb_y,
            SCROLL_TRACK_WIDTH,
            thumb_height,
        ))
    }
}

#[inline]
fn push_row(rows: &mut Vec<RowLayout>, top: &mut f64, kind: RowKind) {
    let height = kind.height();
    rows.push(RowLayout {
        kind,
        top: *top,
        height,
    });
    *top += height;
}

/// Formats a non-negative workspace count into a caller-owned stack buffer
/// without Rust heap allocation.
pub fn format_count(mut n: usize, buf: &mut [u8; 20]) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0")
}

/// Builds a pre-sized `Vec<RowLayout>` in a single pass and computes dropdown dimensions
/// and scroll bounds, retaining `bar_state` only when populated workspace rows reference it.
pub fn build_layout(
    is_waiting_for_accessibility: bool,
    bar_state: Option<Arc<BarState>>,
    update_tag: Option<&str>,
    screen_usable_height: f64,
) -> DropdownLayout {
    let mut top = PADDING_Y;

    let (rows, snapshot, update_label) = if is_waiting_for_accessibility {
        let mut rows = Vec::with_capacity(4);
        push_row(
            &mut rows,
            &mut top,
            RowKind::Action(StaticAction::OpenAccessibility),
        );
        push_row(
            &mut rows,
            &mut top,
            RowKind::Info(InfoKind::WaitingForAccessibility),
        );
        push_row(&mut rows, &mut top, RowKind::Separator);
        push_row(&mut rows, &mut top, RowKind::Action(StaticAction::Quit));
        (rows, None, None)
    } else {
        let had_bar_state = bar_state.is_some();
        let populated_state = bar_state.filter(|state| !state.workspaces.is_empty());
        let update_rows = usize::from(update_tag.is_some()) * 4;
        let body_rows = match populated_state.as_deref() {
            None => 1,
            Some(state) => state
                .workspaces
                .iter()
                .map(|ws| 1 + ws.windows.len().max(1))
                .sum(),
        };
        let mut rows = Vec::with_capacity(update_rows + body_rows + 2);

        let update_label = update_tag.map(|tag| {
            push_row(
                &mut rows,
                &mut top,
                RowKind::Info(InfoKind::UpdateAvailable),
            );
            push_row(
                &mut rows,
                &mut top,
                RowKind::Action(StaticAction::RunUpdateNow),
            );
            push_row(
                &mut rows,
                &mut top,
                RowKind::Action(StaticAction::SkipUpdate),
            );
            push_row(&mut rows, &mut top, RowKind::Separator);
            format!("Update available: {tag}")
        });

        match populated_state.as_deref() {
            None => {
                let info = if had_bar_state {
                    InfoKind::NoWorkspaces
                } else {
                    InfoKind::Starting
                };
                push_row(&mut rows, &mut top, RowKind::Info(info));
            }
            Some(state) => {
                for (ws_i, ws) in state.workspaces.iter().enumerate() {
                    let ws_idx = ws_i as u32;
                    push_row(&mut rows, &mut top, RowKind::Workspace { ws_idx });
                    if ws.windows.is_empty() {
                        push_row(&mut rows, &mut top, RowKind::EmptySubItem);
                    } else {
                        for win_i in 0..ws.windows.len() {
                            push_row(
                                &mut rows,
                                &mut top,
                                RowKind::SubItem {
                                    ws_idx,
                                    win_idx: win_i as u32,
                                },
                            );
                        }
                    }
                }
            }
        }

        push_row(&mut rows, &mut top, RowKind::Separator);
        push_row(&mut rows, &mut top, RowKind::Action(StaticAction::Quit));
        (rows, populated_state, update_label)
    };

    let content_height = top + PADDING_Y;
    let viewport_height = if screen_usable_height.is_finite() && screen_usable_height > 0.0 {
        let max_viewport = (screen_usable_height * MAX_HEIGHT_RATIO)
            .clamp(ROW_HEIGHT + PADDING_Y * 2.0, MAX_VIEWPORT_HEIGHT);
        content_height.min(max_viewport)
    } else {
        content_height
    };
    let max_scroll = (content_height - viewport_height).max(0.0);

    DropdownLayout {
        rows,
        width: PANEL_WIDTH,
        content_height,
        viewport_height,
        max_scroll,
        snapshot,
        update_label,
    }
}

/// Anchors the dropdown below `button_frame` in AppKit bottom-left screen coordinates,
/// clamping horizontally inside the full display `screen_frame` (so a side Dock never
/// disconnects a top-right status icon) and vertically above `visible_frame`'s bottom edge.
pub fn anchor_panel_frame_appkit(
    button_frame: Rect2D,
    screen_frame: Rect2D,
    visible_frame: Rect2D,
    panel_width: f64,
    panel_height: f64,
) -> Rect2D {
    let min_x = screen_frame.x + SCREEN_EDGE_MARGIN;
    // `.max(min_x)` prevents `f64::clamp` from panicking when `panel_width` exceeds available width.
    let max_x = (screen_frame.x + screen_frame.width - SCREEN_EDGE_MARGIN - panel_width).max(min_x);
    let x = button_frame.x.clamp(min_x, max_x);

    let min_y = visible_frame.y + SCREEN_EDGE_MARGIN;
    let desired_y = button_frame.y - MENU_GAP_Y - panel_height.max(0.0);
    let y = desired_y.max(min_y);

    Rect2D::new(x, y, panel_width, panel_height)
}

/// Converts an AppKit bottom-left origin rect to a CoreGraphics top-left origin rect
/// relative to the primary display height for `ClickTap` close-race suppression.
pub fn appkit_to_cg_rect(appkit_rect: Rect2D, primary_screen_height: f64) -> Rect2D {
    Rect2D::new(
        appkit_rect.x,
        primary_screen_height - (appkit_rect.y + appkit_rect.height),
        appkit_rect.width,
        appkit_rect.height,
    )
}

#[cfg(test)]
#[path = "tests/menubar_layout.rs"]
mod tests;
