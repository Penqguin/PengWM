# ADR-0015: CPU-drawn menubar dropdown replacing native NSMenu

Date: 2026-12-08
Status: Accepted
Extends: [ADR-0012](0012-cpu-drawn-pills-and-headless-fast-path.md)
Revises: [ADR-0011](0011-single-process-menubar-and-pills.md) (replaces native `NSMenu` dropdown with a CPU-drawn non-activating borderless window).

## Context

After [ADR-0012](0012-cpu-drawn-pills-and-headless-fast-path.md) replaced `NSVisualEffectView` workspace pills with plain CPU-drawn `NSView` capsules, idle UI-mode `pengwm` held flat at **12.8 MB** `phys_footprint` (`0` leaks, `219` Swift classes, `0 B` `Swift Metadata`, no `AGXMetalG16X`) across 3+ hours of uptime.

However, live macOS 27.2.1 profiling (`footprint`, `vmmap --summary`, `heap -s`) of an active session (`PID 86677`, 3h44m uptime, `0` leaks) revealed a permanent **+6.2 MB** jump (`12.8 MB → 19.0 MB` `phys_footprint`) the very first time the user clicked the PengWM menubar icon to open `NSMenu`:

- On macOS 27 (Liquid Glass), AppKit presents native `NSMenu` surfaces using **`NSGlassEffectView`** (`DesignLibrary.GlassMaterialProvider` → `SwiftUI._Glass` → `AttributeGraph`), faulting in the **Apple GPU Metal driver (`AGXMetalG16X`)**, `490` Swift classes (`Swift Metadata` `464 KB`, `Class.methodCache._buckets` `735 KB`), `QuartzCore` (`832 KB`), `CoreUI Image Data` (`352 KB`), `Accelerate Framework` (`128 KB`), and `+1.7 MB` of dirty dyld shared-cache `__DATA`/`__DATA_DIRTY`/`__AUTH` pages.
- Once AppKit presents a single `NSMenu`, macOS never unloads those frameworks or GPU state for the lifetime of the process — re-introducing the exact ~6 MB GPU/SwiftUI tax that ADR-0012 eliminated from workspace pills.

## Decision

Unconditionally replace `NSMenu` in `pengwm-daemon/src/macos/menubar.rs` with a CPU-drawn **Menubar dropdown** — a plain, non-activating, non-layer-backed borderless `NSPanel` (`NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel`, `hidesOnDeactivate = false`) + custom `NSView` (`drawRect:` + `NSBezierPath` + `NSString` drawing), mirroring ADR-0012's `HudPillView` architecture:

1. **Drop `NSMenu` and native tooltips unconditionally:**
   - Remove `NSMenu` / `NSMenuDelegate` / `NSMenuItem` usage and drop the `"NSMenu"` and `"NSMenuItem"` features from `pengwm-daemon/Cargo.toml`.
   - Drop native `setToolTip` calls on the status button and rows so AppKit's tooltip window/glass path cannot load lazily.
   - Wire the `NSStatusBarButton` directly to a click target (`sendActionOn(LeftMouseDown | RightMouseDown)`) that toggles the **Menubar dropdown** open or closed and highlights the status button while open.

2. **Visual design & content parity:**
   - Match [ADR-0012](0012-cpu-drawn-pills-and-headless-fast-path.md)'s dark translucent CPU-drawn aesthetic (`rgba(28, 28, 30, 0.94)` rounded capsule fill, `1 pt` subtle white hairline border, soft hover highlight pill, white primary / muted secondary text) with zero `NSVisualEffectView`, `setWantsLayer(true)`, or `NSScrollView`.
   - Preserve 1:1 functional parity with the previous `NSMenu`: Accessibility-waiting items (`PengWM needs Accessibility ⚠` + `Waiting for Accessibility…`), optional update banner + `Update now…` + `Skip this version`, all workspaces (`<name> ✓` when active, clickable to switch) with a muted right-aligned inline window count (omitted when 0), indented disabled app rows (ellipsis-truncated) or `(empty)`, separator, and `Quit PengWM`.
   - Build a static row snapshot on open (matching `menuWillOpen:`). When total row height exceeds ~70% of the display's usable height, clamp window height and scroll via `scrollWheel:` offsets directly inside the single `NSView` (`drawRect:` + hit-testing + CPU-drawn scroll thumb), never introducing `NSScrollView`.

