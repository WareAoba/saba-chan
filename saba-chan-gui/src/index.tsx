
import './api/install'; // Tauri 셸이면 window.api 설치 (가장 먼저)
import './dev/mockApi'; // 브라우저 미리보기도 번역을 초기화하기 전에 API를 설치한다
import React from 'react';
import ReactDOM from 'react-dom/client';
import { ErrorBoundary } from 'react-error-boundary';
import { ErrorFallback } from './components/ErrorFallback';
import { DesktopOverlay } from './components/shell/DesktopOverlay';
import { OverlayMenu } from './components/shell/OverlayMenu';
import { TrayPopup } from './components/shell/TrayPopup';
import { ExtensionProvider } from './contexts/ExtensionContext';
import { ContextMenuProvider } from './components/ui/ContextMenu';
import { i18nReady } from './i18n'; // Initialize i18n
import './styles/tokens.css'; // 디자인 토큰 (다른 CSS보다 먼저)
import './styles/base.css';
import './styles/grad-cycle.css';
import { installGradCycle } from './utils/gradCycle';
import { installOverlayScrollbars } from './utils/overlayScrollbar';
import { initTheme } from './utils/themeManager';

// 트레이·오버레이 전용 창에서는 메인 화면과 설정 코드를 불러오지 않는다.
const App = React.lazy(() => import('./App'));

// 익스텐션 UMD 번들이 window.React / window.ReactDOM 을 참조하므로 전역 노출
window.React = React;
window.ReactDOM = ReactDOM as typeof window.ReactDOM;

// 트레이 아이콘을 눌러 뜬 작은 창은 앱 전체가 아니라 팝업만 그린다
const query = new URLSearchParams(window.location.search);
const trayPopup = query.has('tray-popup');
// 펫을 우클릭해 뜬 판(셸 overlay.rs)도 같은 작은 판 창이다
const overlayMenu = query.has('overlay-menu');
if (trayPopup || overlayMenu) document.documentElement.dataset.popup = '';
// 바탕화면 오버레이 창(셸 overlay.rs)은 익스텐션 slot `Desktop.overlay`만 그린다
const desktopOverlay = query.has('desktop-overlay');
if (desktopOverlay) document.documentElement.dataset.desktopOverlay = '';
// 맥 창은 왼쪽 위 신호등을 쓴다 (window.rs `frame`): CSS가 앱 창 버튼을 숨기고 그 자리를 비운다
if (/Mac/.test(navigator.platform || navigator.userAgent)) document.documentElement.dataset.platform = 'mac';

// Apply saved theme before first render (트레이 팝업 표시를 먼저 달아야 투명 창에 바탕을 칠하지 않는다)
initTheme();
// 스크롤바는 내용 위에 겹쳐 그린다 (레이아웃을 밀지 않게)
installOverlayScrollbars();
installGradCycle();

const handleGlobalError = (error: unknown, info: React.ErrorInfo) => {
    console.error('[ErrorBoundary] Uncaught error:', error);
    console.error('[ErrorBoundary] Component stack:', info.componentStack);
};

// 고른 언어 파일을 읽은 뒤 그린다 (실패해도 영어로 그린다)
i18nReady.finally(() => {
    const container = document.getElementById('root');
    if (!container) throw new Error('Missing #root');
    const root = ReactDOM.createRoot(container);
    root.render(
        // 우클릭은 크래시 화면·트레이 창까지 앱 전체가 같은 규칙을 따른다
        <ContextMenuProvider>
            <ErrorBoundary FallbackComponent={ErrorFallback} onError={handleGlobalError}>
                {trayPopup ? (
                    <ExtensionProvider surface="tray">
                        <TrayPopup />
                    </ExtensionProvider>
                ) : overlayMenu ? (
                    <OverlayMenu />
                ) : desktopOverlay ? (
                    <ExtensionProvider surface="desktop">
                        <DesktopOverlay />
                    </ExtensionProvider>
                ) : (
                    <React.Suspense fallback={null}>
                        <App />
                    </React.Suspense>
                )}
            </ErrorBoundary>
        </ContextMenuProvider>,
    );
});
