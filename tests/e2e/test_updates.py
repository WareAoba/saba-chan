"""L4 업데이트 확인·내려받기: 서명 검증, 변조·다운그레이드·해시 불일치 거부.

`--features mock-relay`로 빌드한 데몬이 필요하다 (공개 시험 키를 믿는 빌드). 위치: SABA_E2E_MOCK_CORE,
기본 target/e2e-mock/debug/saba-core. 적용은 같은 키를 믿는 설치기(SABA_E2E_MOCK_UPDATER, 기본 target/e2e-mock/debug/saba-chan-installer,
`cargo build -p saba-chan-installer --no-default-features --features mock-relay`)와 GUI(SABA_E2E_GUI_EXE)가 있어야 본다.
릴리스 업데이터는 시험 키 서명을 거부하므로 쓰지 않는다.
"""

import filecmp
import json
import os
import platform
import re
import shutil
import subprocess
from pathlib import Path

import pytest

from harness import procs
from harness.daemon import wait_until
from harness.fake_updates import NEXT, FakeUpdates
from harness.paths import EXE, REPO, binary

pytestmark = pytest.mark.mock_relay

MOCK_CORE = Path(os.environ.get("SABA_E2E_MOCK_CORE", REPO / "target" / "e2e-mock" / "debug" / f"saba-core{EXE}"))
MOCK_UPDATER = Path(os.environ.get("SABA_E2E_MOCK_UPDATER", MOCK_CORE.parent / f"saba-chan-installer{EXE}"))
GUI_EXE = Path(os.environ.get("SABA_E2E_GUI_EXE", REPO / "target" / "debug" / f"saba-chan-gui{EXE}"))


def _platform() -> str:
    os_name = {"win32": "windows", "darwin": "macos"}.get(os.sys.platform, "linux")
    arch = {"x86_64": "x64", "AMD64": "x64", "aarch64": "arm64", "arm64": "arm64"}.get(platform.machine(), platform.machine())
    return f"{os_name}-{arch}"


@pytest.fixture
def updates(sandbox):
    if not MOCK_CORE.exists():
        pytest.skip(f"mock-relay 빌드가 없습니다: {MOCK_CORE} (CARGO_TARGET_DIR=target/e2e-mock cargo build -p saba-core --features mock-relay)")
    u = FakeUpdates(_platform())
    sandbox.write_config({"updates": {
        "enabled": True, "relay_url": u.url, "live_update_migrated": True,
        "auto_download": False, "auto_apply": False,
    }})
    u.add_component("saba-core", NEXT, {f"saba-core{EXE}": b"new core"})
    u.add_component("cli", NEXT, {f"saba-chan-cli{EXE}": b"new cli"})
    yield u
    u.close()


@pytest.fixture
def udaemon(sandbox, updates, daemon_factory):
    # 설치 폴더를 시험 폴더 안으로: 데몬 exe 옆이 install_root다
    bindir = sandbox.root / "install"
    bindir.mkdir()
    core = bindir / MOCK_CORE.name
    shutil.copy(MOCK_CORE, core)
    return daemon_factory(core=core)


def _check(d) -> dict:
    # 확인에 실패하면 502 `{success: false, error}`다
    return d.api.ok("POST", "/api/updates/check", expect=(200, 502), timeout=60)


def _component(body: dict, key: str) -> dict:
    return next(c for c in body["components"] if c["component"] == key)


def test_check_finds_signed_release(udaemon, updates):
    body = _check(udaemon)
    assert body["success"], body
    core = _component(body, "saba-core")
    assert core["update_available"] and core["latest_version"] == NEXT, body
    checks = [r for r in updates.requests if r["path"] == "/v1/updates/check"]
    assert checks and checks[0]["query"]["platform"] == [_platform()]
    assert checks[0]["query"]["current"] != [""], "current가 빈 값 (운영 relay는 400 INVALID_CURRENT_VERSION)"
    sent = str(updates.requests)
    assert udaemon.sb.token() not in sent


def test_tampered_manifest_is_rejected(udaemon, updates):
    updates.tamper = True
    body = _check(udaemon)
    assert not body["success"], f"변조한 manifest를 받아들임: {body}"
    assert "signature" in body["error"].lower(), body


def test_wrong_platform_manifest_is_rejected(udaemon, updates):
    updates.platform = "windows-x64" if not _platform().startswith("windows") else "linux-x64"
    body = _check(udaemon)
    assert not body["success"] or not any(c["update_available"] for c in body["components"]), body


