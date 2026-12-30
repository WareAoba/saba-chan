/**
 * 창 크기를 바꾸는 사이 웹뷰가 못 그린 자리는 셸이 칠한 바탕색이 보인다.
 * 테마를 적용하면 그 테마의 --bg-0을 셸에 알려야 흰 바탕이 비치지 않는다.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApi } from '../api/createApi';
import { applyWindowBackdrop, setTheme, WINDOW_BACKDROP_DEFAULTS } from '../utils/themeManager';

describe('창 바탕색', () => {
    beforeEach(() => {
        vi.stubGlobal('api', { windowSetBackground: vi.fn() });
        document.documentElement.style.setProperty('--bg-0', '#e6e8ed');
    });
    afterEach(() => {
        vi.unstubAllGlobals();
        delete document.documentElement.dataset.backdrop;
        delete document.documentElement.dataset.popup;
        document.documentElement.style.removeProperty('--bg-0');
    });

    it('테마를 적용하면 그 테마의 바탕색을 셸에 알린다', () => {
        setTheme('light');
        expect(window.api.windowSetBackground).toHaveBeenCalledWith('#e6e8ed', null);
    });

    it('Windows 재질은 앱 테마를 따르고 자동 모드나 반투명 해제 시 시스템 설정으로 돌아간다', async () => {
        const invoke = vi.fn(async (command, args) =>
            command === 'window_set_backdrop' ? { platform: 'windows', active: args.config.enabled } : undefined,
        );
        const { api } = createApi({ invoke, hub: { dispatch: vi.fn(), on: vi.fn(), live: () => true } });
        vi.stubGlobal('api', api);
        setTheme('light');
        await applyWindowBackdrop({ ...WINDOW_BACKDROP_DEFAULTS, opacity: 0 });
        expect(invoke).toHaveBeenLastCalledWith('window_set_background', { color: '#e6e8ed', theme: 'light' });
        invoke.mockClear();
        await applyWindowBackdrop({ ...WINDOW_BACKDROP_DEFAULTS, brightness: 50 });
        expect(invoke).toHaveBeenCalledTimes(1);
        setTheme('auto');
        expect(invoke).toHaveBeenLastCalledWith('window_set_background', { color: '#e6e8ed', theme: null });
        document.documentElement.style.setProperty('--bg-0', '#0d0e10');
        setTheme('dark');
        expect(invoke).toHaveBeenLastCalledWith('window_set_background', { color: '#0d0e10', theme: 'dark' });
        await applyWindowBackdrop({ ...WINDOW_BACKDROP_DEFAULTS, enabled: false });
        expect(invoke).toHaveBeenLastCalledWith('window_set_background', { color: '#0d0e10', theme: null });
    });

    it('투명한 트레이 팝업은 바탕색을 알리지 않는다', () => {
        document.documentElement.dataset.popup = '';
        setTheme('light');
        expect(window.api.windowSetBackground).not.toHaveBeenCalled();
    });
});
