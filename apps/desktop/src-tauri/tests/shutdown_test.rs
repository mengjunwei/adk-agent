use std::thread;
use std::time::Duration;

use adk_desktop_lib::shutdown::{DESKTOP_SHUTDOWN_TIMEOUT, wait_thread_exit};

#[test]
fn timeout_is_ten_seconds() {
    assert_eq!(DESKTOP_SHUTDOWN_TIMEOUT, Duration::from_secs(10));
}

#[test]
fn wait_thread_exit_true_when_task_finishes() {
    let join = thread::spawn(|| Ok(()));
    thread::sleep(Duration::from_millis(50));
    assert!(wait_thread_exit(&join, Duration::from_secs(1)));
}

#[test]
fn wait_thread_exit_false_on_timeout() {
    let join = thread::spawn(|| {
        thread::sleep(Duration::from_secs(5));
        Ok(())
    });
    assert!(!wait_thread_exit(&join, Duration::from_millis(150)));
}
