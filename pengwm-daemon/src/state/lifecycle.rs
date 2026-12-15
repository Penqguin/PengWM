use std::time::Instant;

use crate::adapter::{WindowClass, WindowListing};
use crate::event_loop::DaemonEvent;
use pengwm_core::layout::Rect;
use pengwm_core::tree::WindowId;
use pengwm_core::workspace::PendingKind;

use super::store::RoutingVerdict;
use super::{AppIdentity, StateManager};

impl StateManager {
    pub fn on_window_created(&mut self, window_id: WindowId, pid: i32) {
        let identity = self.os.app_identity(pid);
        self.route_window_created_at(window_id, pid, &identity, Instant::now());
        #[cfg(test)]
        self.assert_identity_invariant();
    }

    /// The routing body of `on_window_created` (ADR-0003): classify at
    /// discovery, decide once, note the verdict, place the window.
    /// `identity` is the pass's per-pid NSWorkspace resolution — see
    /// `AppIdentity`; the burst discovery loop passes one per pid.
    fn route_window_created_at(
        &mut self,
        window_id: WindowId,
        pid: i32,
        identity: &AppIdentity,
        now: Instant,
    ) {
        if self.excluded_pids.contains(&pid) {
            log::debug!("Ignoring window {} from excluded pid {}", window_id, pid);
            return;
        }
        if self.store.pid_for(window_id).is_some_and(|old| old != pid) {
            self.on_window_destroyed(window_id);
        }
        if self.store.is_parked(window_id) {
            return;
        }
        if self.store.is_cross_workspace_overlay(window_id)
            || self.find_workspace_of_any(window_id).is_some()
        {
            return;
        }

        // Firefox can briefly report a dialog after a display change.
        // Recheck before routing and use the cached class if AX fails.
        let class = self
            .os
            .window_class_fresh(window_id)
            .or_else(|| self.os.window_kind(window_id))
            .unwrap_or(WindowClass::Standard);
        if !class.is_manageable() {
            if self.store.routing_verdict(window_id).is_none() {
                self.store.unregister(window_id);
            }
            log::debug!(
                "WindowCreated {} class {:?} dropped at routing (unmanageable)",
                window_id,
                class
            );
            return;
        }
        if !self.window_is_tileable(Some(class), identity) {
            let restricted = self.app_is_restricted(identity.bundle.as_deref());
            if class.is_popup() || restricted {
                log::info!(
                    "WindowCreated popup: {} pid={} class={:?} restricted={}",
                    window_id,
                    pid,
                    class,
                    restricted
                );
                self.store.register(window_id, pid);
                self.store.note_routed(window_id, RoutingVerdict::Popup);
                self.add_popup_to_workspace(window_id);
                self.publish_bar_state();
                return;
            }
            if class == WindowClass::Untracked && self.float_level_overlays
                || self.app_is_float_app(identity)
            {
                log::info!(
                    "WindowCreated untracked overlay: {} pid={} — left out of the tree",
                    window_id,
                    pid
                );
                // Keep the decision after the AX element cache evicts this window.
                self.store.register(window_id, pid);
                self.store.note_routed(window_id, RoutingVerdict::Untracked);
                self.publish_bar_state();
                return;
            }
            if self.store.routing_verdict(window_id).is_none() {
                self.store.unregister(window_id);
            }
            log::debug!(
                "WindowCreated {} class {:?} rejected by placement policy",
                window_id,
                class
            );
            return;
        }

        let rediscovery = self.rediscovery_hint(window_id, pid);
        self.store.register(window_id, pid);
        let (preferred, kind) = if let Some(hint) = rediscovery {
            self.store.restore_order(window_id, hint.order);
            let kind = hint.pending.map_or(PendingKind::Returning, |p| p.kind);
            (hint.workspace_idx, kind)
        } else if let Some(idx) = self.routed_workspace_for(identity) {
            (idx, PendingKind::Explicit)
        } else {
            (self.active_workspace_idx(), PendingKind::Traveling)
        };
        log::debug!(
            "WindowCreated tiled: {} pid={} app={:?} bundle={:?} workspace={} display={} origin={:?} size={:?}",
            window_id,
            pid,
            identity.name,
            identity.bundle,
            preferred,
            self.workspaces[preferred].monitor_id,
            self.workspaces[preferred].monitor_origin(),
            self.workspaces[preferred].monitor_size()
        );
        self.store.note_routed(window_id, RoutingVerdict::Tiled);
        self.store
            .note_identity(window_id, self.os.window_identity(window_id));
        self.admit_window_with_identity_at(window_id, preferred, kind, Some((pid, identity)), now);
        // Remember pending overlay focus even when the workspace is hidden.
        self.workspaces[preferred].focus_window(window_id);
        if self.workspaces[preferred]
            .pending_window(window_id)
            .is_some()
            && self.displays.is_visible(preferred, &self.workspaces)
            && self.workspace_may_act(preferred)
        {
            self.os.focus_window(window_id);
            self.note_wm_focused_window(window_id, now);
        }
        // Windows discovered at startup may already be fullscreen.
        self.try_park_fullscreen_at(window_id, now);
        self.publish_bar_state();
    }

