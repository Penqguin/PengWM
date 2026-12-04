# ADR-0010: Retire AX registrations in WindowObservation without AXObserverRemoveNotification RPCs

Date: 2026-12-03
Status: Accepted

## Context

`accessibility-sys` binds `AXObserverRemoveNotification(observer, element, notification)`, and earlier documentation (`CONTEXT.md` under `ObserverAgeBound`) mistakenly stated that AX had no per-notification removal API. While unifying per-app observers, per-window registration records, and cached window elements into `WindowObservation`, we had to decide whether window retirement and stale-element replacement should call `AXObserverRemoveNotification` before dropping cached elements.

We ran a controlled native macOS benchmark (300 windows × 4 notifications = 1,200 `AXObserverAddNotification` registrations per run) comparing observer teardown with and without `AXObserverRemoveNotification`, and inspected `CFGetRetainCount` on observed `AXUIElementRef`s:

- `AXObserverAddNotification` does not retain the client-side `AXUIElementRef` (`CFGetRetainCount` stayed `1` across add, window close, remove, and `CFRelease(observer)`).
- Client-side `AXObserver` teardown freed the exact same memory in both modes (`-608 B`, `-10` malloc blocks across 1,200 registrations), showing the client `AXObserver` wrapper does not accumulate per-window heap allocations that `AXObserverRemoveNotification` reclaims.

## Decision

`WindowObservation` retires our Rust registration records atomically whenever a cached element is evicted, pruned, or replaced, and **does not** call `AXObserverRemoveNotification`. The 15-minute `ObserverAgeBound` observer renewal remains the guaranteed reset ceiling (and sits out wake blackouts).

## Consequences

- Retirement and stale-element replacement avoid up to four synchronous mach RPCs per window on the single event-loop thread (each bounded by the 250 ms `MESSAGING_TIMEOUT_SECS` stall risk on unresponsive apps) while forfeiting zero client-side memory reclamation.
- Re-created or refreshed window IDs cleanly re-enroll because our Rust registration bookkeeping is cleared atomically with cache eviction.
- Any target-app-side registration state that outlives a closed window is still bounded by the 15-minute observer replacement.
