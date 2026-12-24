"""L6 GUI: 실제 Tauri 앱을 tauri-driver(WebDriver)로 띄워 실제 데몬에 붙이고 화면으로 조작한다.

필요: saba-chan-gui에서 `npx vite build`(build/) 후 `cargo build -p saba-chan-gui`(화면이 실행 파일에 들어간다),
`cargo install tauri-driver --locked`, 리눅스는 WebKitWebDriver(webkit2gtk-driver)·Xvfb, Windows는 Edge와 같은 버전의 msedgedriver.
화면 글자·스크린샷은 artifacts/gui-*에 남는다.
"""

import json
import os
import shutil
import sys
import time
from pathlib import Path

import pytest

from harness.paths import EXE, IS_WINDOWS, REPO
from harness.webdriver import ENTER, Gui, tauri_driver

pytestmark = pytest.mark.gui

# 다른 빌드를 시험할 때 (예: 병합 전 PR): SABA_E2E_GUI_EXE
GUI_EXE = Path(os.environ.get("SABA_E2E_GUI_EXE", REPO / "target" / "debug" / f"saba-chan-gui{EXE}"))
# 개발 빌드는 늘 저장소의 target/*/saba-core를 띄우므로, 데몬을 못 띄우는 상황은 배포 빌드를 옮겨서 만든다
# none이면 이 시험을 건너뛴다 (run-pc.ps1이 -Release 없이 돌 때 예전 배포 빌드를 쓰지 않게)
_release = os.environ.get("SABA_E2E_GUI_RELEASE_EXE", str(REPO / "target" / "release" / f"saba-chan-gui{EXE}"))
RELEASE_GUI_EXE = None if _release.lower() in ("", "none") else Path(_release)

ROW_ACTION = "button.server-row-action:enabled"
ROW_NAME = ".server-row .server-row-name"
SAVE_BUTTON = ".ss-savebar button:enabled"


@pytest.fixture(scope="module")
def display(xdisplay):
    if tauri_driver() is None:
        pytest.skip("tauri-driver가 없습니다 (cargo install tauri-driver --locked)")
    return xdisplay


def labels(lang: str = "ko") -> dict:
    gui = json.loads((REPO / "locales" / lang / "gui.json").read_text(encoding="utf-8"))
    return {
        "start": gui["shell"]["start"],
        "stop": gui["shell"]["stop"],
        "input_placeholder": gui["console"]["input_placeholder"],
        "confirm": gui["modals"]["confirm"],
        "daemon_down_stale": gui["shell"]["daemon_down_stale"],
        "sleep_title": gui["saba"]["sleep_title"],
        "failed_hint": gui["loading"]["failed_hint"],
        "retry": gui["loading"]["retry"],
        "continue": gui["loading"]["continue"],
        "agreement_title": gui["agreements"]["start_title"],
        "accept_and_start": gui["agreements"]["accept_and_start"],
        "tab_saba": gui["shell"]["tab_saba"],
        "save_settings": gui["server_settings"]["save_settings"],
        "memory_limit": gui["memory_limit"]["label"],
        "memory_limit_locked": gui["memory_limit"]["locked"],
        "invalid_fields": gui["launch_preview"]["invalid_fields"].removesuffix("{{fields}}").strip(),
        "popout": gui["console"]["popout"],
        "popped_out": gui["shell"]["console_popped_out"],
        "popin": gui["shell"]["console_popin"],
        "ext_gui_title": gui["trust"]["extension_gui"]["title"],
        "ext_gui_allow": gui["trust"]["extension_gui"]["allow"],
        "ext_gui_deny": gui["trust"]["extension_gui"]["deny"],
    }


L = labels("ko")


@pytest.fixture
def open_gui(display, request):
    """open_gui(daemon, scenario, exe=GUI_EXE) → Gui. 실패하면 화면을 남기고, 끝나면 앱과 드라이버를 닫는다."""
    opened: list[tuple[Gui, Path]] = []

    def _open(daemon, scenario: str, exe: Path = GUI_EXE) -> Gui:
        if not exe.exists():
            pytest.skip(f"GUI 실행 파일이 없습니다: {exe}")
        art = daemon.sb.artifacts / f"gui-{scenario}"
        art.mkdir(parents=True, exist_ok=True)
        env = daemon.sb.env(IPC_BASE=f"http://127.0.0.1:{daemon.sb.ipc_port}")
        if display:
            env["DISPLAY"] = display
        gui = Gui(exe, env, art / "tauri-driver.log")
        opened.append((gui, art))
        return gui

    yield _open
    rep = getattr(request.node, "rep_call", None)  # conftest가 남긴다
    failed = rep is None or rep.failed
    for gui, art in opened:
        if failed and gui.sid:
            gui.snap(art, "fail")
        gui.close()