def test_downgrade_is_not_offered(udaemon, updates):
    updates.version = "0.1.0"
    updates.components = {}
    updates.add_component("saba-core", "0.1.0", {f"saba-core{EXE}": b"old"})
    body = _check(udaemon)
    assert not any(c["update_available"] for c in body.get("components", [])), body


def test_download_verifies_sha256(udaemon, updates):
    _check(udaemon)
    r = udaemon.api.ok("POST", "/api/updates/download", {"components": ["cli"]}, timeout=120)
    assert r.get("success"), r
    wait_until(lambda: _component(udaemon.api.ok("GET", "/api/updates/status"), "cli").get("downloaded"), 60, "cli 내려받음")


def test_download_with_bad_sha256_is_refused(udaemon, updates):
    key = "cli"
    updates.components[key]["sha256"] = "0" * 64
    _check(udaemon)
    r = udaemon.api.ok("POST", "/api/updates/download", {"components": [key]}, timeout=120)
    status = _component(udaemon.api.ok("GET", "/api/updates/status"), key)
    assert not status.get("downloaded"), f"해시가 틀린 파일을 내려받음으로 표시: {r} {status}"


def test_release_build_does_not_trust_mock_key(updates, daemon_factory):
    """일반 빌드는 공개 시험 키 서명을 믿지 않아야 한다."""
    d = daemon_factory()
    body = _check(d)
    assert not body["success"], f"일반 빌드가 mock 키 서명을 믿음: {body}"


def _offer_core(d, updates, installed, current_version):
    target = binary("saba-core")
    # 목표 판과 새 본체의 실제 판은 일치해야 한다. 같은 소스로 빌드하면 설치 기록만 이전 판으로 둔다.
    assert not filecmp.cmp(d.core, target, shallow=False)
    version = subprocess.check_output([str(target), "--version"], env=d.env(), text=True).strip().split()[-1]
    if version == current_version:
        versions = json.loads(installed.read_text(encoding="utf-8"))
        versions["saba-core"] = "0.1.0"
        installed.write_text(json.dumps(versions), encoding="utf-8")
    updates.add_component("saba-core", version, {target.name: target})
    return version


def _launch_updater(d, component):
    check = _check(d)
    assert check["success"] and _component(check, component)["update_available"], check
    selection = {"components": [component]}
    d.api.ok("POST", "/api/updates/download", selection, timeout=120)
    wait_until(lambda: _component(d.api.ok("GET", "/api/updates/status"), component).get("downloaded"), 60, f"{component} 내려받음")
    applied = d.api.ok("POST", "/api/updates/apply", selection, timeout=60)
    assert applied.get("requires_updater"), applied
    # CLI에서 데몬 재실행을 요청하더라도 GUI가 적용 대상이면 GUI부터 다시 띄운다.
    return d.api.ok("POST", "/api/updates/launch-updater", {"relaunch": [str(d.core), "--spawned"]})


def test_shutdown_during_update_confirmation_keeps_the_new_core(sandbox, updates, udaemon):
    """새 본체에 보낸 종료 요청은 정상 작동 확인 뒤 끝나야 한다. 그 전에 끝나면 이전 판이 다시 뜬다."""
    if not MOCK_UPDATER.exists():
        pytest.skip(f"없습니다: {MOCK_UPDATER}")
    d = udaemon
    shutil.copy2(MOCK_UPDATER, d.core.parent / MOCK_UPDATER.name)
    installed = sandbox.data / "installed-manifest.json"
    before = d.api.ok("GET", "/health")
    version = _offer_core(d, updates, installed, before["version"])
    assert _launch_updater(d, "saba-core")["updater_launched"]
    wait_until(lambda: not d.alive(), 30, "이전 본체 종료")
    health = wait_until(lambda: d.api.ok("GET", "/health", timeout=3), 90, "새 본체 시작")
    pid = health["pid"]
    assert pid != before["pid"] and health["version"] == version
    watch = sandbox.data / "updates" / "apply-watch.json"
    assert watch.is_file()
    assert d.api.ok("POST", "/api/daemon/shutdown")["success"]
    wait_until(lambda: not watch.exists(), 110, "업데이터 확인 완료")
    log = sandbox.data / "logs" / "saba-updater.log"
    assert f"The new daemon is healthy (PID {pid})" in log.read_text(encoding="utf-8", errors="replace")
    wait_until(lambda: not procs.pid_alive(pid), 40, "새 본체 정상 종료")
    assert json.loads(installed.read_text(encoding="utf-8"))["saba-core"] == version
    assert filecmp.cmp(d.core, binary("saba-core"), shallow=False)


