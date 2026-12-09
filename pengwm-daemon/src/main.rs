use std::sync::{Arc, Mutex};

use clap::Parser;
use pengwm_core::command::Command;
use pengwm_core::ipc::send_command;
use pengwm_daemon::config;
use pengwm_daemon::ipc_server;
use pengwm_daemon::key_dispatch::KeyDispatcher;

mod cli;

fn main() {
    let cli = cli::Cli::parse();

    match cli.command {
        None | Some(cli::CliCommand::Daemon) => daemon_main(),
        Some(cli::CliCommand::Update { yes }) => cli::update_main(yes),
        Some(cli::CliCommand::ClearSession) => {
            let p = pengwm_daemon::state::session::session_file_path();
            match std::fs::remove_file(&p) {
                Ok(_) => println!("Cleared session file {}", p.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    println!("No session file at {}", p.display())
                }
                Err(e) => {
                    eprintln!("Failed to clear session file {}: {}", p.display(), e);
                    std::process::exit(1);
                }
            }
        }
        Some(cmd) => {
            let command: Command = cmd.into();
            match send_command(&command) {
                Ok(response) => print!("{response}"),
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_main {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSApplicationDidFinishLaunchingNotification,
        NSEvent, NSEventModifierFlags, NSEventType,
    };
    use objc2_foundation::{
        NSNotificationCenter, NSPoint, NSRunLoop, NSRunLoopCommonModes, NSTimer,
    };
    use pengwm_core::command::{BarMessage, BarState, Command};
    use pengwm_daemon::config::Settings;
    use pengwm_daemon::event_loop::{DaemonEvent, EventLoop};
    use pengwm_daemon::ipc_server;
    use pengwm_daemon::key_dispatch::KeyDispatcher;
    use pengwm_daemon::macos;
    use pengwm_daemon::macos::hud::{self, HudSlot, HudSlotRef};
    use pengwm_daemon::ui::{self, UiEvent, UiHandle};
    use pengwm_daemon::update_check::UpdateState;

    const DRAIN_INTERVAL_SECS: f64 = 0.05;
    const TRUST_POLL_INTERVAL_SECS: f64 = 1.0;

    static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

    struct PendingActivation {
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        ui: UiHandle,
        event_tx_slot: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
    }

    /// Field order is drop order: unregister all event producers before
    /// tearing down `event_loop` (matching `DaemonRuntime::shutdown`).
    struct ActivatedDaemon {
        display_hotplug: macos::cg_display::DisplayHotplugGuard,
        workspace_observer: macos::ns_workspace::WorkspaceObserverGuard,
        click_tap: Option<macos::event_tap::ClickTap>,
        event_tap: Option<macos::event_tap::EventTap>,
        event_loop: EventLoop,
    }

    struct DaemonRuntime {
        event_loop: Option<EventLoop>,
        event_tap: Option<macos::event_tap::EventTap>,
        click_tap: Option<macos::event_tap::ClickTap>,
        workspace_observer: Option<macos::ns_workspace::WorkspaceObserverGuard>,
        display_hotplug: Option<macos::cg_display::DisplayHotplugGuard>,
        drain_timer: Option<Retained<NSTimer>>,
        trust_timer: Option<Retained<NSTimer>>,
        pending: Option<PendingActivation>,
        quit_requested: Arc<AtomicBool>,
        stopping: bool,
    }

    impl DaemonRuntime {
        fn shutdown(&mut self, mtm: MainThreadMarker) {
            self.stopping = true;
            if let Some(t) = self.trust_timer.take() {
                t.invalidate();
            }
            if let Some(t) = self.drain_timer.take() {
                t.invalidate();
            }
            self.pending = None;
            self.display_hotplug = None;
            self.workspace_observer = None;
            self.click_tap = None;
            self.event_tap = None;
            self.event_loop = None;
            hud::stop_main_thread_drain();
            stop_ns_application(mtm);
        }
    }

    thread_local! {
        static DAEMON_LOOP: RefCell<Option<DaemonRuntime>> = const { RefCell::new(None) };
    }

    extern "C" fn wake_trampoline(_context: *mut core::ffi::c_void) {
        WAKE_PENDING.store(false, Ordering::SeqCst);
        step_daemon_loop();
    }

    pub fn wake_main_loop() {
        if !WAKE_PENDING.swap(true, Ordering::SeqCst) {
            macos::cf::dispatch_main_async(wake_trampoline);
        }
    }

    fn request_stop_main_loop() {
        DAEMON_LOOP.with(|cell| {
            if let Ok(borrow) = cell.try_borrow() {
                if let Some(rt) = borrow.as_ref() {
                    rt.quit_requested.store(true, Ordering::SeqCst);
                }
            }
        });
        wake_main_loop();
    }

    fn stop_ns_application(mtm: MainThreadMarker) {
        let app = NSApplication::sharedApplication(mtm);
        app.stop(None);
        // `NSApplication.stop:` is checked only after an event is dequeued;
        // post a dummy ApplicationDefined event so `app.run()` returns at once.
        if let Some(event) =
            NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::ApplicationDefined,
                NSPoint::new(0.0, 0.0),
                NSEventModifierFlags::empty(),
                0.0,
                0,
                None,
                0,
                0,
                0,
            )
        {
            app.postEvent_atStart(&event, true);
        }
    }

    /// Shared daemon activation pipeline used by both UI mode and Headless mode.
    fn activate_daemon(
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        ui: UiHandle,
        event_tx_slot: &Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
        quit_requested: Option<&AtomicBool>,
    ) -> Option<ActivatedDaemon> {
        // Bound every AX request before the first one is issued: a wedged
        // app must never stall the run loop that serves keybinds.
        macos::ax_element::set_global_messaging_timeout(macos::ax_element::MESSAGING_TIMEOUT_SECS);

        let (tx, rx) = EventLoop::channel();
        *event_tx_slot.lock().unwrap() = Some(tx.clone());

        eprintln!("Attaching app lifecycle observers…");
        let workspace_observer = macos::ns_workspace::observe(tx.clone());

        eprintln!("Initializing event loop and state…");
        let (mut event_loop, tx) =
            EventLoop::new_with_ui_channel(settings, Arc::clone(&dispatcher), ui, rx, tx);

        if quit_requested.is_some_and(|q| q.load(Ordering::SeqCst)) {
            return None;
        }

        eprintln!("Starting global keybind tap…");
        let event_tap = macos::event_tap::start(tx.clone(), Arc::clone(&dispatcher));
        let click_tap = macos::event_tap::start_click_observer(tx.clone());

        eprintln!("Registering display hotplug callback…");
        let display_hotplug = macos::cg_display::register_hotplug_callback(tx.clone());

        eprintln!("Starting IPC server…");
        if let Some(ipc) = ipc_server::IpcServer::start_on_run_loop(tx) {
            event_loop.attach_ipc_server(ipc);
        }

        Some(ActivatedDaemon {
            event_loop,
            event_tap,
            click_tap,
            workspace_observer,
            display_hotplug,
        })
    }

    fn activate_into_runtime(rt: &mut DaemonRuntime) {
        let Some(pending) = rt.pending.take() else {
            return;
        };

        let Some(activated) = activate_daemon(
            pending.settings,
            pending.dispatcher,
            pending.ui,
            &pending.event_tx_slot,
            None,
        ) else {
            return;
        };

        rt.event_loop = Some(activated.event_loop);
        rt.event_tap = activated.event_tap;
        rt.click_tap = activated.click_tap;
        rt.workspace_observer = Some(activated.workspace_observer);
        rt.display_hotplug = Some(activated.display_hotplug);

        let block = RcBlock::new(|_timer: core::ptr::NonNull<NSTimer>| {
            step_daemon_loop();
        });
        let timer = unsafe {
            let timer =
                NSTimer::timerWithTimeInterval_repeats_block(DRAIN_INTERVAL_SECS, true, &block);
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            timer
        };
        rt.drain_timer = Some(timer);

        eprintln!("PengWM daemon ready (pid {})", std::process::id());
        wake_main_loop();
    }

    fn step_daemon_loop() {
        objc2::rc::autoreleasepool(|_| {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            macos::menubar::tick_update_check();
            DAEMON_LOOP.with(|cell| {
                let Ok(mut borrow) = cell.try_borrow_mut() else {
                    return;
                };
                let Some(rt) = borrow.as_mut() else {
                    return;
                };
                if rt.stopping {
                    return;
                }
                if rt.quit_requested.load(Ordering::SeqCst) {
                    rt.shutdown(mtm);
                    return;
                }
                if let Some(ref mut el) = rt.event_loop {
                    if !el.drain_and_tick() {
                        rt.shutdown(mtm);
                    }
                }
            });
        });
    }

    fn poll_accessibility_trust() {
        objc2::rc::autoreleasepool(|_| {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            macos::menubar::tick_update_check();
            pengwm_daemon::child_reaper::reap_exited();
            DAEMON_LOOP.with(|cell| {
                let Ok(mut borrow) = cell.try_borrow_mut() else {
                    return;
                };
                let Some(rt) = borrow.as_mut() else {
                    return;
                };
                if rt.stopping {
                    return;
                }
                if rt.quit_requested.load(Ordering::SeqCst) {
                    rt.shutdown(mtm);
                    return;
                }
                if macos::ax_element::is_process_trusted() {
                    if let Some(t) = rt.trust_timer.take() {
                        t.invalidate();
                    }
                    eprintln!("\n✓ Permission granted. Starting PengWM…");
                    activate_into_runtime(rt);
                }
            });
        });
    }

    fn install_signal_handlers(
        event_tx_slot: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>>,
        quit_requested: Arc<AtomicBool>,
        wake_fn: fn(),
    ) -> Vec<macos::cf::SignalSource> {
        // Ctrl-C / SIGTERM via zero-thread GCD signal sources on `_dispatch_main_q`:
        // route through Command::Quit when active so the session saves, or flip
        // `quit_requested` while waiting on Accessibility.
        let mut sources = Vec::with_capacity(2);
        for sig in [libc::SIGINT, libc::SIGTERM] {
            let slot = Arc::clone(&event_tx_slot);
            let quit = Arc::clone(&quit_requested);
            if let Some(source) = macos::cf::SignalSource::new(sig, move || {
                log::info!("Signal {} received — requesting quit", sig);
                let tx_opt = {
                    let guard = slot.lock().unwrap();
                    if let Some(tx) = guard.as_ref() {
                        Some(tx.clone())
                    } else {
                        quit.store(true, Ordering::SeqCst);
                        None
                    }
                };
                if let Some(tx) = tx_opt {
                    if tx
                        .try_send(DaemonEvent::Command(Command::Quit, None))
                        .is_err()
                    {
                        quit.store(true, Ordering::SeqCst);
                    }
                }
                wake_fn();
            }) {
                sources.push(source);
            }
        }
        sources
    }

    /// Run PengWM in Headless mode (`!menubar.enabled && !pill_enabled` at startup),
    /// skipping `NSApplication.run()`, `menubar`, and `hud` to stay at the
    /// `CFRunLoopRunInMode` memory floor (ADR-0012).
    pub fn run_headless(settings: Settings, dispatcher: Arc<Mutex<KeyDispatcher>>) {
        let mtm = MainThreadMarker::new().expect("daemon_main must run on the main thread");
        let (event_tx_slot, quit_requested, _signal_sources) = objc2::rc::autoreleasepool(|_| {
            let app = NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            let center = NSNotificationCenter::defaultCenter();
            unsafe {
                center.postNotificationName_object(
                    NSApplicationDidFinishLaunchingNotification,
                    Some(&app),
                );
            }

            macos::cf::install_main_run_loop_waker();
            ui::set_wake_hook(macos::cf::wake_main_run_loop);

            let event_tx_slot: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>> =
                Arc::new(Mutex::new(None));
            let quit_requested = Arc::new(AtomicBool::new(false));
            let signal_sources = install_signal_handlers(
                Arc::clone(&event_tx_slot),
                Arc::clone(&quit_requested),
                macos::cf::wake_main_run_loop,
            );
            (event_tx_slot, quit_requested, signal_sources)
        });

        if !macos::ax_element::is_process_trusted() {
            eprintln!("PengWM needs Accessibility permissions to control windows.");
            eprintln!("Opening System Settings…\n");
            objc2::rc::autoreleasepool(|_| {
                macos::ax_element::request_trusted_access();
            });
            eprintln!("Grant permission in: System Settings → Privacy & Security → Accessibility");
            eprintln!("Waiting for Accessibility permission…");

            let mut last_poll = Instant::now();
            loop {
                let done = objc2::rc::autoreleasepool(|_| {
                    if quit_requested.load(Ordering::SeqCst) {
                        return Some(true);
                    }
                    if last_poll.elapsed() >= Duration::from_secs(1) {
                        last_poll = Instant::now();
                        pengwm_daemon::child_reaper::reap_exited();
                        if macos::ax_element::is_process_trusted() {
                            eprintln!("\n✓ Permission granted. Starting PengWM…");
                            return Some(false);
                        }
                    }
                    let remaining = Duration::from_secs(1).saturating_sub(last_poll.elapsed());
                    macos::cf::run_loop_pump(remaining.as_secs_f64().max(0.01));
                    None
                });
                match done {
                    Some(true) => return,
                    Some(false) => break,
                    None => {}
                }
            }
        }

        if quit_requested.load(Ordering::SeqCst) {
            return;
        }

        let Some(mut activated) = objc2::rc::autoreleasepool(|_| {
            activate_daemon(
                settings,
                dispatcher,
                UiHandle::headless(),
                &event_tx_slot,
                Some(&quit_requested),
            )
        }) else {
            return;
        };

        eprintln!("PengWM daemon ready (headless, pid {})", std::process::id());
        while !quit_requested.load(Ordering::SeqCst)
            && objc2::rc::autoreleasepool(|_| activated.event_loop.pump())
        {}
    }

    pub fn run_ui(settings: Settings, dispatcher: Arc<Mutex<KeyDispatcher>>) {
        let mtm = MainThreadMarker::new().expect("daemon_main must run on the main thread");
        let (app, _signal_sources) = objc2::rc::autoreleasepool(|_| {
            let app = NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

            let hud_slot: HudSlotRef = Arc::new(Mutex::new(HudSlot::Hide));
            let bar_state: Arc<Mutex<Option<Arc<BarState>>>> = Arc::new(Mutex::new(None));
            let update_state: UpdateState = Arc::new(Mutex::new(None));
            let event_tx_slot: Arc<Mutex<Option<mpsc::SyncSender<DaemonEvent>>>> =
                Arc::new(Mutex::new(None));
            let quit_requested = Arc::new(AtomicBool::new(false));

            hud::start_main_thread_drain(Arc::clone(&hud_slot));
            macos::menubar::init(
                mtm,
                Arc::clone(&bar_state),
                Arc::clone(&update_state),
                Arc::clone(&event_tx_slot),
                settings.menubar.enabled,
                wake_main_loop,
                request_stop_main_loop,
            );
            ui::set_wake_hook(wake_main_loop);

            let ui_bar_state = Arc::clone(&bar_state);
            let ui_hud_slot = Arc::clone(&hud_slot);
            let ui = UiHandle::from_callback(Arc::new(move |event| match event {
                UiEvent::Bar(BarMessage::State(s)) => {
                    let next = Arc::new(s);
                    let prev = ui_bar_state.lock().unwrap().replace(next);
                    drop(prev);
                }
                UiEvent::Bar(BarMessage::Pill { cards, duration_ms }) => {
                    *ui_hud_slot.lock().unwrap() = HudSlot::Show {
                        cards,
                        expires: Instant::now() + Duration::from_millis(duration_ms.max(1)),
                    };
                    hud::notify_main_thread();
                }
                UiEvent::Bar(BarMessage::PillRetain { display_ids }) => {
                    ui_hud_slot.lock().unwrap().retain_displays(&display_ids);
                    hud::notify_main_thread();
                }
                UiEvent::Bar(BarMessage::PillHide) => {
                    *ui_hud_slot.lock().unwrap() = HudSlot::Hide;
                    hud::notify_main_thread();
                }
                UiEvent::SetMenubarEnabled(enabled) => {
                    macos::menubar::set_enabled(enabled);
                }
            }));

            let signal_sources = install_signal_handlers(
                Arc::clone(&event_tx_slot),
                Arc::clone(&quit_requested),
                wake_main_loop,
            );

            let mut rt = DaemonRuntime {
                event_loop: None,
                event_tap: None,
                click_tap: None,
                workspace_observer: None,
                display_hotplug: None,
                drain_timer: None,
                trust_timer: None,
                pending: Some(PendingActivation {
                    settings,
                    dispatcher,
                    ui,
                    event_tx_slot,
                }),
                quit_requested,
                stopping: false,
            };

            if macos::ax_element::is_process_trusted() {
                activate_into_runtime(&mut rt);
            } else {
                eprintln!("PengWM needs Accessibility permissions to control windows.");
                eprintln!("Opening System Settings…\n");
                macos::ax_element::request_trusted_access();

                let block = RcBlock::new(|_timer: core::ptr::NonNull<NSTimer>| {
                    poll_accessibility_trust();
                });
                let trust_timer = unsafe {
                    let timer = NSTimer::timerWithTimeInterval_repeats_block(
                        TRUST_POLL_INTERVAL_SECS,
                        true,
                        &block,
                    );
                    NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                    timer
                };
                rt.trust_timer = Some(trust_timer);
            }

            DAEMON_LOOP.with(|cell| {
                *cell.borrow_mut() = Some(rt);
            });

            (app, signal_sources)
        });

        app.run();

        objc2::rc::autoreleasepool(|_| {
            let runtime = DAEMON_LOOP.with(|cell| cell.borrow_mut().take());
            if let Some(mut rt) = runtime {
                if !rt.stopping {
                    rt.shutdown(mtm);
                }
            }
        });
    }
}

#[cfg(not(target_os = "macos"))]
mod non_macos_signal {
    use std::sync::atomic::{AtomicBool, Ordering};

    pub static QUIT_SIGNAL: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_signal(_sig: libc::c_int) {
        QUIT_SIGNAL.store(true, Ordering::SeqCst);
    }

    pub fn install() {
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle_signal as *const () as usize;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART;
            libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        }
    }
}

fn init_logger() {
    env_logger::Builder::from_default_env()
        .format(|buf, record| {
            use std::io::Write;
            let mut t: libc::time_t = 0;
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            unsafe {
                libc::time(&mut t);
                libc::localtime_r(&t, &mut tm);
            }
            let module = record.module_path().unwrap_or(record.target());
            writeln!(
                buf,
                "[{:02}:{:02}:{:02} {} {}] {}",
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec,
                record.level(),
                module,
                record.args()
            )
        })
        .init();
}

fn daemon_main() {
    init_logger();

    // Single-instance guard, before everything (including the Accessibility
    // prompt): a second daemon — opened from Spotlight, relaunched by hand,
    // or raced by launchd — used to silently steal the IPC socket from the
    // first and both tiled at once. Exit 0 so KeepAlive doesn't resurrect
    // the loser (SuccessfulExit=false restarts only on nonzero).
    if ipc_server::daemon_already_running() {
        eprintln!(
            "error: another pengwm daemon is already running (it answers on {}).",
            pengwm_core::ipc::COMMAND_SOCKET_PATH
        );
        eprintln!("Stop it first: pengwm quit");
        std::process::exit(0);
    }

    // One-copy guard. See location.rs for why (two daemons — installed +
    // dev checkout — once fought over the IPC socket). Enforced before the
    // Accessibility check so a bare dev run fails fast and quiet.
    pengwm_daemon::location::enforce_installed_location();

    // One decode for both halves; recovery policy and logging live in
    // `config::loader::resolve` (never quietly default).
    let (settings, keybind_config) = config::loader::resolve();
    let dispatcher = Arc::new(Mutex::new(KeyDispatcher::from_settings(
        &settings,
        keybind_config,
    )));

    #[cfg(target_os = "macos")]
    {
        match pengwm_daemon::ui::RuntimeMode::from_settings(&settings) {
            pengwm_daemon::ui::RuntimeMode::Ui => macos_main::run_ui(settings, dispatcher),
            pengwm_daemon::ui::RuntimeMode::Headless => {
                macos_main::run_headless(settings, dispatcher);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let (mut event_loop, tx) = pengwm_daemon::event_loop::EventLoop::new_with_ui(
            settings,
            dispatcher,
            pengwm_daemon::ui::UiHandle::noop(),
        );
        non_macos_signal::install();
        event_loop.set_quit_flag(&non_macos_signal::QUIT_SIGNAL);
        std::thread::spawn(move || {
            ipc_server::start_ipc_server(tx);
        });
        event_loop.run_sync();
    }

    // Quit stays quit: deregister the LaunchAgent job so launchd cannot
    // respawn us after this clean exit. See `launchd::` for why the plist's
    // KeepAlive alone cannot express this (respawns even after exit 0).
    pengwm_daemon::launchd::remove_agent_job();
}
