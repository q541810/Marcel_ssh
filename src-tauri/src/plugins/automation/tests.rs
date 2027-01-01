use super::*;
use AutomationEvent::{Connected, Disconnected, FilesChanged};

#[tokio::test(start_paused = true)]
async fn timers_do_not_run_on_registration_or_catch_up_after_sleep() {
    let now = Instant::now();
    let mut timer = Timer::new(3, now);
    assert!(!timer.tick(now));
    assert!(!timer.tick(now + Duration::from_millis(2999)));
    assert!(timer.tick(now + Duration::from_secs(3)));
    assert!(!timer.tick(now + Duration::from_secs(3)));
    let resumed = now + Duration::from_secs(200);
    assert!(!timer.tick(resumed));
    assert_eq!(timer.next, resumed + Duration::from_secs(3));
    assert!(timer.tick(resumed + Duration::from_millis(3020)));
}

#[test]
fn burst_events_are_bounded_ordered_and_not_handed_to_a_new_revision() {
    let signals = Signals::default();
    assert!(signals.start());
    assert!(!signals.start());
    assert!(matches!(signals.take(), Signal::Refresh));
    for _ in 0..100 {
        signals.push(Connected);
        signals.push(FilesChanged);
        signals.push(Disconnected);
        signals.push(AutomationEvent::Timer);
    }
    signals.push(Connected);
    assert!(matches!(signals.take(), Signal::Events(got)
        if got == VecDeque::from([(FilesChanged, 299), (Disconnected, 300), (Connected, 301)])));
    assert!(matches!(signals.take(), Signal::Events(got) if got.is_empty()));
    signals.push(FilesChanged);
    signals.changed();
    signals.push(Disconnected);
    assert!(matches!(signals.take(), Signal::Refresh));
    assert!(
        matches!(signals.take(), Signal::Events(got) if got == VecDeque::from([(Disconnected, 303)]))
    );
    assert!(matches!(signals.take(), Signal::Events(got) if got.is_empty()));
    signals.push(Connected);
    signals.stop();
    assert!(matches!(signals.take(), Signal::Stop));
}

#[test]
fn refresh_uses_the_same_bounded_queue_without_replaying_old_events_to_a_new_revision() {
    let signals = Signals::default();
    signals.start();
    signals.arm_job().unwrap();
    signals.push(Connected);
    signals.changed();
    signals.push(Disconnected);
    assert!(matches!(signals.take(), Signal::Refresh));
    let Signal::Events(all) = signals.take() else {
        panic!("事件队列未交付")
    };
    assert_eq!(all, VecDeque::from([(Connected, 1), (Disconnected, 2)]));
    assert_eq!(signals.current_events(all), VecDeque::from([Disconnected]));
}

#[test]
fn environment_transitions_are_deduplicated_and_keepalive_does_not_fake_an_event() {
    use AutomationEvent::{Background, Foreground, NetworkOffline, NetworkOnline};
    let signals = Signals::default();
    signals.start();
    assert!(matches!(signals.take(), Signal::Refresh));
    signals.environment(false, false, false);
    signals.environment(false, true, false);
    signals.environment(false, true, false);
    assert!(
        matches!(signals.take(), Signal::Reconcile(env) if !env.foreground && env.keep_alive && !env.online)
    );
    assert!(
        matches!(signals.take(), Signal::Events(events) if events == VecDeque::from([(Background, 1), (NetworkOffline, 2)]))
    );
    signals.environment(true, false, true);
    signals.environment(true, false, true);
    assert!(matches!(signals.take(), Signal::Reconcile(_)));
    assert!(
        matches!(signals.take(), Signal::Events(events) if events == VecDeque::from([(Foreground, 3), (NetworkOnline, 4)]))
    );
}

#[tokio::test]
async fn a_new_device_needs_no_database_or_keychain_access() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    assert!(host.registry.automation_snapshot().unwrap().is_empty());
    let task = tokio::spawn(host.clone().run_automations());
    host.notify_automation(Connected);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !host.registry.automations.pending.lock().started {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    host.clone().run_automations().await;
    host.shutdown();
    task.await.unwrap();
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[tokio::test(start_paused = true)]
async fn serializes_per_plugin_and_coalesces_latest_pending_state() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut schedule = Schedule::default();
    let target = Target {
        id: "demo".into(),
        revision: "first".into(),
    };
    let now = Instant::now();
    for (id, event) in [
        ("connect", Connected),
        ("disconnect", Disconnected),
        ("heartbeat", AutomationEvent::Timer),
    ] {
        let key = Key {
            target: target.clone(),
            entry: id.into(),
        };
        schedule.subscriptions.insert(
            key,
            Subscription {
                event,
                timer: (event == AutomationEvent::Timer).then(|| Timer::new(1, now)),
            },
        );
    }
    assert_eq!(
        schedule.enqueue(VecDeque::from([Connected]), now),
        Some(now + Duration::from_secs(1))
    );
    schedule.dispatch(&host);
    assert_eq!(schedule.jobs.len(), 1);
    for _ in 0..100 {
        schedule.enqueue(VecDeque::from([Disconnected, Connected]), now);
        schedule.dispatch(&host);
    }
    assert_eq!(schedule.jobs.len(), 1);
    assert_eq!(schedule.queue.len(), 2);
    assert_eq!(schedule.queue[0].event, Disconnected);
    assert_eq!(schedule.queue[1].event, Connected);
    schedule.enqueue(VecDeque::new(), now + Duration::from_secs(1));
    assert_eq!(schedule.queue.len(), 3);
    schedule.enqueue(VecDeque::new(), now + Duration::from_secs(30));
    assert_eq!(schedule.queue.len(), 2);
    schedule.replace(vec![], now + Duration::from_secs(31));
    assert!(schedule.queue.is_empty());
    assert!(schedule
        .enqueue(VecDeque::new(), now + Duration::from_secs(32))
        .is_none());
}
