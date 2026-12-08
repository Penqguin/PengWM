#[cfg(test)]
mod hud_tests {
    use super::super::*;
    use std::time::Duration;

    fn card(id: u32) -> PillCard {
        PillCard {
            display_id: id,
            number: id as usize,
            name: format!("Workspace {id}"),
            focused: id == 1,
        }
    }

    #[test]
    fn newer_flash_survives_previous_deadline_and_expires_at_its_own() {
        let now = Instant::now();
        let old_deadline = now + Duration::from_millis(500);
        let mut slot = HudSlot::Show {
            cards: vec![card(1)],
            expires: old_deadline,
        };
        assert_eq!(slot.visible_cards(now).unwrap()[0].number, 1);
        let new_deadline = old_deadline + Duration::from_millis(300);
        slot = HudSlot::Show {
            cards: vec![card(2)],
            expires: new_deadline,
        };
        assert_eq!(slot.visible_cards(old_deadline).unwrap()[0].number, 2);
        assert!(slot.visible_cards(new_deadline).is_none());
    }

    #[test]
    fn selective_removal_preserves_other_cards_and_original_deadline() {
        let now = Instant::now();
        let deadline = now + Duration::from_millis(500);
        let mut slot = HudSlot::Show {
            cards: vec![card(1), card(2)],
            expires: deadline,
        };
        slot.retain_displays(&[2]);
        assert_eq!(slot.visible_cards(now).unwrap(), &[card(2)]);
        assert!(slot.visible_cards(deadline).is_none());
        slot.retain_displays(&[]);
        assert!(slot.visible_cards(now).is_none());
    }

    #[test]
    fn hide_and_empty_cards_report_not_visible() {
        let now = Instant::now();
        assert!(HudSlot::Hide.visible_cards(now).is_none());
        let empty = HudSlot::Show {
            cards: vec![],
            expires: now + Duration::from_millis(500),
        };
        assert!(empty.visible_cards(now).is_none());
        let expired = HudSlot::Show {
            cards: vec![card(1)],
            expires: now,
        };
        assert!(expired.visible_cards(now).is_none());
    }
}

#[cfg(test)]
mod reconnect_tests {
    use super::super::*;

    #[test]
    fn replug_does_not_restore_a_pruned_flash() {
        let now = Instant::now();
        let mut slot = HudSlot::Show {
            cards: vec![PillCard {
                display_id: 2,
                number: 1,
                name: "one".into(),
                focused: true,
            }],
            expires: now + std::time::Duration::from_millis(500),
        };
        slot.retain_displays(&[]);
        slot.retain_displays(&[2]);
        assert!(slot.visible_cards(now).is_none());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod observer_tests {
    use super::super::imp::*;
    use super::super::*;
    use std::sync::Arc;

    #[test]
    fn stop_main_thread_drain_is_idempotent() {
        stop_main_thread_drain();
        stop_main_thread_drain();
    }

    #[test]
    fn drain_state_drop_removes_screen_observer() {
        objc2::rc::autoreleasepool(|_| {
            let sentinel = Arc::new(());
            let weak = Arc::downgrade(&sentinel);
            let observer = unsafe {
                let captured = Arc::clone(&sentinel);
                let block = block2::RcBlock::new(
                    move |_note: core::ptr::NonNull<objc2_foundation::NSNotification>| {
                        let _keep = &captured;
                    },
                );
                let name =
                    objc2_foundation::NSString::from_str("PengwmTestHudScreenObserverNotification");
                objc2_foundation::NSNotificationCenter::defaultCenter()
                    .addObserverForName_object_queue_usingBlock(Some(&name), None, None, &block)
            };
            drop(sentinel);
            assert_eq!(weak.strong_count(), 1);

            let state = DrainState {
                slot: Arc::new(Mutex::new(HudSlot::Hide)),
                panels: HudPanels::new(),
                applied: None,
                geometry: Vec::new(),
                expire_timer: None,
                screen_observer: Some(observer),
            };
            drop(state);
            assert_eq!(
                weak.strong_count(),
                0,
                "dropping DrainState must remove and release the notification observer"
            );
        });
    }
}
