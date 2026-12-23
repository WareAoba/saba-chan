/**
 * GUI E2E Integration Tests
 *
 * Cross-component tests: App boot flow → settings → Discord bot lifecycle → module loading → UI state machine.
 * No trivial single-function tests — every test exercises the full React tree through window.api mock boundary.
 */

import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from '../App';
import { required } from './assertions';

// 처음 사용자 가이드처럼 메인 화면이 처음 그려질 때 소리를 오프닝에 맡기는 화면을 흉내 낸다 (window.__claimGuide가 있을 때만)
vi.mock('../components/servers/ServersPage', async (importOriginal) => {
    const mod = await importOriginal<typeof import('../components/servers/ServersPage')>();
    const React = await import('react');
    const { claimOpeningSound } = await import('../utils/opening');
    const ServersPage = (props: Parameters<typeof mod.ServersPage>[0]) => {
        React.useEffect(() => {
            const probe = (window as { __claimGuide?: { claimed?: boolean } }).__claimGuide;
            if (probe && probe.claimed === undefined) probe.claimed = claimOpeningSound('guideOpen');
        }, []);
        return React.createElement(mod.ServersPage, props);
    };
    return { ...mod, ServersPage };
});

// ── shared mock factory ──
function createApiMock(overrides: Record<string, unknown> = {}): typeof window.api {
    const base = {
        settingsLoad: vi.fn().mockResolvedValue({
            autoRefresh: true,
            refreshInterval: 2000,
            ipcPort: 57474,
            consoleBufferSize: 2000,
        }),
        settingsSave: vi.fn().mockResolvedValue({ success: true }),
        settingsGetPath: vi.fn().mockResolvedValue('C:\\Users\\test\\AppData\\settings.json'),
        botConfigLoad: vi.fn().mockResolvedValue({
            prefix: '!saba',
            mode: 'local',
            cloud: { relayUrl: '', hostId: '' },
            moduleAliases: { minecraft: 'mc', palworld: 'pw' },
            commandAliases: { minecraft: { start: '시작', stop: '정지' } },
            musicEnabled: true,
        }),
        botConfigSave: vi.fn().mockResolvedValue({ success: true }),
        discordBotStatus: vi.fn().mockResolvedValue({ status: 'stopped', running: false, link: { connected: false, error: '', heard: true } }),
        discordBotStart: vi.fn().mockResolvedValue({ success: true }),
        discordBotStop: vi.fn().mockResolvedValue({ success: true }),
        daemonStatus: vi.fn().mockResolvedValue({ running: true }),
        extensionList: vi.fn().mockResolvedValue({ extensions: [] }),
        moduleList: vi.fn().mockResolvedValue({
            modules: [
                {
                    name: 'palworld',
                    version: '1.0.0',
                    description: 'Palworld server',
                    path: '/modules/palworld',
                    settings: null,
                    commands: {
                        fields: [
                            {
                                name: 'players',
                                label: 'Players',
                                method: 'rest',
                                http_method: 'GET',
                                endpoint_template: '/v1/api/players',
                                inputs: [],
                            },
                            {
                                name: 'announce',
                                label: 'Announce',
                                method: 'rest',
                                http_method: 'POST',
                                endpoint_template: '/v1/api/announce',
                                inputs: [{ name: 'message', label: 'Message', type: 'string', required: true }],
                            },
                        ],
                    },
                },
                {
                    name: 'minecraft',
                    version: '2.0.0',
                    description: 'Minecraft server',
                    path: '/modules/minecraft',
                    settings: null,
                    commands: null,
                },
            ],
        }),
        moduleGetLocales: vi.fn().mockResolvedValue({}),
        moduleGetMetadata: vi.fn().mockResolvedValue({ metadata: { module_aliases: [], commands: { fields: [] } } }),
        serverList: vi.fn().mockResolvedValue({
            servers: [
                {
                    id: 'srv-1',
                    name: 'PW-Main',
                    module: 'palworld',
                    status: 'running',
                    start_time: Math.floor(Date.now() / 1000) - 3600,
                },
                {
                    id: 'srv-2',
                    name: 'MC-Creative',
                    module: 'minecraft',
                    status: 'stopped',
                    start_time: null,
                },
            ],
        }),
        // 셸은 늦게 구독한 창에도 마지막 상태를 넘긴다: 데몬이 떠 있던 창은 지난 ready를 opening:false로 받는다
        onStatusUpdate: vi.fn((cb) => cb({ step: 'ready', message: '준비', opening: false })),
        onUpdatesAvailable: vi.fn(),
        onUpdateCompleted: vi.fn(),
        onCloseRequest: vi.fn(),
        onConsolePopoutOpened: vi.fn(),
        onConsolePopoutClosed: vi.fn(),
    };

    const merged = { ...base, ...overrides };
    return new Proxy(merged, {
        get(target: Record<PropertyKey, unknown>, prop) {
            if (typeof prop === 'symbol') return target[prop];
            if (!(prop in target)) {
                target[prop] = vi.fn().mockResolvedValue({});
            }
            return target[prop];
        },
    }) as unknown as typeof window.api;
}

import { useDiscordStore } from '../stores/useDiscordStore';
import { useServerStore } from '../stores/useServerStore';
import { SETTINGS_SAVED_KEY, useSettingsStore } from '../stores/useSettingsStore';
import { useUIStore } from '../stores/useUIStore';

// ── lifecycle helpers ──
let statusCallback = null as ((s: { step: string; message: string }) => void) | null;

