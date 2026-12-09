//! Pure, platform-independent layout, row-building, scrolling, hit-testing,
//! and display-clamping logic for ADR-0015's CPU-drawn Menubar dropdown.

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
/// Width of the CPU-drawn scroll thumb track in points.
pub const SCROLL_TRACK_WIDTH: f64 = 4.0;
/// Inset from the panel's right edge to the scroll thumb track in points.
pub const SCROLL_TRACK_MARGIN: f64 = 3.0;
/// Minimum height of the scroll thumb in points so it remains visible on long lists.
pub const SCROLL_THUMB_MIN_HEIGHT: f64 = 24.0;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropdownAction {
    OpenAccessibility,
    RunUpdateNow,
    SkipUpdate,
    SwitchWorkspace(u32),
    Quit,
}

/// Visual and interactive kind of a single row in the menubar dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKind {
    Action {
        label: String,
        action: DropdownAction,
    },
    Workspace {
        label: String,
        active: bool,
        count: Option<usize>,
        id: u32,
    },
    SubItem {
        label: String,
    },
    Info {
        label: String,
    },
    Separator,
}

impl RowKind {
    /// Returns the action invoked by clicking this row, or `None` for non-clickable rows.
    pub fn action(&self) -> Option<DropdownAction> {
        match self {
            Self::Action { action, .. } => Some(action.clone()),
            Self::Workspace { id, .. } => Some(DropdownAction::SwitchWorkspace(*id)),
            Self::SubItem { .. } | Self::Info { .. } | Self::Separator => None,
        }
    }

    /// Returns the vertical height in points reserved for this row kind.
    pub fn height(&self) -> f64 {
        match self {
            Self::Action { .. } | Self::Workspace { .. } | Self::Info { .. } => ROW_HEIGHT,
            Self::SubItem { .. } => SUBROW_HEIGHT,
            Self::Separator => SEPARATOR_HEIGHT,
        }
    }
}

/// Positioned row entry inside the dropdown's top-down content coordinate space.
#[derive(Debug, Clone, PartialEq)]
pub struct RowLayout {
    pub kind: RowKind,
    pub top: f64,
    pub height: f64,
}

/// Computed dropdown dimensions, row positions, and scroll bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct DropdownLayout {
    pub rows: Vec<RowLayout>,
    pub width: f64,
    pub content_height: f64,
    pub viewport_height: f64,
    pub max_scroll: f64,
}

impl DropdownLayout {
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

    /// Returns the exclusive right-edge x-coordinate of actionable rows and hover pills,
    /// leaving a clean gutter for the scroll thumb when the list is scrollable.
    pub fn row_right_edge(&self) -> f64 {
        if self.is_scrollable() {
            (self.width - SCROLL_TRACK_MARGIN * 2.0 - SCROLL_TRACK_WIDTH).max(PADDING_X)
        } else {
            (self.width - PADDING_X).max(PADDING_X)
        }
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

/// Builds the ordered list of dropdown rows matching the previous native-menu content.
pub fn build_rows(
    is_waiting_for_accessibility: bool,
    bar_state: Option<&BarState>,
    update_tag: Option<&str>,
) -> Vec<RowKind> {
    if is_waiting_for_accessibility {
        return vec![
            RowKind::Action {
                label: "PengWM needs Accessibility \u{26A0}".into(),
                action: DropdownAction::OpenAccessibility,
            },
            RowKind::Info {
                label: "Waiting for Accessibility\u{2026}".into(),
            },
            RowKind::Separator,
            RowKind::Action {
                label: "Quit PengWM".into(),
                action: DropdownAction::Quit,
            },
        ];
    }

    let mut rows = Vec::new();

    if let Some(tag) = update_tag {
        rows.push(RowKind::Info {
            label: format!("Update available: {tag}"),
        });
        rows.push(RowKind::Action {
            label: "Update now\u{2026}".into(),
            action: DropdownAction::RunUpdateNow,
        });
        rows.push(RowKind::Action {
            label: "Skip this version".into(),
            action: DropdownAction::SkipUpdate,
        });
        rows.push(RowKind::Separator);
    }

    match bar_state {
        None => {
            rows.push(RowKind::Info {
                label: "Starting PengWM\u{2026}".into(),
            });
        }
        Some(state) if state.workspaces.is_empty() => {
            rows.push(RowKind::Info {
                label: "No workspaces".into(),
            });
        }
        Some(state) => {
            for (i, ws) in state.workspaces.iter().enumerate() {
                let id = i as u32 + 1;
                rows.push(RowKind::Workspace {
                    label: ws.name.clone(),
                    active: ws.active,
                    count: (ws.window_count > 0).then_some(ws.window_count),
                    id,
                });
                if ws.windows.is_empty() {
                    rows.push(RowKind::SubItem {
                        label: "(empty)".into(),
                    });
                } else {
                    for app in &ws.windows {
                        rows.push(RowKind::SubItem { label: app.clone() });
                    }
                }
            }
        }
    }

    rows.push(RowKind::Separator);
    rows.push(RowKind::Action {
        label: "Quit PengWM".into(),
        action: DropdownAction::Quit,
    });

    rows
}

/// Computes top-down row positions, total content height, and display-clamped viewport height.
pub fn compute_layout(rows: Vec<RowKind>, screen_usable_height: f64) -> DropdownLayout {
    let mut top = PADDING_Y;
    let mut laid_out = Vec::with_capacity(rows.len());

    for kind in rows {
        let height = kind.height();
        laid_out.push(RowLayout { kind, top, height });
        top += height;
    }

    let content_height = top + PADDING_Y;
    let viewport_height = if screen_usable_height.is_finite() && screen_usable_height > 0.0 {
        let max_viewport =
            (screen_usable_height * MAX_HEIGHT_RATIO).max(ROW_HEIGHT + PADDING_Y * 2.0);
        content_height.min(max_viewport)
    } else {
        content_height
    };
    let max_scroll = (content_height - viewport_height).max(0.0);

    DropdownLayout {
        rows: laid_out,
        width: PANEL_WIDTH,
        content_height,
        viewport_height,
        max_scroll,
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
