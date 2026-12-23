"""package-macos.py 시험: python3 -m unittest discover -s .github/scripts -p 'test_*.py'"""

import importlib.util
import plistlib
import sys
import tempfile
import unittest
from pathlib import Path

_path = Path(__file__).resolve().parent / "package-macos.py"
_spec = importlib.util.spec_from_file_location("package_macos", _path)
package_macos = importlib.util.module_from_spec(_spec)
sys.modules["package_macos"] = package_macos
_spec.loader.exec_module(package_macos)


class MacApp(unittest.TestCase):
    def test_bundle_holds_every_binary_and_opens_the_gui(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            for exe in package_macos.EXES:
                (d / exe).write_bytes(b"\xcf\xfa\xed\xfe")
            app = package_macos.build_app(d, d / "out", "0.1.12-beta.1", {"saba-chan.icns": b"icns", "Assets.car": b"car"})
            resources = sorted(p.name for p in (app / "Contents" / "Resources").iterdir())
            macos = sorted(p.name for p in (app / "Contents" / "MacOS").iterdir())
            modes = {p.name: p.stat().st_mode & 0o777 for p in (app / "Contents" / "MacOS").iterdir()}
            with open(app / "Contents" / "Info.plist", "rb") as f:
                plist = plistlib.load(f)
            icon = (app / "Contents" / "Resources" / plist["CFBundleIconFile"]).read_bytes()[:4]
        self.assertEqual(app.name, "Saba-chan.app")
        # 공유 모듈 파일은 데몬이 자기 안의 판으로 데이터 폴더에 맞춘다 (`plugin::ensure_shared_modules`): 묶음에 넣지 않는다
        self.assertEqual(macos, sorted(package_macos.EXES))
        with self.subTest("번들의 실행 권한"):
            if sys.platform == "win32":
                self.skipTest("Windows 파일 시스템에서는 POSIX 실행 비트를 확인할 수 없다")
            self.assertTrue(all(modes[e] == 0o755 for e in package_macos.EXES), modes)
        self.assertEqual(plist["CFBundleExecutable"], "saba-chan-gui")
        self.assertEqual(plist["CFBundleIdentifier"], "com.saba-chan.app")
        # 짧은 버전은 그대로, CFBundleVersion은 숫자만
        self.assertEqual(plist["CFBundleShortVersionString"], "0.1.12-beta.1")
        self.assertEqual(plist["CFBundleVersion"], "0.1.12")
        self.assertEqual(icon, b"icns")
        self.assertEqual(resources, ["Assets.car", "saba-chan.icns"])
        self.assertEqual(plist["CFBundleIconName"], "AppIcon")

    def test_bundle_id_matches_the_gui(self):
        import json
        conf = json.loads((package_macos.ROOT / "saba-chan-gui/src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
        plist = plistlib.loads(package_macos.info_plist("0.1.12"))
        self.assertEqual(conf["identifier"], plist["CFBundleIdentifier"])

    def test_dmg_window_puts_the_app_left_of_applications_on_the_background(self):
        # Finder 창: 배경 낚싯줄을 따라 왼쪽 앱 → 오른쪽 응용 프로그램. 둘 말고는 두지 않는다 (창 밖으로 나가면 스크롤이 생긴다)
        app = Path("/tmp/Saba-chan.app")
        settings = package_macos.dmg_settings(app)
        locations = settings["icon_locations"]
        self.assertEqual(settings["files"], [str(app)])
        self.assertEqual(settings["icon"], str(app / "Contents" / "Resources" / package_macos.ICON_FILE))
        self.assertEqual(settings["symlinks"], {"Applications": "/Applications"})
        self.assertEqual(set(locations), {"Saba-chan.app", "Applications"})
        (ax, ay), (bx, by) = locations["Saba-chan.app"], locations["Applications"]
        self.assertTrue(ax < bx and ay == by)
        self.assertTrue(Path(settings["background"]).is_file())
        self.assertTrue(Path(settings["background"]).with_name("dmg-background@2x.png").is_file())
        self.assertFalse(settings["show_toolbar"] or settings["show_sidebar"] or settings["show_status_bar"])

    def test_missing_binary_stops(self):
        with tempfile.TemporaryDirectory() as d:
            with self.assertRaises(SystemExit):
                package_macos.build_app(Path(d), Path(d) / "out", "0.1.12", {})


if __name__ == "__main__":
    unittest.main()
