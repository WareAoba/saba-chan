//! 데몬 단일 인스턴스 보장 (instance_lock) — 실제 바이너리 두 개를 띄워 확인한다.

mod common;

use common::daemon::{command, Daemon};
use std::process::Stdio;
use tokio::time::{timeout, Duration};

#[tokio::test]
async fn second_daemon_exits_without_touching_running_one() {
    // 읽지 않는 파이프는 로그가 쌓이면 데몬을 멈추게 하므로 첫 데몬의 stderr는 버린다
    let mut first = Daemon::start(Stdio::null(), Stdio::null()).await;
    let dir = first.data.path();
    let owner = saba_core::instance_lock::read_owner(&dir.join("daemon.lock")).expect("first daemon took the lock");
    assert_eq!(Some(owner.pid), first.child.id());

    let second = timeout(Duration::from_secs(15), command(dir, common::free_port()).output())
        .await
        .expect("second daemon did not stop")
        .expect("wait second daemon");
    assert_eq!(second.status.code(), Some(2), "second daemon must exit with code 2");
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("already running"),
        "stderr should explain why: {}",
        String::from_utf8_lossy(&second.stderr)
    );

    // 두 번째 데몬이 토큰을 덮어쓰지 않았어야 한다
    let token_after = std::fs::read_to_string(dir.join(".ipc_token")).unwrap();
    assert_eq!(first.token, token_after);
    assert!(
        first.child.try_wait().unwrap().is_none(),
        "first daemon must keep running"
    );
    first.shutdown().await;
}