@pytest.fixture
def ko_mc(sandbox, daemon_factory, fake_server):
    """한국어 화면에서 EULA 파일과 동의 기록이 없는 가짜 마인크래프트 서버를 가져온다."""
    sandbox.write_config({"gui": {"language": "ko"}})
    daemon = daemon_factory()
    folder, port = fake_server("mc1", eula=False)
    iid = daemon.import_server("mc1", folder, module_settings={"ram": "256M"})
    return daemon, iid, folder, port


def start_and_open_console(gui: Gui, name: str) -> None:
    """서버 줄의 켜기 버튼 → 서버 이름을 눌러 상세 화면 → 콘솔에 Done"""
    gui.click(f"{name} {L['start']}", kinds=ROW_ACTION, timeout=60)
    gui.click(name, kinds=ROW_NAME)
    gui.wait_text("Done (")


def say_in_console(gui: Gui, message: str) -> None:
    """출력이 먼저 도착해도 서버가 실행 중으로 바뀌고 입력이 가능할 때까지 기다린다."""
    field = f'input[aria-label="{L["input_placeholder"]}"]:enabled'
    gui.wait(lambda: gui.js("return !!document.querySelector(arguments[0])", field), 30, "콘솔 입력 가능")
    gui.type(field, f"say {message}" + ENTER)
    gui.wait_text(f"[Server] {message}", timeout=30)


def test_gui_attaches_to_running_daemon_and_lists_servers(mc, open_gui):
    daemon, iid, *_ = mc
    pid_before = daemon.proc.pid
    gui = open_gui(daemon, "attach")
    gui.wait_text("mc1")
    gui.snap(daemon.sb.artifacts / "gui-attach", "attach")
    # GUI가 데몬을 새로 띄우거나 갈아 끼우지 않았다
    assert daemon.alive() and daemon.api.get("/health", token=False).json()["pid"] == pid_before


def test_gui_start_console_command_stop(ko_mc, open_gui):
    """마인크래프트는 첫 시작 때 약관 창 없이 실행되고 콘솔과 정지가 동작한다."""
    daemon, iid, folder, _ = ko_mc
    assert "eula" not in daemon.agreement_ids("minecraft")
    art = daemon.sb.artifacts / "gui-startConsoleStop"
    gui = open_gui(daemon, "startConsoleStop")
    start_and_open_console(gui, "mc1")
    assert "eula=true" in (folder / "eula.txt").read_text()
    say_in_console(gui, "gui-e2e")
    gui.snap(art, "console")
    gui.click(L["stop"], kinds=".server-detail button:enabled")
    # 정지 확인 창의 "확인"
    gui.click(L["confirm"], timeout=10)
    gui.wait_text("Stopping the server")
    gui.wait(lambda: gui.find(L["start"], kinds='button[data-spot="server.start"]:enabled'), 60, f"[{L['start']}]")
    daemon.wait_status(iid, "stopped")
    gui.snap(art, "stopped")
    audit = daemon.api.get("/api/audit?limit=50")
    if audit.status_code == 200:
        assert "gui" in audit.text.lower(), "GUI에서 한 조작이 활동 기록에 GUI로 남지 않음"


def test_gui_explore_screenshot(ko_mc, open_gui):
    """화면 전체를 한 장 남긴다 (사람이 볼 증거). 실패 판정은 하지 않는다."""
    daemon, *_ = ko_mc
    gui = open_gui(daemon, "explore")
    gui.wait_text("mc1")
    gui.snap(daemon.sb.artifacts / "gui-explore", "explore")


