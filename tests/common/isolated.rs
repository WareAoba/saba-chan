/// 실제 설정이나 앞선 실행의 설치 기록을 읽지 않도록 이 검사만 별도 프로세스와 빈 데이터 폴더에서 실행한다.
pub fn data_dir() -> Option<std::path::PathBuf> {
    const ROOT: &str = "SABA_ISOLATED_TEST_ROOT";
    if let Some(path) = std::env::var_os(ROOT) {
        let root = std::path::PathBuf::from(path);
        assert_eq!(saba_chan_updater_lib::constants::resolve_data_dir(), root.join("data"));
        assert!(!root.join("data").exists());
        return Some(root);
    }
    let tmp = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
        .env(ROOT, tmp.path())
        .env("SABA_DATA_DIR", tmp.path().join("data"))
        .env("TMP", tmp.path())
        .env("TEMP", tmp.path())
        .env("TMPDIR", tmp.path())
        .env_remove("SABA_MODULES_PATH")
        .env_remove("SABA_EXTENSIONS_DIR")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    None
}
