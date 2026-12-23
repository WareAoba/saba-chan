#!/usr/bin/env bash
# saba-chan E2E를 리눅스(클라우드)에서 한 번에. 외부망이 필요한 시험(network·steam)은 빼고 돈다.
# 사용: tests/e2e/run-cloud.sh [-k 식] [--slow] [--ci]
set -euo pipefail
E2E="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$E2E/../.." && pwd)"
MARK="not network and not steam and not slow"
REQUIRE_GUI=false
ARGS=()
for a in "$@"; do
  case "$a" in
    --slow) MARK="not network and not steam" ;;
    --ci) REQUIRE_GUI=true ;;
    *) ARGS+=("$a") ;;
  esac
done

cd "$REPO"
if [[ "$REQUIRE_GUI" == true ]]; then
  # Windows와 실제 릴레이 시험은 각각 Windows 작업과 릴레이 저장소에서 실행한다.
  MARK="$MARK and not windows and not relay_real"
  export SABA_E2E_REQUIRE_ALL=1
  for tool in tauri-driver WebKitWebDriver Xvfb java javac jar jlink; do command -v "$tool"; done
  npm --prefix saba-chan-gui run build
  cargo build --locked --release --bins -p saba-core -p saba-chan-cli -p saba-runner -p saba-chan-gui
  export SABA_E2E_BIN_DIR="$REPO/target/release"
  export SABA_E2E_GUI_EXE="$SABA_E2E_BIN_DIR/saba-chan-gui"
  export SABA_E2E_GUI_RELEASE_EXE="$SABA_E2E_GUI_EXE"
else
  cargo build -p saba-core -p saba-chan-cli -p saba-runner
  if [[ -d saba-chan-gui/node_modules/.bin ]] && command -v tauri-driver >/dev/null; then
    (cd saba-chan-gui && npx vite build >/dev/null)
    cargo build -p saba-chan-gui
  fi
fi
# 시험 키를 사용하는 데몬과 설치기는 일반 빌드와 다른 폴더에서 만든다.
cargo build --locked --bins --target-dir "$REPO/target/e2e-mock" --no-default-features \
  -p saba-core -p saba-chan-installer --features saba-core/mock-relay,saba-chan-installer/mock-relay
python3 -m pip install -q -r "$E2E/requirements.txt"

STAMP="$(date +%Y%m%d-%H%M%S)"
ROOT="${SABA_E2E_ROOT:-${TMPDIR:-/tmp}/saba-e2e}"
mkdir -p "$ROOT"
cd "$E2E"
CODE=0
python3 -m pytest -p no:cacheprovider -m "$MARK" --junitxml "$ROOT/junit-$STAMP.xml" "${ARGS[@]}" || CODE=$?
python3 -m harness.report "$ROOT/junit-$STAMP.xml" "$ROOT/report-$STAMP.md" "saba-chan E2E (cloud $STAMP)"
echo "결과: $ROOT/report-$STAMP.md"
exit $CODE