3. **Non-activating interaction, positioning, and dismissal:**
   - Render as a non-activating borderless `NSPanel` (`NSWindowStyleMask::NonactivatingPanel`, `hidesOnDeactivate = false`, `canBecomeKeyWindow = false`, `acceptsFirstMouse = true`, `NSTrackingArea` hover tracking, `hasShadow = false`, floating above the menu bar) so opening, scrolling, or clicking the dropdown never activates PengWM (`frontmostApplication`) or disturbs **Focus reconciliation**.
   - Anchor directly beneath the clicked status button (`button.convertRect_toView(button.bounds(), None)` → `convertRectToScreen`, `4 pt` gap), left-aligned to the button, clamped horizontally inside that display's full `frame` (`6 pt` edge margin so a side Dock never disconnects a top-right status icon) and vertically above `visibleFrame`'s bottom edge for notched and multi-monitor displays.
   - Dismiss and destroy the panel (`orderOut` + `close`, `setReleasedWhenClosed(false)`) on: actionable row click, outside mouse click (left/right/other via global/local `NSEvent` monitors while open, ignoring the status button itself to prevent close-then-reopen double toggles), bare `Esc` (intercepted and swallowed — including held repeats, matching key-up, and clearing any armed prefix — in `CGEventTap` scoped to the open dropdown's generation so `Esc` never leaks into the focused app underneath; in degraded Accessibility-wait mode before `CGEventTap` exists, pointer clicks dismiss the dropdown), `NSWorkspaceActiveSpaceDidChangeNotification`, `NSApplicationDidChangeScreenParametersNotification`, or `[menubar] enabled = false`.
   - Guard against the close-vs-`ClickTap` race: treat points inside the open panel as `ClickTarget::SystemUi`, and record a brief (250 ms) closing-click guard **only** when dismissed by a dropdown row click (never on `Esc`, outside clicks, or Space changes) so genuine clicks on underlying windows are never suppressed.

## Considered Options

- **Keep native `NSMenu` and accept 19 MB after first click:** Rejected — breaks the ~13 MB UI-mode footprint target as soon as the user touches the menubar once, despite zero leaks.
- **Keep `NSMenu` behind a config fallback:** Rejected — maintains two menu renderers for one small surface and leaves the +6 MB Liquid Glass trap reachable.
- **Use `NSPopover` or `NSScrollView`:** Rejected — both rely on AppKit/CoreUI/Liquid Glass layers and overlay scrollers that fault in the same `AGXMetalG16X`/`SwiftUI` stack.
- **Passive global `NSEvent` monitor for `Esc`:** Rejected — leaks `Esc` keystrokes into the focused app underneath (e.g. Vim, terminals, modal dialogs) when dismissing the dropdown.
- **Full arrow-key navigation in the dropdown:** Deferred — adds `CGEventTap` key-interception complexity for a pointer-first switcher while keyboard users already have direct keybinds and prefix mode.

## Measured Results

Live macOS 27.2.1 (ARM64) `footprint`, `heap -s`, and `leaks` comparison on `target/release/pengwm` (`1.7 MiB`):

| State | `phys_footprint` | Swift classes (`Swift Metadata`) | `SwiftUI` / `AttributeGraph` / `NSGlassEffectView` | `CoreUI Image Data` / `Accelerate` | `__DATA` + `__DATA_DIRTY` + `__AUTH` | Live malloc |
| --- | ---: | ---: | --- | --- | ---: | ---: |
| UI mode — idle before clicking `NSMenu` (`PID 11944`) | **12.8 MB** | 219 (0 B) | Not loaded | 0 B / 0 B | 2,239 KB | 4,002 KB |
| UI mode — after clicking `NSMenu` (`PID 86677`) | **19.0 MB** | 490 (464 KB) | Loaded permanently | 352 KB / 128 KB | 3,736 KB | 5,846 KB (38,537 nodes) |
| UI mode — after clicking **Menubar dropdown** (`PID 67426`) | **14.5 MB** | **217 (16 KB)** | **Not loaded (0 B)** | **0 B / 0 B** | **2,255 KB** | **4,513 KB (28,766 nodes)** |

- Clicking the CPU-drawn **Menubar dropdown** drops **4.5 MB (-24%)** `phys_footprint` vs. native `NSMenu`, eliminates `273` Swift classes (-97% `Swift Metadata`), keeps `SwiftUI`, `AttributeGraph`, `NSGlassEffectView`, `CoreUI Image Data`, and `Accelerate Framework` completely unloaded, and leaves dyld shared-cache `__DATA` / `__DATA_DIRTY` / `__AUTH` dirty pages flat at the untouched idle baseline (`2,255 KB` vs `2,239 KB`), with `leaks` reporting **0 leaks / 0 bytes**.

## Consequences

- **Lower first-open footprint in the measured session:** The CPU-drawn dropdown avoids the native menu's Liquid Glass path. The table above measures a single open. It does not characterize repeated redraws.
- **Simpler run-loop assumptions:** Without `NSMenu` tracking (`NSEventTrackingRunLoopMode`), menubar clicks never enter modal menu-tracking loops.
- **Trade-offs accepted:** The dropdown trades native macOS Liquid Glass styling, arrow-key navigation, and native `NSMenu` accessibility semantics for a plain CPU-drawn dark surface matching **Workspace pill**; pointer interaction, hover, scroll, and `Esc` dismissal remain responsive.
- **Validation:** Pure layout, scroll-clamping, hit-testing, and display-clamping logic is unit-tested in `pengwm-daemon/src/macos/tests/menubar_layout.rs`; live macOS 27 validation must confirm `footprint` and `heap -s` before and after opening and clicking the dropdown.

## Follow-up: Isolate the hover highlight

Repeated transitions between rows drove the 0.6.24 daemon to a 137.7 MiB
physical-footprint peak on macOS 27.2.1. A separate AppKit probe reproduced
the spike and showed most of the extra footprint in graphics allocations
and IOSurfaces. Limiting the dirty area to two rows still reproduced it.

The dropdown content stays CPU-drawn. One row-sized, layer-backed view
draws the hover highlight and moves between actionable rows without
invalidating the content. It ignores hit tests, is clipped to the visible
row area, and is released with the dropdown. Scrolling still repaints the
viewport as its contents change.

In the standalone AppKit probe, 700 alternating hover transitions peaked
at 167.2 MiB with the original renderer and 18.9–19.1 MiB with the
isolated highlight. Opening the patched dropdown without moving the
pointer peaked at 20.0 MiB in the same probe. The probe exercises the
real dropdown without starting the full daemon.

## Follow-up: Reuse row bitmaps during scrolling

Rapid scrolling through a tall dropdown reproduced the large buffered-panel
allocation spike after hover was already isolated. Scrollable dropdowns
pre-render the visible rows and their neighbors into display-scale tiles
before showing the panel. Scrolling moves those layer-backed images and the
thumb. The cache drops tiles that leave that range and closes with the panel.
The hover view is now created when an actionable row first needs highlighting.

In a standalone AppKit probe with 40 workspaces and 300 scroll updates, the
sampled peak fell from about 150–156 MB to about 38–42 MB on macOS 27.2.1.
A scrollable dropdown uses about 34 MB to open in that probe, up from about
20 MB, while the row images are prepared. Dropdowns that fit on screen
continue to draw directly without a row-image cache.

## Follow-up: Share CPU-painted strips with Core Animation

The previous renderer allocated both a bitmap and an image view per cached
strip. Even with space-efficient allocation, a 40-workspace probe peaked
at 32.72–33.88 MiB. Removing prefetch alone left a 29.41 MiB peak.
Repainting a full layer on scroll reached 149.19 MiB.

The dropdown now paints into 128-point IOSurface strips and presents each
strip directly through a CALayer. A clipped viewport moves over the strips.
Only visible strips are painted, and a strip that the compositor still uses
gets fresh storage before repaint. The menu retains up to five strip slots.
The hover highlight and scroll thumb move independently. A failed allocation
falls back to direct drawing, where rapid scrolling can cost more memory.

The viewport is capped at 400 points and 70% of usable screen height, with
the existing minimum for tiny screens. Long lists require more scrolling
on tall displays. Every row remains reachable. The flipped view owns the
top-down coordinate system. Rendering, hover and clicks use the same
pixel-aligned scroll offset while wheel deltas accumulate at full precision.

On macOS 27.2.1 ARM64, an isolated AppKit probe using the production
renderer, synthetic rows and space-efficient allocation recorded lifetime
physical footprint peaks of 12.58–12.88 MiB for 300 scroll updates over
40 empty workspaces, 10.50–10.74 MiB for 700 alternating highlights on five
workspaces and 10.99 MiB for ten close/reopen cycles on 40 workspaces.
The scroll probe with two app labels per workspace, including a long label
and a final jump to the last row, reached 12.89–14.69 MiB. Offscreen inspection
confirmed row order, text orientation, ellipsis, counts and the final Quit
action. The peak counter was read before image capture. A separate run
verified dismissal through the Escape handler, synthetic Space and display
notifications, and disabling the menubar, followed by a successful reopen.

The full UI goals are 8,000 KB idle and 10,000 KB peak. The isolated
renderer already exceeds the peak goal. Before the strip change, enabling
efficient allocation reduced the full eight-workspace daemon's peak from
18,858 to 13,599 KB after pill flashes and opening and closing the menu.
These are separate experiments. The final full-daemon peak remains unverified.