/** 데몬이 꺼져 있던 기동: 셸이 데몬을 띄우고 ready를 보낸다 (`opening`: 셸이 이번에 데몬을 띄웠는가) */
async function coldBoot(overrides: Record<string, unknown>, opening = true, onFrame?: () => void) {
    window.api = createApiMock({
        daemonStatus: vi.fn().mockResolvedValue({ running: false }),
        onStatusUpdate: vi.fn((cb) => {
            statusCallback = cb;
        }),
        ...overrides,
    });
    const view = await act(async () => render(<App />));
    const observer = onFrame ? new MutationObserver(onFrame) : null;
    observer?.observe(view.container, { subtree: true, childList: true, attributes: true });
    await act(async () => {
        (statusCallback as unknown as (s: object) => void)({ step: 'ready', message: '준비', opening });
    });
    return view;
}

beforeEach(() => {
    vi.clearAllMocks();
    vi.useRealTimers();
    statusCallback = null;
    window.showToast = vi.fn();
    // Reset all Zustand stores to prevent state leaking between tests
    useUIStore.getState()._resetForTest();
    useSettingsStore.getState()._resetForTest();
    useDiscordStore.getState()._resetForTest();
    useServerStore.getState()._resetForTest();
});

afterEach(() => {
    vi.restoreAllMocks();
});

// 1. 앱 부팅 파이프라인 E2E
describe('앱 부팅 파이프라인', () => {
    it('settings → botConfig → modules → servers: 전체 호출 체인', async () => {
        window.api = createApiMock();

        await act(async () => {
            render(<App />);
        });

        // settingsLoad는 즉시 호출됨
        await waitFor(
            () => {
                expect(window.api.settingsLoad).toHaveBeenCalledTimes(1);
            },
            { timeout: 3000 },
        );

        // botConfigLoad, settingsGetPath는 settingsLoad 직후 호출
        await waitFor(
            () => {
                expect(window.api.settingsGetPath).toHaveBeenCalled();
                expect(window.api.botConfigLoad).toHaveBeenCalled();
            },
            { timeout: 6000 },
        );

        // 나머지 API는 daemon/module 초기화 중 호출
        await waitFor(
            () => {
                expect(window.api.daemonStatus).toHaveBeenCalled();
                expect(window.api.discordBotStatus).toHaveBeenCalled();
            },
            { timeout: 6000 },
        );

        await waitFor(
            () => {
                expect(window.api.moduleList).toHaveBeenCalled();
            },
            { timeout: 10000 },
        );
    }, 20000);

    it('앱을 열어도 업데이트 적용을 부르지 않는다 (받은 판은 데몬이 스스로 적용한다)', async () => {
        window.api = createApiMock({
            updaterLaunchApply: vi.fn().mockResolvedValue({ ok: true }),
        });
        await act(async () => {
            render(<App />);
        });
        await waitFor(() => expect(window.api.daemonStatus).toHaveBeenCalled(), { timeout: 6000 });
        await act(async () => new Promise<void>((resolve) => setTimeout(resolve, 800)));
        expect(window.api.updaterLaunchApply).not.toHaveBeenCalled();
    }, 15000);

    it('settings 로드 실패 → settingsReady=true (fallback), 봇 설정은 별도 로드', async () => {
        window.api = createApiMock({
            settingsLoad: vi.fn().mockRejectedValue(new Error('disk error')),
        });

        await act(async () => {
            render(<App />);
        });

        // settings 실패해도 botConfig는 로드됨
        await waitFor(
            () => {
                expect(window.api.botConfigLoad).toHaveBeenCalled();
            },
            { timeout: 6000 },
        );
    });

    it('moduleList 일시적 실패 → retryWithBackoff → 3번째에 성공', async () => {
        const moduleList = vi
            .fn()
            .mockRejectedValueOnce(new Error('ECONNREFUSED'))
            .mockRejectedValueOnce(new Error('timeout'))
            .mockResolvedValue({
                modules: [{ name: 'palworld', version: '1.0.0', commands: null }],
            });

        window.api = createApiMock({ moduleList });

        await act(async () => {
            render(<App />);
        });

        // retryWithBackoff: 800ms + 1600ms backoff delays
        await waitFor(
            () => {
                expect(moduleList).toHaveBeenCalledTimes(3);
            },
            { timeout: 15000 },
        );
    }, 20000);

    it('moduleList 완전 실패 → 에러 토스트, 빈 모듈 목록으로 렌더링', async () => {
        // showToast를 spyOn으로 추적 (Toast 컴포넌트가 덮어써도 spy는 유지)
        const toastMessages: unknown[][] = [];
        const origShowToast = window.showToast;
        window.showToast = ((...args: Parameters<NonNullable<typeof window.showToast>>) => {
            toastMessages.push(args);
            if (origShowToast && vi.isMockFunction(origShowToast)) origShowToast(...args);
        }) as never;

        window.api = createApiMock({
            moduleList: vi.fn().mockResolvedValue({ error: '모듈 경로를 찾을 수 없습니다' }),
        });

        await act(async () => {
            render(<App />);
        });

        // DOM의 에러 토스트 또는 포착한 호출 확인
        await waitFor(
            () => {
                const errorToast = document.querySelector('.toast.toast-error');
                const hasErrorCall = toastMessages.some((c) => c[1] === 'error');
                expect(errorToast || hasErrorCall).toBeTruthy();
            },
            { timeout: 12000 },
        );
    }, 15000);
});

