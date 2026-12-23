/**
 * 새 화면 골격 테스트 (V1 GUI 리메이크).
 *
 * - 상단 탭으로 서버 · 디스코드 · 설정 페이지를 오간다 (모달이 아니라 페이지)
 * - 서버 페이지는 왼쪽 목록 + 오른쪽 상세, 좁은 창에서는 한 열
 * - 목록 줄의 켜기 버튼은 항상 같은 자리에서 handleStart를 부른다
 * - 서버가 없으면 빈 화면 안내와 "서버 추가" 버튼
 */

import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from '../App';
import { SINGLE_COLUMN_MAX_WIDTH } from '../components/servers/ServersPage';
import { ContextMenuProvider } from '../components/ui/ContextMenu';
import { useDiscordStore } from '../stores/useDiscordStore';
import { useServerStore } from '../stores/useServerStore';
import { useSettingsStore } from '../stores/useSettingsStore';
import { useUIStore } from '../stores/useUIStore';
import { markDaemonSwitch } from '../utils/opening';

Element.prototype.scrollIntoView = vi.fn();

// ── shared mock factory ──
function createApiMock(overrides = {}) {
    const base = {
        settingsLoad: vi.fn().mockResolvedValue({
            autoRefresh: false,
            refreshInterval: 2000,
            ipcPort: 57474,
            consoleBufferSize: 2000,
            discordToken: '',
            discordAutoStart: false,
        }),
        settingsSave: vi.fn().mockResolvedValue({ success: true }),
        settingsGetPath: vi.fn().mockResolvedValue('C:\\test\\settings.json'),
        botConfigLoad: vi.fn().mockResolvedValue({
            prefix: '!saba',
            mode: 'local',
            cloud: { relayUrl: '', hostId: '' },
            moduleAliases: {},
            commandAliases: {},
            musicEnabled: false,
        }),
        botConfigSave: vi.fn().mockResolvedValue({ success: true }),
        discordBotStatus: vi.fn().mockResolvedValue({ status: 'stopped', running: false, link: { connected: false, error: '', heard: true } }),
        discordBotStart: vi.fn().mockResolvedValue({ success: true }),
        discordBotStop: vi.fn().mockResolvedValue({ success: true }),
        daemonStatus: vi.fn().mockResolvedValue({ running: true }),
        extensionList: vi.fn().mockResolvedValue({ extensions: [] }),
        moduleList: vi.fn().mockResolvedValue({ modules: [] }),
        moduleGetLocales: vi.fn().mockResolvedValue({}),
        moduleGetMetadata: vi.fn().mockResolvedValue({ metadata: { module_aliases: [], commands: { fields: [] } } }),
        serverList: vi.fn().mockResolvedValue({ servers: [] }),
        // 셸은 늦게 구독한 창에도 마지막 상태를 넘긴다: 데몬이 떠 있던 창은 지난 ready를 opening:false로 받는다
        onStatusUpdate: vi.fn((cb) => cb({ step: 'ready', message: '준비', opening: false })),
        onUpdatesAvailable: vi.fn(),
        onUpdateCompleted: vi.fn(),
        onCloseRequest: vi.fn(),
        onBotRelaunch: vi.fn(),
        offBotRelaunch: vi.fn(),
        onConsolePopoutOpened: vi.fn(),
        onConsolePopoutClosed: vi.fn(),
    };

    const merged = { ...base, ...overrides };
    return new Proxy(merged, {
        get(target, prop) {
            if (typeof prop === 'symbol') return (target as Record<string | symbol, unknown>)[prop];
            if (!(prop in target)) {
                (target as Record<string, unknown>)[prop] = vi.fn().mockResolvedValue({});
            }
            return (target as Record<string, unknown>)[prop];
        },
    });
}

// ── lifecycle helpers ──
beforeEach(() => {
    vi.clearAllMocks();
    vi.useRealTimers();
    window.showToast = vi.fn();
    useUIStore.getState()._resetForTest();
    useSettingsStore.getState()._resetForTest();
    useDiscordStore.getState()._resetForTest();
    useServerStore.getState()._resetForTest();
});