    /// Keep dialogs on the display where the app opened them.
    fn add_popup_to_workspace(&mut self, window_id: WindowId) {
        let rect = self.os.window_rect(window_id);
        let target = self
            .workspace_for_containing_monitor(rect)
            .filter(|&idx| idx < self.workspaces.len())
            .unwrap_or_else(|| self.active_workspace_idx());
        self.admit_discovered_popup(window_id, target);
    }

    fn workspace_for_containing_monitor(&self, rect: Option<Rect>) -> Option<usize> {
        let display_id =
            super::untracked::display_containing_point(&self.os.active_displays(), rect?)?;
        self.displays.visible_on(display_id)
    }

    pub(super) fn app_is_restricted(&self, bundle: Option<&str>) -> bool {
        self.restricted_apps
            .iter()
            .any(|app| bundle.is_some_and(|b| b.eq_ignore_ascii_case(app)))
    }

    /// Discovery and restart recovery share the same tiling rules.
    pub(super) fn window_is_tileable(
        &self,
        class: Option<WindowClass>,
        identity: &AppIdentity,
    ) -> bool {
        let class_allows_tiles = class == Some(WindowClass::Standard)
            || (class == Some(WindowClass::Untracked) && !self.float_level_overlays);
        class_allows_tiles
            && !self.app_is_float_app(identity)
            && !self.app_is_restricted(identity.bundle.as_deref())
    }

    /// Built-in game exclusions still apply when the user replaces `float_apps`.
    pub(super) fn app_is_float_app(&self, identity: &AppIdentity) -> bool {
        let bundle = identity.bundle.as_deref();
        let name = identity.name.as_deref();
        self.float_apps
            .iter()
            .map(String::as_str)
            .chain(crate::config::BUILTIN_GAME_FLOAT_APPS.iter().copied())
            .any(|app| {
                bundle.is_some_and(|b| b.eq_ignore_ascii_case(app))
                    || name.is_some_and(|n| n.eq_ignore_ascii_case(app))
            })
    }

    pub fn on_window_destroyed(&mut self, window_id: WindowId) {
        self.destroy_window_common(window_id, true);
    }

    /// Indirect untrack (listing sweep, Gone grace, unknown-destroyed probe):
    /// retains the seatbelt entry in case a live window was transiently unlisted.
    pub(super) fn on_window_unlisted(&mut self, window_id: WindowId) {
        self.destroy_window_common(window_id, false);
    }

    fn destroy_window_common(&mut self, window_id: WindowId, confirmed_destroy: bool) {
        self.remove_member(window_id, confirmed_destroy);
        #[cfg(test)]
        self.assert_identity_invariant();
        self.publish_bar_state();
    }

    /// A window was minimized or its app hidden: drop it from its membership
    /// (tree member or popup) so it stops being laid out, but keep pid
    /// tracking so it can be retiled when it becomes visible again.
    pub fn on_window_hidden(&mut self, window_id: WindowId) {
        if self.park_hidden_member(window_id) {
            #[cfg(test)]
            self.assert_identity_invariant();
            self.publish_bar_state();
        }
    }

    /// A window was deminiaturized or its app unhidden: re-attach it where
    /// it came from — a popup back into its workspace's popup set, a tree
    /// window back into the remembered (or routed) workspace.
    pub fn on_window_shown(&mut self, window_id: WindowId) {
        if self.return_hidden_member(window_id) {
            self.publish_bar_state();
        }
        #[cfg(test)]
        self.assert_identity_invariant();
    }

    /// Park a native-fullscreen window out of the tree and reflow its siblings.
    #[cfg(test)]
    pub(super) fn try_park_fullscreen(&mut self, window_id: WindowId) -> bool {
        self.try_park_fullscreen_at(window_id, Instant::now())
    }

    pub(super) fn try_park_fullscreen_at(&mut self, window_id: WindowId, now: Instant) -> bool {
        if !self.may_judge_ax("fullscreen probe", now) {
            self.wake.record_deferred_fullscreen_probe(window_id);
            return false;
        }
        if !self.park_fullscreen_member_at(window_id, now) {
            return false;
        }
        #[cfg(test)]
        self.assert_identity_invariant();
        self.publish_bar_state();
        true
    }