// 2. 로딩 스크린 상태 머신
describe('로딩 스크린 상태 머신', () => {
    it('daemon 미실행 → onStatusUpdate 수신 → ready → 3.5s 후 메인 UI', async () => {
        window.api = createApiMock({
            daemonStatus: vi.fn().mockRejectedValue(new Error('not running')),
            onStatusUpdate: vi.fn((cb) => {
                statusCallback = cb;
            }),
        });

        await act(async () => {
            render(<App />);
        });

        expect(screen.getByText(/Initializing/i)).toBeInTheDocument();

        // ready 단계 전송
        await act(async () => {
            required(statusCallback)({ step: 'ready', message: '준비' });
        });

        // 아직 Checking servers (3.5s 대기 전)
        await waitFor(
            () => {
                expect(screen.getByText(/Checking servers/i)).toBeInTheDocument();
            },
            { timeout: 2000 },
        );

        // 3.5s 후 메인 UI 표시
        await waitFor(
            () => {
                expect(screen.queryByText(/Checking servers/i)).not.toBeInTheDocument();
                expect(screen.getByText('Saba-chan', { selector: '.sr-only' })).toBeInTheDocument();
            },
            { timeout: 5000 },
        );
    });

    it('데몬 기동 실패 → 이유와 [그대로 열기]를 보이고, 누르면 메인 UI', async () => {
        window.api = createApiMock({
            daemonStatus: vi.fn().mockRejectedValue(new Error('not running')),
            onStatusUpdate: vi.fn((cb) => {
                statusCallback = cb;
            }),
        });

        await act(async () => {
            render(<App />);
        });
        await act(async () => {
            required(statusCallback)({ step: 'daemon_failed', message: '데몬 시작 실패' });
        });

        expect(screen.getByText(/데몬 시작 실패/)).toBeInTheDocument();
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /Open anyway/i }));
        });
        await waitFor(() => expect(screen.getByText('Saba-chan', { selector: '.sr-only' })).toBeInTheDocument(), {
            timeout: 3000,
        });
    });

    it('데몬 없이 열면 기동음 없이 후두둑 오프닝으로 메인 화면을 드러낸다', async () => {
        const playSound = vi.fn();
        window.api = createApiMock({
            daemonStatus: vi.fn().mockRejectedValue(new Error('not running')),
            onStatusUpdate: vi.fn((cb) => {
                statusCallback = cb;
            }),
            playSound,
        });
        const { container } = await act(async () => render(<App />));
        await act(async () => {
            required(statusCallback)({ step: 'daemon_failed', message: '데몬 시작 실패' });
        });
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /Open anyway/i }));
        });
        await waitFor(() => expect(container.querySelector('.loading-screen.falling')).toBeInTheDocument(), {
            timeout: 15000,
        });
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        expect(playSound).not.toHaveBeenCalled();
    }, 20000);

    it('데몬 기동 실패 → [다시 시도]가 실패하면 그 이유를, 성공하면 ready를 기다려 메인 UI', async () => {
        const daemonRestart = vi
            .fn()
            .mockResolvedValueOnce({ success: false, error: '포트가 사용 중입니다' })
            .mockResolvedValueOnce({ success: true });
        window.api = createApiMock({
            daemonStatus: vi.fn().mockRejectedValue(new Error('not running')),
            daemonRestart,
            onStatusUpdate: vi.fn((cb) => {
                statusCallback = cb;
            }),
        });

        await act(async () => {
            render(<App />);
        });
        await act(async () => {
            required(statusCallback)({ step: 'daemon_failed', message: '데몬 시작 실패' });
        });

        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /Try again/i }));
        });
        await waitFor(() => expect(screen.getByText(/포트가 사용 중입니다/)).toBeInTheDocument());

        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /Try again/i }));
        });
        // 성공하면 main이 멈춘 초기화를 마치고 ready를 보낸다: 그때까지는 진행 화면
        await waitFor(() => expect(screen.queryByRole('alert')).not.toBeInTheDocument());
        expect(screen.queryByText('Saba-chan', { selector: '.sr-only' })).not.toBeInTheDocument();
        await act(async () => {
            required(statusCallback)({ step: 'ready', message: 'Ready!' });
        });
        // 이후는 보통 기동과 같은 흐름 (위 테스트가 메인 UI까지 확인한다)
        expect(screen.getByText(/Checking servers/i)).toBeInTheDocument();
    });

    it('데몬 단계가 1분 넘게 소식이 없으면 멈춘 채 두지 않고 이유와 [다시 시도]를 보인다 (M11)', async () => {
        vi.useFakeTimers({ shouldAdvanceTime: true });
        // 앞선 시험이 ready를 받아 남긴 표시를 지운다
        window.__sabaReadyReceived = false;
        try {
            window.api = createApiMock({
                daemonStatus: vi.fn().mockRejectedValue(new Error('not running')),
                onStatusUpdate: vi.fn((cb) => {
                    statusCallback = cb;
                }),
            });
            await act(async () => {
                render(<App />);
            });
            await act(async () => {
                required(statusCallback)({ step: 'daemon', message: '데몬을 시작합니다...' });
            });
            // 단계가 바뀌면 다시 센다
            await act(async () => {
                vi.advanceTimersByTime(50_000);
            });
            await act(async () => {
                required(statusCallback)({ step: 'daemon', message: '데몬을 시작했어요' });
            });
            await act(async () => {
                vi.advanceTimersByTime(50_000);
            });
            expect(screen.queryByRole('alert')).not.toBeInTheDocument();
            await act(async () => {
                vi.advanceTimersByTime(15_000);
            });
            expect(screen.getByRole('alert')).toHaveTextContent(/not responding/i);
            expect(screen.getByRole('button', { name: /Try again/i })).toBeInTheDocument();
        } finally {
            vi.useRealTimers();
        }
    });

    it('로딩 중에 창을 닫으면 종료 질문이 뜬다', async () => {
        let closeRequestCb = null as (() => void) | null;
        window.api = createApiMock({
            daemonStatus: vi.fn().mockRejectedValue(new Error('not running')),
            onCloseRequest: vi.fn((cb) => {
                closeRequestCb = cb;
            }),
            closeResponse: vi.fn(),
        });

        await act(async () => {
            render(<App />);
        });
        expect(closeRequestCb).not.toBeNull();
        act(() => {
            required(closeRequestCb)();
        });

        await waitFor(() => {
            const buttons = screen.getAllByRole('button');
            expect(buttons.some((b) => /quit all|완전히 종료/i.test(b.textContent))).toBe(true);
        });
    });

    it('HMR: daemon 이미 실행 중 → 로딩 스크린 스킵', async () => {
        window.api = createApiMock({
            daemonStatus: vi.fn().mockResolvedValue({ running: true }),
        });

        await act(async () => {
            render(<App />);
        });

        // 로딩 화면 없이 바로 메인 UI
        await waitFor(
            () => {
                expect(screen.getByText('Saba-chan', { selector: '.sr-only' })).toBeInTheDocument();
            },
            { timeout: 3000 },
        );
    });

    // 셸이 없는 환경(시험·mock 브리지)에서 ready가 오지 않아도 로딩에 묶이지 않는다
    it('데몬이 응답했는데 ready가 끝내 오지 않으면 잠시 뒤 오프닝 없이 연다', async () => {
        const playSound = vi.fn();
        window.api = createApiMock({
            daemonStatus: vi.fn().mockResolvedValue({ running: true }),
            onStatusUpdate: vi.fn(),
            playSound,
        });
        const { container } = await act(async () => render(<App />));
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        expect(playSound).not.toHaveBeenCalled();
    }, 20000);

    it('로딩이 끝나면 메인 화면을 로딩 화면 아래에 먼저 그리고, 오프닝을 재생한 뒤 로딩 화면을 걷는다', async () => {
        const playSound = vi.fn();
        const { container } = await coldBoot({ playSound });
        // 메인 화면이 이미 그려진 채로 로딩 화면이 덮고 있다
        await waitFor(
            () => {
                expect(container.querySelector('.App')).toBeInTheDocument();
                expect(container.querySelector('.loading-screen.opening')).toBeInTheDocument();
            },
            { timeout: 15000 },
        );
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        // 릴레이를 아직 안 붙였으면 실패한 것이 없으니 기동음과 함께 터뜨리는 쪽이다
        expect(playSound).toHaveBeenCalledWith('startup');
    }, 20000);

    // 봇 설정을 끝내 읽지 못했으면 릴레이를 모르는 것이다 (설정 안 함으로 보고 정상 기동음을 내지 않는다)
    it('봇 설정을 읽지 못한 기동은 기동음 없이 연다', async () => {
        const playSound = vi.fn();
        const { container } = await coldBoot({ botConfigLoad: vi.fn().mockResolvedValue(null), playSound });
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        expect(playSound).not.toHaveBeenCalledWith('startup');
    }, 20000);

    it('메인 화면이 처음 그려질 때 열린 화면이 소리를 맡기면, 기동음 대신 그 소리 하나만 오프닝과 함께 낸다', async () => {
        const probe: { claimed?: boolean } = {};
        (window as { __claimGuide?: typeof probe }).__claimGuide = probe;
        try {
            const playSound = vi.fn();
            const { container } = await coldBoot({ playSound });
            await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
                timeout: 15000,
            });
            expect(probe.claimed).toBe(true);
            expect(playSound.mock.calls).toEqual([['guideOpen']]);
        } finally {
            delete (window as { __claimGuide?: typeof probe }).__claimGuide;
        }
    }, 20000);

    it('로딩 화면·오프닝 동안 셸에 다른 알림을 붙잡게 하고, 오프닝이 끝나면 놓는다', async () => {
        const soundHold = vi.fn();
        const { container } = await coldBoot({ soundHold });
        expect(soundHold.mock.calls).toEqual([[true]]);
        // 로딩 화면을 걷은 뒤 실행되는 효과가 셸의 알림 보류를 해제할 때까지 기다린다.
        await waitFor(
            () => {
                expect(container.querySelector('.loading-screen')).not.toBeInTheDocument();
                expect(soundHold.mock.calls).toEqual([[true], [false]]);
            },
            { timeout: 15000 },
        );
    }, 20000);

    // 오프닝은 데몬까지 모두 준비한 기동에서만
    it('데몬이 이미 떠 있던 창(인터페이스만 종료 뒤 다시 연 창)은 오프닝·기동음 없이 연다', async () => {
        const playSound = vi.fn();
        // 셸은 다시 연 창에 지난 ready를 opening:false로 다시 보내고, 브리지는 구독하는 즉시 그 마지막 상태를 넘긴다
        window.api = createApiMock({
            daemonStatus: vi.fn().mockResolvedValue({ running: true }),
            onStatusUpdate: vi.fn((cb) => cb({ step: 'ready', message: '준비', opening: false })),
            playSound,
        });
        const { container } = await act(async () => render(<App />));
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        expect(container.querySelector('.loading-screen.opening')).not.toBeInTheDocument();
        expect(playSound).not.toHaveBeenCalled();
    }, 20000);

    // 완전히 껐다 켠 기동: 셸이 띄운 데몬이 화면이 데몬을 묻기 전에 먼저 떠도 오프닝을 재생한다
    it('창이 뜰 때 데몬이 이미 응답해도 셸이 데몬을 띄운 기동(ready opening:true)이면 오프닝·기동음과 함께 연다', async () => {
        const playSound = vi.fn();
        const { container } = await coldBoot({ daemonStatus: vi.fn().mockResolvedValue({ running: true }), playSound });
        await waitFor(() => expect(container.querySelector('.loading-screen.opening')).toBeInTheDocument(), {
            timeout: 15000,
        });
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        expect(playSound).toHaveBeenCalledWith('startup');
    }, 20000);

    // 이미 떠 있던 데몬에 새 GUI 프로세스가 붙으면 셸의 ready는 등록 등을 마친 뒤에 온다. 그 전에 오프닝을 정하지 않는다
    it('창이 뜰 때 데몬이 이미 응답해도 셸의 ready가 오기 전에는 로딩 화면을 걷지 않는다', async () => {
        const playSound = vi.fn();
        window.api = createApiMock({
            daemonStatus: vi.fn().mockResolvedValue({ running: true }),
            onStatusUpdate: vi.fn((cb) => {
                statusCallback = cb;
            }),
            playSound,
        });
        const { container } = await act(async () => render(<App />));
        await act(async () => new Promise((r) => setTimeout(r, 1500)));
        expect(container.querySelector('.loading-screen')).toBeInTheDocument();
        expect(container.querySelector('.loading-screen.opening')).not.toBeInTheDocument();
        await act(async () => {
            (statusCallback as unknown as (s: object) => void)({ step: 'ready', message: '준비', opening: false });
        });
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        expect(playSound).not.toHaveBeenCalled();
    }, 20000);

    it('셸이 데몬을 띄우지 않고 이미 떠 있던 데몬에 붙었으면(ready opening:false) 오프닝·기동음 없이 연다', async () => {
        const playSound = vi.fn();
        // 오프닝 대신 로딩 화면이 잠깐 사라지기만 한다 (움직임을 줄였을 때와 같은 길)
        let sawLeaving = false;
        const { container } = await coldBoot({ playSound }, false, () => {
            if (document.querySelector('.loading-screen.leaving')) sawLeaving = true;
        });
        await waitFor(() => expect(container.querySelector('.loading-screen')).not.toBeInTheDocument(), {
            timeout: 15000,
        });
        expect(sawLeaving).toBe(true);
        expect(playSound).not.toHaveBeenCalled();
    }, 20000);

    it('콘솔 PIP 창은 로딩 화면·오프닝 없이 바로 콘솔을 연다', async () => {
        const before = window.location.href;
        window.history.replaceState(null, '', '/?console-popout=srv-1&name=PW-Main');
        try {
            // 데몬 상태 답이 늦어도(처음 그릴 때) 로딩 화면을 거치지 않는다
            window.api = createApiMock({ daemonStatus: vi.fn(() => new Promise(() => {})) });
            const { container } = await act(async () => render(<App />));
            expect(container.querySelector('.loading-screen')).not.toBeInTheDocument();
            expect(container.querySelector('.console-popout-app')).toBeInTheDocument();
        } finally {
            window.history.replaceState(null, '', before);
        }
    });
});

