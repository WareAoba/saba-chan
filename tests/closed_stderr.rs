//! GUI가 띄운 데몬은 stderr가 GUI의 파이프다. GUI가 먼저 죽어 파이프가 닫혀도 데몬은 로그를 쓰다 죽지 않아야 한다.

mod common;

use common::daemon::Daemon;
use std::process::Stdio;

#[tokio::test]
async fn a_daemon_keeps_serving_after_its_parent_closes_the_log_pipe() {
    let mut daemon = Daemon::start(Stdio::piped(), Stdio::piped()).await;

    // 부모(GUI)가 사라진 것처럼 파이프의 읽는 쪽을 닫는다
    drop(daemon.child.stdout.take());
    drop(daemon.child.stderr.take());

    // 경고를 남기는 요청(토큰 없음)과 정보 로그를 남기는 요청(클라이언트 등록) 모두 답해야 한다
    let unauthorized = daemon
        .http
        .get(format!("{}/api/servers", daemon.url))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);
    for _ in 0..3 {
        let response = daemon
            .http
            .post(format!("{}/api/client/register", daemon.url))
            .header("X-Saba-Token", &daemon.token)
            .json(&serde_json::json!({"kind": "gui"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
    }
    assert!(daemon.child.try_wait().unwrap().is_none(), "daemon must keep running");

    let log = std::fs::read_to_string(daemon.data.path().join("logs/daemon.log")).unwrap();
    assert!(
        log.contains("[Heartbeat] Active clients"),
        "the daemon log file should keep the lines: {log}"
    );
    daemon.shutdown().await;
}