def test_gui_shows_daemon_down_and_reconnects_to_new_daemon(ko_mc, open_gui, daemon_factory):
    """데몬이 꺼지면 알림을 띄우고, 새 데몬(새 토큰)이 같은 포트에 뜨면 다시 조작된다. GUI의 '다시 시작' 버튼은 누르지 않는다."""
    daemon, iid, *_ = ko_mc
    art = daemon.sb.artifacts / "gui-reconnect"
    gui = open_gui(daemon, "reconnect")
    gui.wait_text("mc1")
    old_token = daemon.sb.token_path.read_text()
    daemon.shutdown()
    gui.wait_text(L["daemon_down_stale"])
    # 아이콘과 설명을 나란히 두고, 폭이 좁으면 버튼을 설명 아래로 내린다.
    gap, stacked, fits = gui.js("""
        const notice = document.querySelector('.daemon-down-notice');
        const icon = notice.querySelector('svg');
        const message = document.createRange();
        message.selectNodeContents(document.createTreeWalker(notice, NodeFilter.SHOW_TEXT).nextNode());
        const action = notice.querySelector('button');
        const gap = message.getClientRects()[0].left - icon.getBoundingClientRect().right;
        const original = notice.style.width;
        try {
            notice.style.width = '220px';
            return [gap, action.getBoundingClientRect().top >= message.getBoundingClientRect().bottom,
                    notice.scrollWidth <= notice.clientWidth];
        } finally {
            notice.style.width = original;
        }
    """)
    assert 0 < gap <= 20, gap
    assert stacked and fits
    gui.snap(art, "daemon-down")
    new = daemon_factory()
    assert daemon.sb.token_path.read_text() != old_token, "새 데몬이 토큰을 바꾸지 않아 토큰 다시 읽기를 시험하지 못함"
    gui.wait_gone(".daemon-down-notice", timeout=90)
    start_and_open_console(gui, "mc1")
    new.wait_status(iid, "running")
    gui.snap(art, "reconnected")


def test_gui_stops_on_daemon_start_failure_and_offers_retry(sandbox, daemon_factory, open_gui, tmp_path):
    """데몬을 띄우지 못하면 메인 화면으로 넘어가지 않고 이유와 [다시 시도]·[그대로 열기]를 보인다 (프리뷰 P1-2, #74·#75)."""
    if RELEASE_GUI_EXE is None or not RELEASE_GUI_EXE.exists():
        pytest.skip(f"배포 빌드 GUI가 없습니다: {RELEASE_GUI_EXE}")
    # 배포 빌드는 실행 파일 옆의 saba-core를 띄운다. 옆에 아무것도 없는 폴더로 옮긴다
    lonely = tmp_path / "gui-only"
    lonely.mkdir()
    exe = Path(shutil.copy2(RELEASE_GUI_EXE, lonely / RELEASE_GUI_EXE.name))
    # 혹시 띄우더라도 시험 포트로: 기본 57474로 실제 데몬과 부딪히지 않게
    sandbox.write_config({"gui": {"language": "ko", "ipcPort": sandbox.ipc_port}})
    daemon = daemon_factory(start=False)
    art = daemon.sb.artifacts / "gui-daemonFailed"
    gui = open_gui(daemon, "daemonFailed", exe=exe)
    gui.wait_text(L["failed_hint"])
    gui.snap(art, "daemon-failed")
    gui.click(L["retry"])
    gui.wait(lambda: gui.enabled(L["retry"]), 90, f"[{L['retry']}] 다시 눌림")
    gui.wait_text(L["failed_hint"], timeout=5)
    gui.snap(art, "retry-failed")
    gui.click(L["continue"])
    gui.wait_text(L["sleep_title"], timeout=30)
    gui.snap(art, "opened-without-daemon")
    assert not daemon.alive()


def test_gui_asks_for_agreement_before_first_start(terms_sandbox, daemon_factory, fake_server, open_gui):
    """제3자 모듈이 약관을 선언하면 사용자가 체크한 뒤에만 서버를 켠다."""
    terms_sandbox.write_config({"gui": {"language": "ko"}})
    daemon = daemon_factory()
    folder, _ = fake_server("mc1")
    iid = daemon.import_server("mc1", folder, module_settings={"ram": "256M"})
    art = daemon.sb.artifacts / "gui-agreeAndStart"
    gui = open_gui(daemon, "agreeAndStart")
    gui.click(f"mc1 {L['start']}", kinds=ROW_ACTION, timeout=60)
    gui.wait_text(L["agreement_title"], timeout=30)
    assert daemon.server_status(iid) == "stopped"
    assert gui.find(L["accept_and_start"]) and not gui.enabled(L["accept_and_start"]), "체크하기 전에 [동의하고 켜기]가 눌림"
    gui.snap(art, "agreement-dialog")
    gui.js("document.querySelector('.agreement-modal input[type=checkbox]').click()")
    gui.wait(lambda: gui.enabled(L["accept_and_start"]), 10, f"[{L['accept_and_start']}] 눌림")
    gui.click(L["accept_and_start"])
    gui.click("mc1", kinds=ROW_NAME)
    gui.wait_text("Done (")
    daemon.wait_status(iid, "running")
    gui.snap(art, "agreed-and-running")
    terms = next(a for a in daemon.api.ok("GET", f"/api/instance/{iid}")["agreements"] if a["id"] == "test_terms")
    assert terms["accepted"], terms


