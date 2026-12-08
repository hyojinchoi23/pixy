use std::time::Duration;

use pixy_core::utils::{
    platform::HostPlatform,
    shell::{DetachedChildTracker, KillSignal, kill_process_tree},
};

use super::shell_support::{Call, FakeControl, environment};

#[test]
fn stops_the_macos_process_group_before_killing_it_without_resuming_it() {
    let control = FakeControl::new(|_| false);
    kill_process_tree(1234, HostPlatform::Darwin, &environment(&[]), &control);
    assert_eq!(
        control.calls(),
        [
            Call::Group(1234, KillSignal::Stop),
            Call::Group(1234, KillSignal::Kill)
        ]
    );
}

#[test]
fn still_kills_the_group_when_stopping_fails() {
    let control = FakeControl::new(|call| matches!(call, Call::Group(_, KillSignal::Stop)));
    kill_process_tree(1234, HostPlatform::Darwin, &environment(&[]), &control);
    assert_eq!(
        control.calls(),
        [
            Call::Group(1234, KillSignal::Stop),
            Call::Group(1234, KillSignal::Kill)
        ]
    );
}

#[test]
fn falls_back_to_killing_the_shell_when_the_group_kill_fails() {
    let control = FakeControl::new(|call| matches!(call, Call::Group(_, KillSignal::Kill)));
    kill_process_tree(1234, HostPlatform::Darwin, &environment(&[]), &control);
    assert_eq!(
        control.calls(),
        [
            Call::Group(1234, KillSignal::Stop),
            Call::Group(1234, KillSignal::Kill),
            Call::Process(1234, KillSignal::Kill),
        ]
    );
}

#[test]
fn tolerates_failure_of_both_group_signals_and_the_fallback() {
    let control = FakeControl::new(|_| true);
    kill_process_tree(1234, HostPlatform::Darwin, &environment(&[]), &control);
    assert_eq!(
        control.calls(),
        [
            Call::Group(1234, KillSignal::Stop),
            Call::Group(1234, KillSignal::Kill),
            Call::Process(1234, KillSignal::Kill),
        ]
    );
}

#[test]
fn keeps_linux_group_termination_unchanged() {
    let control = FakeControl::new(|_| false);
    kill_process_tree(1234, HostPlatform::Linux, &environment(&[]), &control);
    assert_eq!(control.calls(), [Call::Group(1234, KillSignal::Kill)]);
}

#[test]
fn waits_for_one_taskkill_of_all_tracked_trees_on_windows() {
    let control = FakeControl::new(|_| false);
    let tracker = DetachedChildTracker::default();
    tracker.track(1234);
    tracker.track(5678);
    tracker.kill_all(HostPlatform::Win32, &environment(&[]), &control);
    let calls = control.calls();
    assert_eq!(calls.len(), 1);
    let Call::RunTaskkill(path, args, timeout) = &calls[0] else {
        panic!("taskkill should run synchronously: {calls:?}");
    };
    assert!(path.ends_with("taskkill.exe"));
    assert_eq!(args, &["/F", "/T", "/PID", "1234", "/PID", "5678"]);
    assert_eq!(*timeout, Duration::from_millis(2000));
    tracker.kill_all(HostPlatform::Win32, &environment(&[]), &control);
    assert_eq!(control.calls().len(), 1);
}

#[test]
fn kills_each_tracked_process_group_on_posix() {
    let control = FakeControl::new(|_| false);
    let tracker = DetachedChildTracker::default();
    tracker.track(1234);
    tracker.kill_all(HostPlatform::Linux, &environment(&[]), &control);
    assert_eq!(control.calls(), [Call::Group(1234, KillSignal::Kill)]);
}

#[test]
fn uses_system32_taskkill_and_consumes_its_spawn_error() {
    for (system_root, expected_root) in [
        (Some("D:\\CustomWindows"), "D:\\CustomWindows"),
        (None, "C:\\Windows"),
        (Some(""), "C:\\Windows"),
    ] {
        let variables: Vec<(&str, &str)> = system_root
            .map(|root| ("SystemRoot", root))
            .into_iter()
            .collect();
        let control = FakeControl::new(|_| true);
        kill_process_tree(
            1234,
            HostPlatform::Win32,
            &environment(&variables),
            &control,
        );
        assert_eq!(
            control.calls(),
            [Call::SpawnTaskkill(
                format!("{expected_root}\\System32\\taskkill.exe"),
                vec!["/F".into(), "/T".into(), "/PID".into(), "1234".into()]
            )]
        );
    }
}