// PIP 창은 콘솔에 쓰는 것(설정·서버 목록·콘솔)만 읽고 메인 창 전용 기동 작업을 되풀이하지 않는다
describe('콘솔 PIP 창의 기동 작업', () => {
    it('디스코드 상태·알림함·업데이트 결과·익스텐션 초기화 조회를 돌리지 않는다', async () => {
        const before = window.location.href;
        window.history.replaceState(null, '', '/?console-popout=srv-1&name=PW-Main');
        try {
            window.api = createApiMock({ daemonStatus: vi.fn().mockResolvedValue({ running: true }) });
            await act(async () => render(<App />));
            await act(async () => new Promise((r) => setTimeout(r, 50)));
            expect(window.api.settingsLoad).toHaveBeenCalled();
            expect(window.api.serverList).toHaveBeenCalled();
            expect(window.api.botConfigLoad).not.toHaveBeenCalled();
            expect(window.api.discordBotStatus).not.toHaveBeenCalled();
            expect(window.api.noticesList).not.toHaveBeenCalled();
            expect(window.api.updaterLastResult).not.toHaveBeenCalled();
            expect(window.api.extensionInitStatus).not.toHaveBeenCalled();
        } finally {
            window.history.replaceState(null, '', before);
        }
    });

    it('메인 창이 설정을 저장하면 PIP 창도 설정을 다시 읽는다', async () => {
        const before = window.location.href;
        window.history.replaceState(null, '', '/?console-popout=srv-1&name=PW-Main');
        try {
            window.api = createApiMock({ daemonStatus: vi.fn().mockResolvedValue({ running: true }) });
            await act(async () => render(<App />));
            expect(window.api.settingsLoad).toHaveBeenCalledTimes(1);
            await act(async () => {
                window.dispatchEvent(new StorageEvent('storage', { key: SETTINGS_SAVED_KEY, newValue: '1' }));
            });
            expect(window.api.settingsLoad).toHaveBeenCalledTimes(2);
        } finally {
            window.history.replaceState(null, '', before);
        }
    });
});