@pytest.mark.gui
@pytest.mark.parametrize("component", ["gui", "saba-core"])
def test_daemon_started_update_reconnects_one_gui(sandbox, updates, daemon_factory, xdisplay, component):
    """본체만 바꾸면 같은 GUI가 다시 붙는다. GUI를 바꾸면 새 GUI 하나가 다시 붙는다."""
    for exe in (MOCK_UPDATER, GUI_EXE):
        if not exe.exists():
            pytest.skip(f"없습니다: {exe}")
    install = sandbox.root / "install"
    install.mkdir()
    core = Path(shutil.copy2(MOCK_CORE, install / MOCK_CORE.name))
    shutil.copy2(MOCK_UPDATER, install / MOCK_UPDATER.name)
    gui_exe = Path(shutil.copy2(GUI_EXE, install / f"saba-chan-gui{EXE}"))
    restart_gui = component == "gui"
    target = GUI_EXE if restart_gui else binary("saba-core")
    # 다시 뜬 GUI는 설정의 포트로 데몬을 띄운다: 기본 57474면 실제 데몬과 부딪힌다
    sandbox.write_config({"gui": {"ipcPort": sandbox.ipc_port}})
    display = {"DISPLAY": xdisplay} if xdisplay else {}
    d = daemon_factory(core=core, extra_env=display)
    env = sandbox.env(IPC_BASE=f"http://127.0.0.1:{sandbox.ipc_port}", **display)
    installed = sandbox.data / "installed-manifest.json"
    before = d.api.ok("GET", "/health")
    if restart_gui:
        version = NEXT
        updates.add_component(component, version, {target.name: target})
    else:
        version = _offer_core(d, updates, installed, before["version"])
    log = sandbox.data / "logs" / "saba-updater.log"
    with open(sandbox.root / "gui.log", "w", encoding="utf-8") as gui_log:
        gui = subprocess.Popen([str(gui_exe)], env=env, stdout=gui_log, stderr=subprocess.STDOUT, start_new_session=True)

    def registered_guis():
        clients = d.api.ok("GET", "/api/clients", timeout=3)["clients"]
        return {c["pid"] for c in clients if c.get("kind") == "gui" and c.get("pid")}

    try:
        wait_until(lambda: gui.pid in registered_guis(), 60, "GUI가 데몬에 등록")
        handoff = _launch_updater(d, component)
        assert handoff["updater_launched"] and handoff["gui_restart"] is restart_gui, handoff
        if restart_gui:
            wait_until(lambda: gui.poll() is not None, 30, "데몬이 원래 GUI를 끔")
        wait_until(lambda: not d.alive(), 30, "데몬 종료")
        wait_until(lambda: log.exists() and "Relaunch succeeded" in log.read_text(encoding="utf-8", errors="replace"), 90, "업데이터가 다시 실행")
        registered = wait_until(registered_guis, 60, "GUI가 새 데몬에 등록")
        text = log.read_text(encoding="utf-8", errors="replace")
        spawns = re.findall(r"\[Apply\] Spawning: (.*)", text)
        assert len(spawns) == 1 and str(gui_exe if restart_gui else core) in spawns[0], text[-3000:]
        running = {pid for pid, _ in procs.processes_mentioning(str(gui_exe))}
        assert len(running) == 1 and registered == running, (registered, running)
        assert (gui.pid not in running) is restart_gui, running
        health = d.api.ok("GET", "/health")
        assert health["pid"] != before["pid"]
        if not restart_gui:
            healthy = f"The new daemon is healthy (PID {health['pid']})"
            wait_until(lambda: healthy in log.read_text(encoding="utf-8", errors="replace"), 90, "새 본체의 정상 작동 확인")
            assert health["version"] == version, health
            assert filecmp.cmp(core, target, shallow=False)
        versions = json.loads(installed.read_text(encoding="utf-8"))
        assert versions[component] == version, versions
    finally:
        if log.exists():
            sandbox.artifacts.mkdir(parents=True, exist_ok=True)
            shutil.copy2(log, sandbox.artifacts / log.name)
        if gui.poll() is None:
            gui.kill()
            gui.wait(timeout=10)
        # 다시 뜬 GUI와 데몬은 daemon_factory가 이 시험 폴더의 프로세스만 찾아 정리한다.
