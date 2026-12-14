use super::*;

#[test]
fn process_identifier_constant() {
    assert_eq!(
        NSApplicationProcessIdentifier,
        "NSApplicationProcessIdentifier"
    );
}

#[test]
fn observe_function_signature() {
    fn _type_check(_f: fn(mpsc::SyncSender<DaemonEvent>) -> WorkspaceObserverGuard) {}
    _type_check(observe);
}

#[test]
fn observe_guard_unregisters_observers_and_drops_sender() {
    objc2::rc::autoreleasepool(|_| {
        let (tx, rx) = mpsc::sync_channel(4);
        let guard = observe(tx);
        assert_eq!(guard.observers.len(), 7);
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(guard);
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    });
}

#[test]
fn lifecycle_notifications_deliver_without_an_application_event_loop() {
    objc2::rc::autoreleasepool(|_| {
        // Private center so synthetic events cannot reach other tests' observers.
        let center = NSNotificationCenter::new();
        let (tx, rx) = mpsc::sync_channel(2);
        let tx = Arc::new(tx);
        let app = NSRunningApplication::currentApplication();
        let pid = app.processIdentifier();
        unsafe {
            let key = ProtocolObject::from_ref(NSWorkspaceApplicationKey);
            let info = objc2_foundation::NSDictionary::dictionaryWithObject_forKey(
                app.as_ref() as &objc2::runtime::AnyObject,
                key,
            );
            for (make_event, name) in [
                (
                    DaemonEvent::AppLaunched as fn(i32) -> DaemonEvent,
                    NSWorkspaceDidLaunchApplicationNotification,
                ),
                (
                    DaemonEvent::AppTerminated as fn(i32) -> DaemonEvent,
                    NSWorkspaceDidTerminateApplicationNotification,
                ),
            ] {
                let token = add_app_observer(&center, Arc::clone(&tx), name, make_event);
                center.postNotificationName_object_userInfo(name, None, Some(&info));
                center.removeObserver(token.as_ref());
            }
        }
        assert!(matches!(rx.try_recv(), Ok(DaemonEvent::AppLaunched(p)) if p == pid));
        assert!(matches!(rx.try_recv(), Ok(DaemonEvent::AppTerminated(p)) if p == pid));
    });
}

#[test]
fn extract_pid_reads_ns_workspace_application_key() {
    objc2::rc::autoreleasepool(|_| {
        use objc2_foundation::NSDictionary;
        let app = NSRunningApplication::currentApplication();
        let expected_pid = app.processIdentifier();
        let user_info: Retained<NSDictionary> = unsafe {
            let obj: &objc2::runtime::AnyObject =
                &*(&*app as *const NSRunningApplication as *const objc2::runtime::AnyObject);
            let key = objc2::runtime::ProtocolObject::from_ref(NSWorkspaceApplicationKey);
            NSDictionary::dictionaryWithObject_forKey(obj, key)
        };
        let notif = unsafe {
            NSNotification::notificationWithName_object_userInfo(
                NSWorkspaceDidActivateApplicationNotification,
                None,
                Some(&user_info),
            )
        };
        assert_eq!(extract_pid(&notif), Some(expected_pid));
    });
}

#[test]
fn extract_pid_reads_legacy_ns_application_process_identifier() {
    objc2::rc::autoreleasepool(|_| {
        use objc2_foundation::NSDictionary;
        let num = NSNumber::new_i32(4321);
        let key = NSString::from_str(NSApplicationProcessIdentifier);
        let user_info: Retained<NSDictionary> = unsafe {
            let obj: &objc2::runtime::AnyObject =
                &*(&*num as *const NSNumber as *const objc2::runtime::AnyObject);
            let key_proto = objc2::runtime::ProtocolObject::from_ref(&*key);
            NSDictionary::dictionaryWithObject_forKey(obj, key_proto)
        };
        let notif = unsafe {
            NSNotification::notificationWithName_object_userInfo(
                NSWorkspaceDidActivateApplicationNotification,
                None,
                Some(&user_info),
            )
        };
        assert_eq!(extract_pid(&notif), Some(4321));
    });
}

#[test]
fn extract_pid_returns_none_when_key_missing_or_wrong_type() {
    objc2::rc::autoreleasepool(|_| {
        use objc2_foundation::NSDictionary;
        let notif_empty = unsafe {
            NSNotification::notificationWithName_object_userInfo(
                NSWorkspaceDidActivateApplicationNotification,
                None,
                None,
            )
        };
        assert_eq!(extract_pid(&notif_empty), None);

        let unrelated_val = NSString::from_str("not-a-pid");
        let wrong_key = NSString::from_str(NSApplicationProcessIdentifier);
        let user_info: Retained<NSDictionary> = unsafe {
            let obj: &objc2::runtime::AnyObject =
                &*(&*unrelated_val as *const NSString as *const objc2::runtime::AnyObject);
            let key_proto = objc2::runtime::ProtocolObject::from_ref(&*wrong_key);
            NSDictionary::dictionaryWithObject_forKey(obj, key_proto)
        };
        let notif_wrong = unsafe {
            NSNotification::notificationWithName_object_userInfo(
                NSWorkspaceDidActivateApplicationNotification,
                None,
                Some(&user_info),
            )
        };
        assert_eq!(extract_pid(&notif_wrong), None);
    });
}

#[test]
fn event_ctors() {
    assert!(matches!(
        DaemonEvent::AppLaunched(42),
        DaemonEvent::AppLaunched(42)
    ));
    assert!(matches!(
        DaemonEvent::AppActivated(42),
        DaemonEvent::AppActivated(42)
    ));
    assert!(matches!(
        DaemonEvent::AppTerminated(42),
        DaemonEvent::AppTerminated(42)
    ));
}