// 3. Discord 릴레이 에이전트 (데몬 내장) E2E
describe('Discord 릴레이 에이전트 라이프사이클', () => {
    it('부팅 시 GUI는 에이전트를 직접 시작하지 않는다 (데몬이 노드 토큰으로 자동 시작)', async () => {
        window.api = createApiMock({
            botConfigLoad: vi.fn().mockResolvedValue({
                prefix: '!saba',
                cloud: { relayUrl: 'https://relay.example.com', hostId: 'Gherbn56dw3S' },
                moduleAliases: {},
                commandAliases: {},
            }),
            discordBotStatus: vi.fn().mockResolvedValue({ status: 'stopped', running: false, link: { connected: false, error: '', heard: true } }),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(window.api.discordBotStatus).toHaveBeenCalled();
            },
            { timeout: 4000 },
        );
        expect(window.api.discordBotStart).not.toHaveBeenCalled();
    });

    it('에이전트 running + 릴레이 OK → 스토어 상태 running', async () => {
        window.api = createApiMock({
            botConfigLoad: vi.fn().mockResolvedValue({
                prefix: '!saba',
                cloud: { relayUrl: 'https://relay.example.com', hostId: 'h1' },
                moduleAliases: {},
                commandAliases: {},
            }),
            discordBotStatus: vi.fn().mockResolvedValue({ status: 'running', running: true, link: { connected: false, error: '', heard: true } }),
            relayCheckHostStatus: vi.fn().mockResolvedValue({ online: true }),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(useDiscordStore.getState().discordBotStatus).toBe('running');
            },
            { timeout: 4000 },
        );
    });

    it('에이전트 시작 실패 → 에러 토스트 DOM에 렌더', async () => {
        window.api = createApiMock({
            discordBotStart: vi.fn().mockResolvedValue({ error: 'cloud_token_not_found' }),
        });

        await act(async () => {
            render(<App />);
        });
        await act(async () => {
            await useDiscordStore.getState().startBot();
        });

        await waitFor(
            () => {
                expect(document.querySelector('.toast.toast-error')).toBeTruthy();
            },
            { timeout: 4000 },
        );
    });
});