def test_gui_launch_preview_and_memory_limit_in_settings(ko_mc, open_gui):
    """사바쨩 탭에서 실행 인자를 미리 보고, 형식 오류를 고친 뒤 설정을 저장한다.
    Windows에서는 메모리 상한을 저장한다. 다른 OS에서는 입력란을 잠그고 원인을 표시한다."""
    daemon, iid, *_ = ko_mc
    art = daemon.sb.artifacts / "gui-launchPreview"
    gui = open_gui(daemon, "launchPreview")
    gui.click("mc1", kinds=ROW_NAME, timeout=60)
    gui.click(L["tab_saba"], kinds='[role=tab][data-spot="server.tab.saba"]')
    line = lambda: gui.js("const el = document.querySelector('.launch-preview-line'); return el ? el.innerText : ''") or ""
    gui.wait(lambda: "-Xmx256M" in line(), 30, "미리보기에 -Xmx256M")
    gui.fill(".launch-preview-input", "-Xmxabc")
    gui.wait_text(L["invalid_fields"], timeout=15)
    gui.snap(art, "invalid-format")
    gui.fill(".launch-preview-input", "-Xmx384M")
    gui.wait(lambda: "-Xmx384M" in line() and "-Xmxabc" not in line(), 15, "미리보기에 -Xmx384M")
    gui.snap(art, "edited")
    gui.click(L["save_settings"], kinds=SAVE_BUTTON)
    saved = lambda: daemon.api.ok("GET", f"/api/instance/{iid}")
    gui.wait(lambda: saved()["module_settings"].get("ram") == "384M", 15, "ram 384M 저장")
    assert "-Xmxabc" not in json.dumps(saved()), saved()
    gui.wait_gone(".ss-savebar", timeout=15)
    limit = f'input[aria-label="{L["memory_limit"]}"]'
    assert saved()["memory_limit_supported"] is IS_WINDOWS
    if IS_WINDOWS:
        gui.fill(limit, "2G")
        gui.click(L["save_settings"], kinds=SAVE_BUTTON)
        gui.wait(lambda: saved().get("memory_limit_mb") == 2048, 15, "memory_limit_mb 2048 저장")
    else:
        gui.wait_text(L["memory_limit_locked"], timeout=15)
        assert gui.js("return document.querySelector(arguments[0]).disabled", limit)
        gui.snap(art, "memory-limit-locked")
        assert saved().get("memory_limit_mb") is None, saved()


def test_gui_console_popout_and_back(ko_mc, open_gui):
    """콘솔을 별도 창으로 떼면 새 창에 콘솔이 이어지고, 메인 화면은 안내로 바뀌며, 되돌리면 창이 닫힌다."""
    daemon, iid, *_ = ko_mc
    art = daemon.sb.artifacts / "gui-popout"
    gui = open_gui(daemon, "popout")
    start_and_open_console(gui, "mc1")
    main = gui.handles()
    assert len(main) == 1, main
    gui.click(L["popout"])
    gui.wait_text(L["popped_out"], timeout=15)
    popout = gui.wait(lambda: [h for h in gui.handles() if h not in main], 15, "콘솔 창")[0]
    gui.switch(popout)
    gui.wait_text("Done (", timeout=30)
    gui.snap(art, "popout-window")
    say_in_console(gui, "popout-e2e")
    gui.switch(main[0])
    gui.snap(art, "main-placeholder")
    gui.click(L["popin"])
    gui.wait(lambda: gui.handles() == main, 15, "콘솔 창 닫힘")
    gui.wait_text("[Server] popout-e2e", timeout=30)
    gui.snap(art, "popped-in")
    assert daemon.server_status(iid) == "running"


def write_gui_extension(sandbox, ext_id: str = "e2e-gui") -> None:
    """카탈로그 밖의 시험용 익스텐션. 허락한 뒤에만 번들이 실행되고 상단 표시줄에 상태를 표시한다."""
    root = sandbox.extensions / ext_id
    (root / "gui").mkdir(parents=True, exist_ok=True)
    (root / "manifest.json").write_text(
        json.dumps(
            {
                "id": ext_id,
                "name": "E2E GUI",
                "version": "0.0.1",
                "description": "E2E GUI fixture",
                "author": "e2e",
                "min_app_version": "0.1.0",
                "gui": {"bundle": "gui/bundle.js", "slots": {"AppBar.status": {}}},
            }
        ),
        encoding="utf-8",
    )
    (root / "gui" / "bundle.js").write_text(
        """
        window.__e2eGuiLoaded = true;
        window.SabaExtE2eGui = {
            registerSlots() {
                function Status() {
                    return window.React.createElement('span', {
                        id: 'e2e-motion',
                        style: { transition: 'opacity 2s linear', animation: 'spin 3s linear 4' }
                    }, 'E2E motion');
                }
                return { 'AppBar.status': Status };
            }
        };
        """,
        encoding="utf-8",
    )