afterEach(() => {
    vi.restoreAllMocks();
});

const twoServers = {
    servers: [
        { id: 'srv-1', name: 'Alpha', module: 'palworld', status: 'running', start_time: Math.floor(Date.now() / 1000) - 60 },
        { id: 'srv-2', name: 'Beta', module: 'palworld', status: 'stopped' },
    ],
};
const palworld = { modules: [{ name: 'palworld', version: '1.0.0', commands: { fields: [] } }] };

async function boot(overrides = {}, width = 1280) {
    Object.defineProperty(window, 'innerWidth', { value: width, writable: true, configurable: true });
    window.api = createApiMock(overrides) as unknown as typeof window.api;
    await act(async () => {
        render(
            <ContextMenuProvider allowNative={false}>
                <App />
            </ContextMenuProvider>,
        );
    });
    await waitFor(() => expect(document.querySelector('.appbar')).not.toBeNull(), { timeout: 8000 });
}

describe('상단 탭 페이지 전환', () => {
    it('디스코드 · 설정 탭이 같은 창 안의 페이지로 열린다', async () => {
        await boot({ serverList: vi.fn().mockResolvedValue(twoServers), moduleList: vi.fn().mockResolvedValue(palworld) });

        // 서버 · 디스코드 · 작업 기록 · 설정
        const tabs = document.querySelectorAll('.appbar-tab');
        expect(tabs).toHaveLength(4);

        await act(async () => fireEvent.click(tabs[1]));
        await waitFor(() => expect(document.querySelector('.discord-page')).not.toBeNull());
        // 왼쪽 메뉴 + 오른쪽 화면 (연결 화면이 먼저)
        expect(document.querySelector('.dc-nav')).not.toBeNull();
        expect(document.querySelector('.dc-hero')).not.toBeNull();

        await act(async () => fireEvent.click(tabs[2]));
        await waitFor(() => expect(document.querySelector('.activity-page')).not.toBeNull());

        await act(async () => fireEvent.click(tabs[3]));
        await waitFor(() => expect(document.querySelector('.settings-page')).not.toBeNull(), { timeout: 4000 });
    }, 20000);

    it('열지 않은 탭도 미리 그려 두고, 떠난 탭은 지우지 않고 숨겨 둔다', async () => {
        // 오프닝 없이 열리게(PC를 바꿔 다시 연 창처럼) 해서 오프닝이 끝난 뒤의 상태를 본다
        markDaemonSwitch();
        await boot({ serverList: vi.fn().mockResolvedValue(twoServers), moduleList: vi.fn().mockResolvedValue(palworld) });
        // 아직 열지 않은 설정 화면이 이미 그려져 숨어 있다 (처음 열 때 기다리지 않게)
        await waitFor(() => expect(document.querySelector('.settings-page')).not.toBeNull(), { timeout: 4000 });
        expect(document.querySelector('.settings-page')?.closest('[hidden]')).not.toBeNull();

        const tabs = document.querySelectorAll('.appbar-tab');
        await act(async () => fireEvent.click(tabs[1]));
        const discord = document.querySelector('.discord-page');
        expect(discord?.closest('[hidden]')).toBeNull();

        // 다른 탭에 갔다 와도 같은 화면(그린 결과)을 다시 보인다
        await act(async () => fireEvent.click(tabs[3]));
        expect(discord?.isConnected).toBe(true);
        expect(discord?.closest('[hidden]')).not.toBeNull();
        expect(document.querySelector('.settings-page')?.closest('[hidden]')).toBeNull();
        await act(async () => fireEvent.click(tabs[1]));
        expect(document.querySelector('.discord-page')).toBe(discord);
        expect(discord?.closest('[hidden]')).toBeNull();
    }, 20000);

    it('숨겨 둔 탭에 돌아오면 다시 연 것처럼 새로 읽는다 (작업 기록·설정 바로 가기)', async () => {
        markDaemonSwitch();
        const auditList = vi.fn().mockResolvedValue({ entries: [] });
        await boot({ auditList });
        const tabs = document.querySelectorAll('.appbar-tab');
        await act(async () => fireEvent.click(tabs[2]));
        await waitFor(() => expect(auditList).toHaveBeenCalled());
        const before = auditList.mock.calls.length;
        await act(async () => fireEvent.click(tabs[0]));
        await act(async () => fireEvent.click(tabs[2]));
        await waitFor(() => expect(auditList.mock.calls.length).toBeGreaterThan(before));

        // 설정 바로 가기(업데이트)로 연 뒤 다른 칸으로 옮겨 떠났다가, 같은 바로 가기로 다시 오면 그 칸이 열린다
        act(() => useUIStore.getState().openSettings('update'));
        await waitFor(() => expect(document.querySelector('.settings-page')?.closest('[hidden]')).toBeNull(), { timeout: 4000 });
        const storage = () => document.querySelector('.settings-page [role="tab"][aria-selected="true"]');
        await waitFor(() => expect(storage()).not.toBeNull());
        const first = storage()?.textContent;
        const other = Array.from(document.querySelectorAll('.settings-page [role="tab"]')).find(
            (b) => b.textContent !== first,
        );
        expect(other).toBeTruthy();
        await act(async () => fireEvent.click(other as Element));
        await waitFor(() => expect(storage()?.textContent).not.toBe(first));
        await act(async () => fireEvent.click(tabs[0]));
        act(() => useUIStore.getState().openSettings('update'));
        await waitFor(() => expect(storage()?.textContent).toBe(first));
    }, 20000);

    it('다른 탭으로 가면 열어 둔 데몬 팝오버를 닫는다', async () => {
        await boot();
        act(() => useUIStore.getState().setShowBackgroundSection(true));
        await act(async () => fireEvent.click(document.querySelectorAll('.appbar-tab')[2]));
        await waitFor(() => expect(useUIStore.getState().showBackgroundSection).toBe(false));
    }, 20000);

    it('openSettings(update) 요청은 설정 페이지로 이동한다', async () => {
        await boot();
        act(() => useUIStore.getState().openSettings('update'));
        await waitFor(() => expect(document.querySelector('.settings-page')).not.toBeNull(), { timeout: 4000 });
        expect(useUIStore.getState().activeTab).toBe('settings');
    }, 20000);
});

