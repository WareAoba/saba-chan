import '@gui/styles/tokens.css';
import './styles.css';
import '@gui/styles/grad-cycle.css';
import { installGradCycle } from '@gui/utils/gradCycle';
import type { MouseEvent } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { createWebApi } from './api';
import { art } from './art';
import { initI18n, startLanguage } from './i18n';
import { applyTheme } from './prefs';
import { createSession } from './session';
import { useApp } from './store';
import type { PcEvent, SessionState } from './types';

/** 링크 비밀값은 주소의 # 뒤에 온다. 읽자마자 주소에서 지운다 (새로 고침·공유로 다시 쓰이지 않게) */
function takeLink() {
    const raw = window.location.hash.slice(1);
    if (raw) window.history.replaceState(null, '', window.location.pathname);
    try {
        return decodeURIComponent(raw);
    } catch {
        return ''; // 깨진 주소는 링크가 없는 것과 같다 (빈 화면 대신 안내)
    }
}

applyTheme();
// 강조 버튼은 앱 기본값처럼 그라데이션이고, 올리면 흐른다 (@gui/styles/grad-cycle.css)
document.documentElement.dataset.brandGradient = 'on';
installGradCycle();

const link = takeLink();
const root = createRoot(document.getElementById('root') as HTMLElement);

const icon = document.createElement('link');
icon.rel = 'icon';
icon.href = art.favicon;
document.head.append(icon);

// 번역을 읽은 뒤 연결한다 (오래된 브라우저 대상이라 최상위 await 를 쓰지 않는다)
function start() {
    // 화면과 같은 배포 경로(vite `base`) 아래의 ws
    const url = `${window.location.protocol === 'http:' ? 'ws' : 'wss'}://${window.location.host}${import.meta.env.BASE_URL}ws`;
    let bridge: ReturnType<typeof createWebApi> | null = null;
    const session = link
        ? createSession({
              url,
              link,
              onState: (s: SessionState) => useApp.getState().setSession(s),
              onEvent: (e: PcEvent) => bridge?.emit(e),
          })
        : null;
    if (!session) useApp.getState().setSession({ ...useApp.getState().session, phase: 'closed', reason: 'no_link' });
    bridge = session ? createWebApi(session) : null;

    // 페이지를 떠나면 세션도 끝난다 (릴레이는 1001 로 받아도 끝낸다. bye 는 그보다 먼저 닿게)
    window.addEventListener('pagehide', () => session?.leave());

    root.render(<App api={bridge?.api} session={session} />);
}

declare const __WEB_STARTUP__: Record<string, { failed: string; retry: string }>;

function StartupError() {
    const text = __WEB_STARTUP__[startLanguage()] ?? __WEB_STARTUP__.en;
    function retry({ currentTarget: button }: MouseEvent<HTMLButtonElement>) {
        if (button.disabled) return;
        button.disabled = true;
        void initI18n().then(start, () => {
            button.disabled = false;
        });
    }
    return (
        <main className="gate">
            <div className="gate-body">
                <p role="alert" className="gate-text">
                    {text.failed}
                </p>
                <button type="button" className="btn btn-accent" onClick={retry}>
                    {text.retry}
                </button>
            </div>
        </main>
    );
}

// 다시 읽을 때 주소에 남지 않은 일회용 링크를 잃지 않도록 같은 페이지에서 재시도한다.
void initI18n().then(start, () => {
    document.documentElement.lang = startLanguage();
    root.render(<StartupError />);
});