def test_gui_motion_preferences_override_extension_inline_styles(sandbox, daemon_factory, open_gui):
    """앱의 전환 끄기와 운영체제의 모션 줄이기가 익스텐션의 인라인 스타일까지 제한한다."""
    write_gui_extension(sandbox)
    daemon = daemon_factory()
    daemon.api.ok("POST", "/api/extensions/e2e-gui/enable")
    daemon.api.ok("POST", "/api/sandbox/extension-gui/ext-e2e-gui", {})

    # Xvfb에서는 샌드박스의 GTK 설정으로 두 조건을 분리한다. 다른 OS는 기존 사용자 설정을 그대로 둔다.
    cases = [("transitionsOff", False, False if sys.platform == "linux" else None)]
    if sys.platform == "linux":
        cases.append(("reducedMotion", True, True))
    for scenario, transitions, reduced in cases:
        if reduced is not None:
            settings = sandbox.home / ".config" / "gtk-3.0" / "settings.ini"
            settings.parent.mkdir(parents=True, exist_ok=True)
            settings.write_text(f"[Settings]\ngtk-enable-animations={str(not reduced).lower()}\n", encoding="utf-8")
        daemon.api.ok("PUT", "/api/config/gui", {"enableTransitions": transitions})
        gui = open_gui(daemon, scenario)
        gui.wait_text("E2E motion")
        gui.wait(
            lambda: gui.js("return document.documentElement.dataset.noTransitions === 'true'") is (not transitions),
            30,
            f"{scenario} 설정 반영",
        )
        motion = gui.js("""
            const el = document.getElementById('e2e-motion');
            const css = getComputedStyle(el);
            const ms = value => parseFloat(value) * (value.endsWith('ms') ? 1 : 1000);
            return {
                reduced: matchMedia('(prefers-reduced-motion: reduce)').matches,
                inline: [el.style.transitionProperty, ms(el.style.animationDuration), el.style.animationIterationCount],
                transition: css.transitionProperty,
                duration: ms(css.animationDuration),
                iterations: css.animationIterationCount
            };
        """)
        if reduced is not None:
            assert motion["reduced"] is reduced, motion
        assert motion["inline"] == ["opacity", 3000, "4"], motion
        assert motion["transition"] == "none", motion
        assert motion["duration"] == pytest.approx(0.001), motion
        assert motion["iterations"] == ("1" if motion["reduced"] else "4"), motion
        gui.close()


def test_gui_asks_before_loading_unverified_extension_gui(sandbox, daemon_factory, open_gui):
    """확인되지 않은 익스텐션의 화면은 묻기 전에 받지 않고, 허락하면 데몬에 기록한 뒤 불러온다."""
    sandbox.write_config({"gui": {"language": "ko"}})
    write_gui_extension(sandbox)
    daemon = daemon_factory()
    daemon.api.ok("POST", "/api/extensions/e2e-gui/enable")
    listed = next(e for e in daemon.api.ok("GET", "/api/extensions")["extensions"] if e["id"] == "e2e-gui")
    assert listed.get("gui_allowed") is False, listed
    assert daemon.api.get("/api/extensions/e2e-gui/gui").status_code == 403

    art = daemon.sb.artifacts / "gui-extConsent"
    gui = open_gui(daemon, "extConsent")
    gui.wait_text(L["ext_gui_title"], timeout=60)
    gui.snap(art, "asked")
    assert not gui.js("return !!window.__e2eGuiLoaded"), "허락 전에 번들이 실행됨"

    # 허락은 셸의 OS 확인 창(sandbox_consent_allow)을 거친다. 웹뷰 버튼만으로는 기록되지 않는다 (G12)
    gui.click(L["ext_gui_allow"])
    time.sleep(3)
    assert not gui.js("return !!window.__e2eGuiLoaded"), "OS 확인 창 없이 번들이 실행됨"
    consents = daemon.api.ok("GET", "/api/sandbox/extension-gui")["components"]
    assert not any(c["component"] == "ext-e2e-gui" and c.get("current") for c in consents), consents
    gui.close()

    # 확인 창의 '허락'은 드라이버가 누를 수 없어, 셸이 그다음 보내는 요청을 그대로 보낸다
    daemon.api.ok("POST", "/api/sandbox/extension-gui/ext-e2e-gui", {})
    gui = open_gui(daemon, "extConsentAllowed")
    gui.wait(lambda: gui.js("return !!window.__e2eGuiLoaded"), 60, "허락 뒤 번들 로드")
    gui.snap(art, "allowed")