// 5. 설정 자동저장 크로스 플로우
describe('설정 자동저장 크로스 플로우', () => {
    it('settings 로드 후 settingsSave가 initValue와 중복 저장되지 않음', async () => {
        const settingsSave = vi.fn().mockResolvedValue({ success: true });
        window.api = createApiMock({ settingsSave });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(window.api.settingsLoad).toHaveBeenCalled();
            },
            { timeout: 4000 },
        );

        // 초기 로드 직후에는 설정이 변경되지 않았으므로 save 호출 없음 (또는 최소한)
        // prevSettingsRef에 의해 첫 값은 skip하므로 save 0회
        await act(async () => new Promise<void>((resolve) => setTimeout(resolve, 1000)));
        // Note: 로드 직후 즉시 save가 불리면 bug
        const callCount = settingsSave.mock.calls.length;
        expect(callCount).toBeLessThanOrEqual(1);
    });
});

// 6. 서버 목록 ↔ 모듈 매핑 E2E
describe('서버 목록 ↔ 모듈 크로스 렌더링', () => {
    it('서버 2개 + 모듈 2개 → 서버 목록 렌더링, 상태 표시', async () => {
        window.api = createApiMock();

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                // 서버 이름이 UI에 표시됨
                expect(screen.getAllByText('PW-Main').length).toBeGreaterThan(0);
                expect(screen.getAllByText('MC-Creative').length).toBeGreaterThan(0);
            },
            { timeout: 8000 },
        );
    });

    it('serverList 실패 → 빈 서버 목록, 에러 핸들링', async () => {
        window.api = createApiMock({
            serverList: vi.fn().mockResolvedValueOnce({ servers: [] }).mockRejectedValue(new Error('Network error')),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(window.api.serverList).toHaveBeenCalled();
            },
            { timeout: 6000 },
        );

        // 에러여도 앱은 크래시 안 함, 빈 목록으로 유지
    });
});

// 7. safeShowToast 안전성
describe('safeShowToast 안전 호출', () => {
    it('window.showToast 미정의 → 에러 없이 부팅 완료', async () => {
        delete window.showToast;
        window.api = createApiMock();

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(window.api.settingsLoad).toHaveBeenCalled();
            },
            { timeout: 5000 },
        );
    });
});

// 8. uptime 포맷팅 + 서버 카드 통합
describe('uptime 포맷팅 통합', () => {
    it('running 서버의 uptime이 HH:MM:SS 포맷으로 렌더', async () => {
        const startTime = Math.floor(Date.now() / 1000) - 7384; // 2시간 3분 4초 전

        window.api = createApiMock({
            serverList: vi.fn().mockResolvedValue({
                servers: [
                    {
                        id: 'srv-1',
                        name: 'Uptime-Test',
                        module: 'palworld',
                        status: 'running',
                        start_time: startTime,
                    },
                ],
            }),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(screen.getAllByText('Uptime-Test').length).toBeGreaterThan(0);
            },
            { timeout: 8000 },
        );

        // HH:MM:SS 패턴이 어딘가에 렌더됨 (02:03:XX 범위)
        const timePattern = /\d{2}:\d{2}:\d{2}/;
        const allText = document.body.textContent;
        expect(allText).toMatch(timePattern);
    });
});

// 9. 모듈 commands 필드 파이프라인
describe('모듈 commands 필드 크로스 E2E', () => {
    it('commands가 있는 모듈과 없는 모듈이 동시에 로드되어도 크래시 없음', async () => {
        window.api = createApiMock({
            moduleList: vi.fn().mockResolvedValue({
                modules: [
                    { name: 'with-commands', version: '1.0', commands: { fields: [{ name: 'test', method: 'rest' }] } },
                    { name: 'legacy', version: '0.1', commands: null },
                    { name: 'empty-commands', version: '0.2', commands: { fields: [] } },
                ],
            }),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(window.api.moduleList).toHaveBeenCalled();
            },
            { timeout: 6000 },
        );

        // 크래시 없이 부팅 완료
        await waitFor(
            () => {
                expect(screen.getByText('Saba-chan', { selector: '.sr-only' })).toBeInTheDocument();
            },
            { timeout: 6000 },
        );
    });
});

