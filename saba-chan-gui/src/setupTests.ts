// vitest-dom adds custom matchers for asserting on DOM nodes.
// allows you to do things like:
// expect(element).toHaveTextContent(/react/i)
// learn more: https://github.com/testing-library/jest-dom
import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import i18n from 'i18next';
import { initReactI18next } from 'react-i18next';
import { afterEach, type Mock, vi } from 'vitest';
import enCommon from '../../locales/en/common.json';
import enGui from '../../locales/en/gui.json';
import koCommon from '../../locales/ko/common.json';
import koGui from '../../locales/ko/gui.json';

// Cleanup after each test case (e.g. clearing jsdom)
afterEach(() => {
    cleanup();
});

// jsdom 31부터 스타일시트의 animation-name을 계산해 돌려준다. jsdom은 애니메이션을 돌리지 않아 animationend가 오지 않으므로,
// 닫힘 애니메이션을 기다리는 Radix(Dialog·Select 등)가 닫힌 뒤에도 남는다. 시험에서는 애니메이션·전환을 끈다
const noMotion = document.createElement('style');
noMotion.textContent = '*, *::before, *::after { animation: none !important; transition: none !important; }';
document.head.appendChild(noMotion);

// i18n 초기화 (테스트 환경용 - 영어로 설정)
const initializeTestI18n = async () => {
    if (!i18n.isInitialized) {
        await i18n.use(initReactI18next).init({
            resources: {
                en: {
                    common: enCommon,
                    gui: enGui,
                },
                ko: {
                    common: koCommon,
                    gui: koGui,
                },
            },
            lng: 'en', // 테스트 환경은 영어로 설정
            fallbackLng: 'en',
            defaultNS: 'gui',
            interpolation: {
                escapeValue: false,
            },
        });
    }
};

// 동기 초기화 (테스트 시작 전)
initializeTestI18n();

// 테스트 환경에서 재시도 경고 억제 (에러는 유지)
const originalConsoleWarn = console.warn;

console.warn = (...args) => {
    const msg = args.join(' ');
    // retry 로그만 억제
    if (!msg.includes('Attempt') && !msg.includes('failed, retrying') && !msg.includes('Daemon not ready')) {
        originalConsoleWarn(...args);
    }
};

// Mock window.api globally (jsdom 환경에서만)
if (typeof window !== 'undefined') {
    // matchMedia mock — themeManager.ts에서 사용
    // plain function (not vi.fn) so vi.clearAllMocks() won't wipe the implementation
    Object.defineProperty(window, 'matchMedia', {
        writable: true,
        configurable: true,
        value: (query: string) => ({
            matches: query === '(prefers-color-scheme: dark)',
            media: query,
            onchange: null,
            addListener: () => {},
            removeListener: () => {},
            addEventListener: () => {},
            removeEventListener: () => {},
            dispatchEvent: () => false,
        }),
    });

    // Proxy-based mock: any unregistered property returns vi.fn().mockResolvedValue({})
    const baseMocks: Record<string, Mock> = {
        settingsLoad: vi.fn(),
        settingsSave: vi.fn(),
        settingsGetPath: vi.fn(),
        botConfigLoad: vi.fn(),
        botConfigSave: vi.fn(),
        discordBotStatus: vi.fn(),
        discordBotStart: vi.fn(),
        discordBotStop: vi.fn(),
        serverList: vi.fn(),
        moduleList: vi.fn(),
        getServers: vi.fn(),
        getModules: vi.fn(),
        daemonStatus: vi.fn(),
        onStatusUpdate: vi.fn(),
        onUpdatesAvailable: vi.fn(),
        onUpdateCompleted: vi.fn(),
        onCloseRequest: vi.fn(),
        onConsolePopoutOpened: vi.fn(),
        onConsolePopoutClosed: vi.fn(),
        moduleGetLocales: vi.fn(),
        moduleGetMetadata: vi.fn(),
    };
    // 실제 window.api(createApi)는 모든 메서드를 갖는다. 테스트가 일부만 넣은 mock도 빠진 메서드는 빈 응답으로 채운다
    const withDefaults = (target: object) =>
        new Proxy(target as Record<string, unknown>, {
            get(t, prop: string | symbol) {
                if (typeof prop === 'symbol' || prop in t) return Reflect.get(t, prop);
                const fn = vi.fn().mockResolvedValue({});
                t[prop] = fn;
                return fn;
            },
        }) as unknown as typeof window.api;
    let api = withDefaults(baseMocks);
    Object.defineProperty(window, 'api', {
        configurable: true,
        get: () => api,
        set: (next: typeof window.api | undefined) => {
            api = next && typeof next === 'object' ? withDefaults(next) : (next as unknown as typeof window.api);
        },
    });

    global.window.showToast = vi.fn();
}

// jsdom에 캔버스 구현이 없을 때는 그리기를 지원하지 않는 브라우저처럼 응답한다.
if (typeof CanvasRenderingContext2D === 'undefined') {
    HTMLCanvasElement.prototype.getContext = () => null;
}

// jsdom에 없는 요소 메서드 (Radix Select가 연 목록에서 고른 항목으로 스크롤하고 포인터를 잡는다)
Element.prototype.scrollIntoView ??= () => {};
Element.prototype.hasPointerCapture ??= () => false;
Element.prototype.releasePointerCapture ??= () => {};