describe('서버 페이지', () => {
    it('목록 + 상세가 함께 보이고 첫 서버가 선택된다', async () => {
        await boot({ serverList: vi.fn().mockResolvedValue(twoServers), moduleList: vi.fn().mockResolvedValue(palworld) });
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        await waitFor(() => expect(document.querySelector('.server-detail h1')?.textContent).toBe('Alpha'));
        expect(document.querySelector('.server-row.selected')?.textContent).toContain('Alpha');
    }, 20000);

    it('다른 줄을 누르면 상세가 그 서버로 바뀐다', async () => {
        await boot({ serverList: vi.fn().mockResolvedValue(twoServers), moduleList: vi.fn().mockResolvedValue(palworld) });
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        await act(async () => fireEvent.click(document.querySelectorAll('.server-row')[1]));
        await waitFor(() => expect(document.querySelector('.server-detail h1')?.textContent).toBe('Beta'));
    }, 20000);

    it('꺼진 서버 줄의 켜기 버튼은 데몬 시작 API를 부른다', async () => {
        const instanceStart = vi.fn().mockResolvedValue({ success: true });
        await boot({
            serverList: vi.fn().mockResolvedValue(twoServers),
            moduleList: vi.fn().mockResolvedValue(palworld),
            instanceStart,
        });
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        const startBtn = document.querySelectorAll('.server-row')[1].querySelector('.server-row-action.action-start');
        expect(startBtn).not.toBeNull();
        await act(async () => fireEvent.click(startBtn as Element));
        await waitFor(() => expect(instanceStart).toHaveBeenCalledWith('srv-2'));
    }, 20000);

    it('이미 켜는 중이면 실패 대신 안내 토스트를 띄우고 켜는 중 표시를 유지한다', async () => {
        const instanceStart = vi.fn().mockResolvedValue({ success: false, error_code: 'start_in_progress' });
        await boot({
            serverList: vi.fn().mockResolvedValue(twoServers),
            moduleList: vi.fn().mockResolvedValue(palworld),
            instanceStart,
        });
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        const toast = vi.spyOn(window, 'showToast');
        const startBtn = document.querySelectorAll('.server-row')[1].querySelector('.server-row-action.action-start');
        await act(async () => fireEvent.click(startBtn as Element));
        await waitFor(() => expect(instanceStart).toHaveBeenCalled());
        await waitFor(() => expect(toast).toHaveBeenCalledWith(expect.stringContaining('Beta'), 'info', 3000, undefined));
        expect(toast).not.toHaveBeenCalledWith(expect.any(String), 'error', expect.anything());
    }, 20000);

    it('좁은 창에서는 목록만 보이고, 줄을 누르면 상세와 돌아가기 버튼이 보인다', async () => {
        await boot(
            { serverList: vi.fn().mockResolvedValue(twoServers), moduleList: vi.fn().mockResolvedValue(palworld) },
            SINGLE_COLUMN_MAX_WIDTH - 100,
        );
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        expect(document.querySelector('.server-detail')).toBeNull();
        await act(async () => fireEvent.click(document.querySelectorAll('.server-row')[0]));
        await waitFor(() => expect(document.querySelector('.server-detail')).not.toBeNull());
        expect(document.querySelector('.server-list-pane')).toBeNull();
        await act(async () => fireEvent.click(document.querySelector('.detail-back') as HTMLElement));
        await waitFor(() => expect(document.querySelector('.server-list-pane')).not.toBeNull());
    }, 20000);

    /** CLI에서 GUI로 전환하며 고른 서버(`app:openServer`)는 좁은 창에서도 목록이 아니라 그 서버 상세로 연다 */
    it('바깥에서 연 서버는 좁은 창에서도 상세로 보인다', async () => {
        let openServer!: (arg: { instanceId: string }) => void;
        await boot(
            {
                serverList: vi.fn().mockResolvedValue(twoServers),
                moduleList: vi.fn().mockResolvedValue(palworld),
                onOpenServer: vi.fn((cb) => {
                    openServer = cb;
                    return () => {};
                }),
            },
            SINGLE_COLUMN_MAX_WIDTH - 100,
        );
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        await act(async () => openServer({ instanceId: 'srv-2' }));
        await waitFor(() => expect(document.querySelector('.server-detail h1')?.textContent).toBe('Beta'));
        expect(document.querySelector('.server-list-pane')).toBeNull();
    }, 20000);

    it('좁은 창에서 목록 우클릭 메뉴의 설정을 고르면 상세로 넘어간다', async () => {
        await boot(
            { serverList: vi.fn().mockResolvedValue(twoServers), moduleList: vi.fn().mockResolvedValue(palworld) },
            SINGLE_COLUMN_MAX_WIDTH - 100,
        );
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        fireEvent.contextMenu(document.querySelectorAll('.server-row')[1], { clientX: 10, clientY: 10 });
        await act(async () => fireEvent.click(screen.getByRole('menuitem', { name: 'Settings' })));
        await waitFor(() => expect(document.querySelector('.server-detail h1')?.textContent).toBe('Beta'));
        expect(document.querySelector('.server-list-pane')).toBeNull();
    }, 20000);

    it('서버가 없으면 처음 시작하기 가이드를, 닫으면 빈 화면 안내와 서버 추가 버튼을 보여준다', async () => {
        await boot();
        await waitFor(() => expect(document.querySelector('.guide-card')).not.toBeNull(), { timeout: 8000 });
        await act(async () => fireEvent.click(document.querySelector('.guide-close') as HTMLElement));
        await waitFor(() => expect(document.querySelector('.empty-state')).not.toBeNull(), { timeout: 8000 });
        await act(async () => fireEvent.click(document.querySelector('.empty-state .btn-primary') as HTMLElement));
        expect(useUIStore.getState().showModuleManager).toBe(true);
    }, 20000);

    /** GUI를 띄운 프로그램의 job이 떼어 내기를 막아 데몬이 그 안에서 돌면, 그 프로그램이 꺼질 때 데몬도 꺼진다: 상단 바에 경고 */
    it('데몬이 GUI를 띄운 프로그램에 묶여 돌면 상단 바에 경고를 띄운다', async () => {
        await boot({ daemonStatus: vi.fn().mockResolvedValue({ running: true, in_parent_job: true }) });
        await waitFor(() => expect(document.querySelector('.appbar-parent-job')).not.toBeNull(), { timeout: 8000 });
        const toast = vi.spyOn(window, 'showToast');
        await act(async () => fireEvent.click(document.querySelector('.appbar-parent-job') as HTMLElement));
        expect(toast).toHaveBeenCalledWith(expect.stringContaining('Start menu'), 'warning', 10000, undefined);
    }, 20000);

    it('평소에는 묶임 경고가 없다', async () => {
        await boot();
        await new Promise((r) => setTimeout(r, 300));
        expect(document.querySelector('.appbar-parent-job')).toBeNull();
    }, 20000);

    it('목록 줄을 우클릭하면 그 서버의 켜기/끄기·설정·삭제 메뉴가 뜨고, 켜기는 데몬 시작 API를 부른다', async () => {
        const instanceStart = vi.fn().mockResolvedValue({ success: true });
        await boot({
            serverList: vi.fn().mockResolvedValue(twoServers),
            moduleList: vi.fn().mockResolvedValue(palworld),
            instanceStart,
        });
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        const labels = () => [...document.querySelectorAll('[role="menuitem"] .context-menu-label')].map((x) => x.textContent);

        fireEvent.contextMenu(document.querySelectorAll('.server-row')[0], { clientX: 10, clientY: 10 });
        expect(labels()).toEqual(expect.arrayContaining(['Stop', 'Restart', 'Settings', 'Delete']));
        fireEvent.keyDown(document, { key: 'Escape' });

        fireEvent.contextMenu(document.querySelectorAll('.server-row')[1], { clientX: 10, clientY: 10 });
        expect(labels()).toEqual(expect.arrayContaining(['Start', 'Settings', 'Delete']));
        expect(labels()).not.toContain('Restart');
        await act(async () => fireEvent.click(screen.getByRole('menuitem', { name: 'Start' })));
        await waitFor(() => expect(instanceStart).toHaveBeenCalledWith('srv-2'));
    }, 20000);

    it('우클릭 메뉴의 설정은 그 서버 상세의 설정 탭을 연다', async () => {
        await boot({ serverList: vi.fn().mockResolvedValue(twoServers), moduleList: vi.fn().mockResolvedValue(palworld) });
        await waitFor(() => expect(document.querySelectorAll('.server-row')).toHaveLength(2), { timeout: 8000 });
        act(() => useUIStore.getState().showServerTab('srv-2', 'settings'));
        await waitFor(() => expect(document.querySelector('.server-detail h1')?.textContent).toBe('Beta'));
        await waitFor(() =>
            expect(document.querySelector('.segmented-item.active')?.textContent).toMatch(/Settings/),
        );
    }, 20000);
});

describe('창 닫기 요청', () => {
    it('받자마자 셸에 받았다고 답한다 (렌더러가 멈췄는지 셸이 알 수 있게, L18c)', async () => {
        let onClose!: () => void;
        const closeResponse = vi.fn();
        await boot({
            onCloseRequest: vi.fn((cb) => {
                onClose = cb;
                return () => {};
            }),
            closeResponse,
        });
        act(() => onClose());
        expect(closeResponse).toHaveBeenCalledWith('ack');
    });
});