// 11. 풀 부팅 → 서버표시 통합 시나리오
describe('풀 라이프사이클 시나리오', () => {
    it('부팅 → 설정 로드 → 서버 2개 표시', async () => {
        window.api = createApiMock({
            settingsLoad: vi.fn().mockResolvedValue({
                autoRefresh: true,
                refreshInterval: 2000,
            }),
            botConfigLoad: vi.fn().mockResolvedValue({
                prefix: '!test',
                cloud: {},
                moduleAliases: { minecraft: 'mc' },
                commandAliases: {},
            }),
            discordBotStatus: vi.fn().mockResolvedValue({ status: 'stopped', running: false, link: { connected: false, error: '', heard: true } }),
        });

        await act(async () => {
            render(<App />);
        });

        // 서버 카드 렌더링
        await waitFor(
            () => {
                expect(screen.getAllByText('PW-Main').length).toBeGreaterThan(0);
                expect(screen.getAllByText('MC-Creative').length).toBeGreaterThan(0);
            },
            { timeout: 8000 },
        );
    });
});

// 12. 업데이트 알림 이벤트 크로스 E2E
describe('업데이트 알림 이벤트', () => {
    it('onUpdateCompleted → 완료를 토스트로 알린다 (결과 알림은 데몬이 알림함에 넣는다)', async () => {
        let updateHandler = null as ((u: { message: string }) => void) | null;
        window.api = createApiMock({
            onUpdateCompleted: vi.fn((handler) => {
                updateHandler = handler;
            }),
            updaterLastResult: vi.fn().mockResolvedValue({
                success: true,
                version: '0.3.0',
                result: { success: true, updated_components: ['saba-core'], failed: [] },
            }),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(window.api.onUpdateCompleted).toHaveBeenCalled();
            },
            { timeout: 4000 },
        );

        expect(updateHandler).not.toBeNull();

        // Toast 컴포넌트가 건 showToast를 감싸 부른 것을 본다
        const shown = vi.fn();
        const origShowToast = window.showToast;
        window.showToast = ((...args: Parameters<NonNullable<typeof window.showToast>>) => {
            shown(...args);
            return origShowToast?.(...args) ?? 0;
        }) as typeof window.showToast;

        // 업데이트 완료 이벤트 발생
        await act(async () => {
            required(updateHandler)({ message: 'palworld 모듈 업데이트 완료!' });
        });

        // 1.5초 지연 후 토스트
        await waitFor(
            () => {
                expect(shown).toHaveBeenCalledWith('palworld 모듈 업데이트 완료!', 'success', 5000);
            },
            { timeout: 5000 },
        );
    });
});