    /// Reveal a window that left native fullscreen back into its remembered workspace.
    pub fn on_fullscreen_exit(&mut self, window_id: WindowId) {
        if !self.return_fullscreen_member(window_id) {
            return;
        }
        self.publish_bar_state();
        #[cfg(test)]
        self.assert_identity_invariant();
    }

    /// Enforce ADR-0003 verdict/membership invariants in tests.
    #[cfg(test)]
    pub(super) fn assert_identity_invariant(&self) {
        for &wid in self.store.all_window_pids().keys() {
            if self.store.is_popped_out(wid) {
                assert_eq!(self.store.routing_verdict(wid), Some(RoutingVerdict::Tiled));
                assert!(!self.store.is_parked(wid));
                assert!(self.find_workspace_of_any(wid).is_none());
            }
            match self.store.routing_verdict(wid) {
                None => {} // never routed: lives as it did pre-refactor
                Some(RoutingVerdict::Popup) => {
                    // An unparked popup must sit in a popup set; a parked
                    // one must have left it. Exactly one of the two.
                    assert!(
                        self.store.is_parked(wid) ^ self.is_popup_anywhere(wid),
                        "window {} is Popup-verdicted: parked xor popup-member must hold",
                        wid
                    );
                    assert!(
                        self.workspaces
                            .iter()
                            .all(|ws| ws.find_window(wid).is_none()),
                        "window {} is Popup-verdicted but sits in a tree",
                        wid
                    );
                }
                Some(RoutingVerdict::Untracked) => {
                    assert!(
                        !self.store.is_parked(wid),
                        "window {} is Untracked: ADR-0002 says never parked",
                        wid
                    );
                    assert!(
                        !self.is_popup_anywhere(wid),
                        "window {} is Untracked but sits in a popup set",
                        wid
                    );
                    assert!(
                        self.workspaces
                            .iter()
                            .all(|ws| ws.find_window(wid).is_none()),
                        "window {} is Untracked but sits in a tree",
                        wid
                    );
                }
                Some(RoutingVerdict::Tiled) => {
                    assert!(
                        self.workspaces.iter().all(|ws| !ws.is_popup(wid)),
                        "window {} is Tiled-verdicted but sits in a popup set",
                        wid
                    );
                }
            }
        }
    }

    pub fn on_window_moved(&mut self, window_id: WindowId, rect: Rect) {
        self.on_window_moved_at(window_id, rect, Instant::now());
    }

    pub(super) fn on_window_moved_at(&mut self, window_id: WindowId, rect: Rect, now: Instant) {
        if self.store.is_parked(window_id) {
            // Hidden parks (bottom-edge rects) and fullscreen parks (macOS
            // owns the geometry) both stop the layout machinery here —
            // nothing the WM tracks re-asserts on their rects.
            log::debug!("on_window_moved: ignoring parked window {}", window_id);
            return;
        }
        // Popups and untracked overlays are user-positioned, never drag-swapped.
        if self.store.is_cross_workspace_overlay(window_id)
            || self.store.routing_verdict(window_id) == Some(RoutingVerdict::Popup)
        {
            return;
        }
        let displacement = self
            .layout_writer
            .note_displaced(window_id, Some(rect), now);
        self.handle_window_moved_for_drag(window_id, rect, displacement, now);
    }

    #[cfg(test)]
    pub(super) fn sync_untracked_windows(&mut self, pids: impl IntoIterator<Item = i32>) {
        self.sync_untracked_windows_at(pids, Instant::now());
    }

    pub(super) fn sync_untracked_windows_at(
        &mut self,
        pids: impl IntoIterator<Item = i32>,
        now: Instant,
    ) {
        let pids: Vec<i32> = pids
            .into_iter()
            .filter(|pid| !self.excluded_pids.contains(pid))
            .collect();
        self.sync_untracked_windows_filtered(&pids, now);
    }

    /// Poll `pids` (already filtered against `excluded_pids`), untrack closed
    /// windows, and route any newly discovered windows.
    pub(super) fn sync_untracked_windows_filtered(&mut self, pids: &[i32], now: Instant) {
        if !self.may_recover("discovery sweep") {
            return;
        }
        let listings = self.os.poll_windows_for_pids(pids);
        self.untrack_unlisted_windows_at(&listings, now);
        self.discover_listed_windows_at(listings, "sync_untracked", now);
    }