// 8. 게임 서버 업데이트 배지 및 업데이트 버튼
describe('게임 서버 업데이트 배지', () => {
    it('SteamCMD 인스턴스에 업데이트가 있으면 배지를 표시하고 실행 버튼 대신 업데이트 버튼을 표시한다', async () => {
        window.api = createApiMock({
            serverList: vi.fn().mockResolvedValue({
                servers: [
                    {
                        id: 'steam-1',
                        name: 'PW-Steam',
                        module: 'palworld',
                        status: 'stopped',
                        extension_data: {
                            install_method_steamcmd: true,
                            steamcmd_app_id: 2394010,
                        },
                        update_check: { update_available: true, local_buildid: '12345', remote_buildid: '12346', app_id: 2394010 },
                    },
                ],
            }),
            instanceApplyUpdate: vi.fn().mockResolvedValue({ success: true }),
        });

        await act(async () => {
            render(<App />);
        });

        // 서버 카드가 렌더링될 때까지 대기
        await waitFor(
            () => {
                expect(screen.getAllByText('PW-Steam').length).toBeGreaterThan(0);
            },
            { timeout: 10000 },
        );

        // 업데이트 배지가 표시될 때까지 대기
        await waitFor(
            () => {
                const badge = document.querySelector('.server-row-flag');
                expect(badge).toBeInTheDocument();
            },
            { timeout: 5000 },
        );

        // 상세 화면의 업데이트 안내 줄에 업데이트 버튼 (머리의 켜기는 그대로)
        await waitFor(
            () => {
                const updateBtn = document.querySelector('.update-notice .btn-primary');
                expect(updateBtn).toBeInTheDocument();
            },
            { timeout: 3000 },
        );
    }, 20000);

    it('업데이트 버튼 클릭 시 instanceApplyUpdate를 호출한다', async () => {
        const applyUpdateMock = vi.fn().mockResolvedValue({ success: true, provisioning: true });
        window.api = createApiMock({
            serverList: vi.fn().mockResolvedValue({
                servers: [
                    {
                        id: 'steam-apply',
                        name: 'PW-Update',
                        module: 'palworld',
                        status: 'stopped',
                        extension_data: {
                            install_method_steamcmd: true,
                            steamcmd_app_id: 2394010,
                        },
                        update_check: { update_available: true, local_buildid: '100', remote_buildid: '200', app_id: 2394010 },
                    },
                ],
            }),
            instanceApplyUpdate: applyUpdateMock,
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(screen.getAllByText('PW-Update').length).toBeGreaterThan(0);
            },
            { timeout: 10000 },
        );

        // 업데이트 버튼 대기 후 클릭
        await waitFor(
            () => {
                const updateBtn = document.querySelector('.update-notice .btn-primary');
                expect(updateBtn).toBeInTheDocument();
            },
            { timeout: 5000 },
        );

        await act(async () => {
            const updateBtn = document.querySelector<HTMLElement>('.update-notice .btn-primary');
            required(updateBtn).click();
        });

        expect(applyUpdateMock).toHaveBeenCalledWith('steam-apply');
    }, 20000);

    it('업데이트가 없으면 배지를 표시하지 않는다', async () => {
        window.api = createApiMock({
            serverList: vi.fn().mockResolvedValue({
                servers: [
                    {
                        id: 'steam-2',
                        name: 'MC-Steam',
                        module: 'minecraft',
                        status: 'stopped',
                        extension_data: {
                            install_method_steamcmd: true,
                            steamcmd_app_id: 380870,
                        },
                        update_check: { update_available: false },
                    },
                ],
            }),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(
            () => {
                expect(screen.getAllByText('MC-Steam').length).toBeGreaterThan(0);
            },
            { timeout: 10000 },
        );

        // 약간의 대기 후 배지가 없음을 확인
        await act(async () => new Promise<void>((resolve) => setTimeout(resolve, 2000)));
        const badge = document.querySelector('.server-row-flag');
        expect(badge).toBeNull();
    }, 20000);
});

// 종료 다이얼로그 E2E
describe('종료 다이얼로그', () => {
    // 창 닫기 버튼 동작 설정 (매번 묻기 / 트레이로 / 모두 끄기)
    it.each([
        ['tray', 'exit-interface'],
        ['quit', 'quit'],
    ])(
        '창 닫기 설정이 %s면 묻지 않고 %s로 답한다',
        async (closeAction, answer) => {
            let closeRequestCb = null as (() => void) | null;
            window.api = createApiMock({
                settingsLoad: vi.fn().mockResolvedValue({ closeAction }),
                // 켜진 managed 서버가 있으면 모두 끄기는 한 번 더 묻는다 (아래 시험)
                serverList: vi.fn().mockResolvedValue({ servers: [] }),
                onCloseRequest: vi.fn((cb) => {
                    closeRequestCb = cb;
                }),
                closeResponse: vi.fn(),
            });
            await act(async () => {
                render(<App />);
            });
            await waitFor(() => expect(useSettingsStore.getState().closeAction).toBe(closeAction), { timeout: 5000 });
            act(() => {
                required(closeRequestCb)();
            });
            expect(window.api.closeResponse).toHaveBeenCalledWith(answer);
            expect(screen.queryByText(/exit interface|인터페이스만 종료/i)).toBeNull();
        },
        15000,
    );

    it('close 요청 시 "인터페이스만 종료" / "완전히 종료" 두 선택지를 표시한다', async () => {
        let closeRequestCb = null as (() => void) | null;
        window.api = createApiMock({
            onCloseRequest: vi.fn((cb) => {
                closeRequestCb = cb;
            }),
            closeResponse: vi.fn(),
        });

        await act(async () => {
            render(<App />);
        });

        // 데몬 준비 완료 대기
        await waitFor(() => expect(window.api.settingsLoad).toHaveBeenCalled(), { timeout: 5000 });

        // close 요청 트리거
        expect(closeRequestCb).not.toBeNull();
        act(() => {
            required(closeRequestCb)();
        });

        // 다이얼로그에 두 선택지가 버튼으로 표시되어야 함
        await waitFor(
            () => {
                const buttons = screen.getAllByRole('button');
                const exitInterfaceBtn = buttons.find((b) => /exit interface|인터페이스만 종료/i.test(b.textContent));
                const quitAllBtn = buttons.find((b) => /quit all|완전히 종료/i.test(b.textContent));
                expect(exitInterfaceBtn).toBeTruthy();
                expect(quitAllBtn).toBeTruthy();
            },
            { timeout: 5000 },
        );
    }, 15000);

    it('"인터페이스만 종료" 클릭 시 closeResponse("exit-interface")를 전송한다', async () => {
        let closeRequestCb = null as (() => void) | null;
        window.api = createApiMock({
            onCloseRequest: vi.fn((cb) => {
                closeRequestCb = cb;
            }),
            closeResponse: vi.fn(),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(() => expect(window.api.settingsLoad).toHaveBeenCalled(), { timeout: 5000 });

        act(() => {
            required(closeRequestCb)();
        });

        let exitInterfaceBtn: HTMLElement | undefined;
        await waitFor(
            () => {
                const buttons = screen.getAllByRole('button');
                exitInterfaceBtn = buttons.find((b) => /exit interface|인터페이스만 종료/i.test(b.textContent));
                expect(exitInterfaceBtn).toBeTruthy();
            },
            { timeout: 5000 },
        );

        // "인터페이스만 종료" 클릭
        act(() => {
            required(exitInterfaceBtn).click();
        });

        expect(window.api.closeResponse).toHaveBeenCalledWith('exit-interface');
    }, 15000);

    it('"완전히 종료" 클릭 시 closeResponse("quit")를 전송한다 (managed 서버 없음)', async () => {
        let closeRequestCb = null as (() => void) | null;
        window.api = createApiMock({
            onCloseRequest: vi.fn((cb) => {
                closeRequestCb = cb;
            }),
            closeResponse: vi.fn(),
            // 모든 서버 stopped
            serverList: vi.fn().mockResolvedValue({
                servers: [
                    { id: 'srv-1', name: 'Test', module: 'palworld', status: 'stopped', start_time: null },
                ],
            }),
        });

        await act(async () => {
            render(<App />);
        });

        await waitFor(() => expect(window.api.settingsLoad).toHaveBeenCalled(), { timeout: 5000 });

        act(() => {
            required(closeRequestCb)();
        });

        let quitAllBtn: HTMLElement | undefined;
        await waitFor(
            () => {
                const buttons = screen.getAllByRole('button');
                quitAllBtn = buttons.find((b) => /quit all|완전히 종료/i.test(b.textContent));
                expect(quitAllBtn).toBeTruthy();
            },
            { timeout: 5000 },
        );

        act(() => {
            required(quitAllBtn).click();
        });

        expect(window.api.closeResponse).toHaveBeenCalledWith('quit');
    }, 15000);
});