    /// Route untracked windows in `listings`, batching `app_identities` only
    /// for PIDs that actually have an untracked window.
    pub(super) fn discover_listed_windows_at(
        &mut self,
        listings: Vec<(i32, WindowListing)>,
        source: &str,
        now: Instant,
    ) {
        let mut untracked_pids: Vec<i32> = listings
            .iter()
            .filter_map(|(pid, listing)| {
                let listed = listing.as_answered()?;
                listed
                    .iter()
                    .any(|wid| !self.store.contains(*wid))
                    .then_some(*pid)
            })
            .collect();
        if untracked_pids.is_empty() {
            return;
        }
        untracked_pids.sort_unstable();
        untracked_pids.dedup();
        let identities = self.os.app_identities(&untracked_pids);
        let default_identity = AppIdentity::default();
        for (pid, listing) in listings {
            let Some(listed) = listing.as_answered() else {
                continue;
            };
            let identity = identities.get(&pid).unwrap_or(&default_identity);
            for &window_id in listed {
                if !self.store.contains(window_id) {
                    log::info!(
                        "{}: discovered untracked window {} pid {}",
                        source,
                        window_id,
                        pid
                    );
                    self.route_window_created_at(window_id, pid, identity, now);
                }
            }
        }
        #[cfg(test)]
        self.assert_identity_invariant();
    }

    /// Untrack tracked windows omitted from an answered listing, skipping
    /// off-Space/hidden/Space-gated/live-element/wake-settle false positives.
    fn untrack_unlisted_windows_at(&mut self, listings: &[(i32, WindowListing)], now: Instant) {
        for (pid, listing) in listings {
            let Some(listed) = listing.as_answered() else {
                continue;
            };
            let missing: Vec<WindowId> = self
                .store
                .windows_for(*pid)
                .map(|tracked| {
                    tracked
                        .iter()
                        .copied()
                        .filter(|wid| !listed.contains(wid))
                        .collect()
                })
                .unwrap_or_default();
            for window_id in missing {
                // Hidden-workspace members are omitted off-Space and never re-polled;
                // defer their death verdict to reveal time.
                if let Some(idx) = self.find_workspace_of_any(window_id) {
                    if !self.displays.is_visible(idx, &self.workspaces) {
                        log::debug!(
                            "untrack_unlisted: window {} pid {} unlisted but a member of hidden workspace {} — alive by membership, not judged",
                            window_id,
                            pid,
                            idx
                        );
                        continue;
                    }
                }
                if !self.window_may_act(window_id) {
                    log::debug!(
                        "untrack_unlisted: window {} pid {} homed to a Space-gated display — not judged",
                        window_id,
                        pid
                    );
                    continue;
                }
                // macOS omits off-Space windows from `kAXWindows` during Space
                // transitions; if the element still answers, it's not dead.
                if self.os.window_rect(window_id).is_some() {
                    log::debug!(
                        "untrack_unlisted: window {} pid {} unlisted but its element still answers — listing artifact, not a death",
                        window_id,
                        pid
                    );
                    continue;
                }
                // Right after wake commit, listings may answer before element reads recover.
                if !self.wake.may_judge_ax(now) {
                    log::debug!(
                        "untrack_unlisted: window {} pid {} unlisted and unreadable inside the wake settle window — blackout signature, not a death",
                        window_id,
                        pid
                    );
                    continue;
                }
                log::info!(
                    "untrack_unlisted: window {} pid {} no longer listed by its app, untracking",
                    window_id,
                    pid
                );
                self.on_window_unlisted(window_id);
            }
        }
    }

    /// Re-poll `pid` immediately when an unmapped destroyed notification arrives.
    pub fn on_unknown_window_destroyed(&mut self, pid: i32) {
        if self.excluded_pids.contains(&pid) || !self.may_recover("unknown-destroyed probe") {
            return;
        }
        let listing = self.os.poll_windows_for_pid(pid);
        self.untrack_unlisted_windows_at(&[(pid, listing)], Instant::now());
    }
    pub fn on_app_launched(&mut self, pid: i32) {
        log::info!("App launched: pid={}", pid);
        if self.excluded_pids.contains(&pid) {
            log::debug!("Skipping excluded app launch: pid={}", pid);
            return;
        }
        self.os.attach_observer(pid);
        if let WindowListing::Answered(windows) = self.os.poll_windows_for_pid(pid) {
            for window_id in windows {
                if self.store.is_popped_out(window_id) {
                    if self.store.pid_for(window_id) == Some(pid) {
                        continue;
                    }
                    // The normal create path must retire the old owner
                    // before registering a recycled ID.
                } else {
                    self.store.register(window_id, pid);
                }
                let _ = self
                    .event_tx
                    .try_send(DaemonEvent::WindowCreated(window_id, pid));
            }
        }
    }

    pub fn on_app_terminated(&mut self, pid: i32) {
        log::info!("App terminated: pid={}", pid);
        self.retire_pid(pid);
    }
}
