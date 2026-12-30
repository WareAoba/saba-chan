import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import type { ComponentType } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useGuideStore } from '../components/guides/guides';
import { ServersPage as ServersPageImpl } from '../components/servers/ServersPage';
import { useServerStore } from '../stores/useServerStore';
import { useSettingsStore } from '../stores/useSettingsStore';
import { useUIStore } from '../stores/useUIStore';

// 서버가 생긴 뒤의 상세는 이 테스트의 관심 밖이다
vi.mock('../components/servers/ServerDetail', () => ({ ServerDetail: () => null }));

const ServersPage = ServersPageImpl as unknown as ComponentType<Record<string, unknown>>;
const page = (modules: { name: string }[] = []) => (
    <ServersPage servers={[]} modules={modules} onAddServer={vi.fn()} drag={{ cardRefs: { current: {} } }} />
);

describe('처음 시작하기 가이드', () => {
    beforeEach(() => {
        window.api = {
            onboarding: vi.fn().mockResolvedValue({ steps: [{ id: 'discord', done: false }], next: 'discord' }),
            moduleManifest: vi.fn().mockResolvedValue({ success: true, manifest: { modules: { minecraft: { display_name: 'Minecraft' } } } }),
        } as unknown as typeof window.api;
        useUIStore.getState()._resetForTest();
        useSettingsStore.setState({ settingsReady: true, closedGuides: [] });
        useGuideStore.setState({ onboarding: null, step: null, after: null, addServerMode: null });
        useServerStore.setState({ modules: [] });
    });

    it('연결 전에도 인사말 아래에서 새 서버·기존 서버·디스코드 순으로 고른다', async () => {
        render(page());
        await act(async () => {});
        const guide = screen.getByRole('region', { name: 'Getting started' });
        expect(within(guide).getByRole('heading')).toHaveTextContent("Hi, I'm Saba-chan!");
        expect(guide.querySelector('img')).toHaveAttribute('src', './title.png');
        const choices = within(guide).getAllByRole('button', { name: /Create a new server|Import an existing server|Connect Discord/ });
        expect(choices).toHaveLength(3);
        expect(choices[0]).toHaveAccessibleName(/Create a new server/);
        expect(choices[1]).toHaveAccessibleName(/Import an existing server/);
        expect(choices[2]).toHaveAccessibleName('Connect Discord');
    });

    it('가이드가 열릴 때 가이드 열림음을 한 번 내고, 단계를 넘길 때는 다시 내지 않는다', async () => {
        const playSound = vi.fn();
        (window.api as unknown as Record<string, unknown>).playSound = playSound;
        render(page());
        await act(async () => {});
        fireEvent.click(screen.getByRole('button', { name: /Create a new server/ }));
        expect(await screen.findByRole('heading', { name: 'Get a game module' })).toHaveFocus();
        fireEvent.click(screen.getByRole('button', { name: 'Close' }));
        expect(screen.getByRole('button', { name: /Create a new server/ })).toHaveFocus();
        expect(playSound).toHaveBeenCalledTimes(1);
        expect(playSound).toHaveBeenCalledWith('guideOpen');
    });

    it('디스코드 연결 후에도 서버를 선택할 수 있고 연결을 다시 권하지 않는다', async () => {
        render(page());
        await act(async () => {});
        fireEvent.click(screen.getByRole('button', { name: /Connect Discord/ }));
        expect(useUIStore.getState().activeTab).toBe('discord');
        vi.mocked(window.api.onboarding).mockResolvedValue({ steps: [{ id: 'discord', done: true }], next: null });
        await act(async () => useUIStore.getState().setActiveTab('servers'));
        expect(await screen.findByText('Discord connected')).toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Connect Discord' })).toBeNull();
        expect(screen.getByRole('button', { name: /Create a new server/ })).toBeInTheDocument();
    });

    describe.each([
        ['new', /Create a new server/],
        ['migrate', /Import an existing server/],
    ] as const)('%s 경로', (mode, name) => {
        it('모듈이 있으면 선택한 흐름을 바로 연다', async () => {
            useServerStore.setState({ modules: [{ name: 'minecraft' }] as never });
            render(page([{ name: 'minecraft' }]));
            await act(async () => {});
            fireEvent.click(screen.getByRole('button', { name }));
            expect(useUIStore.getState().showModuleManager).toBe(true);
            expect(useGuideStore.getState().addServerMode).toBe(mode);
            act(() => useUIStore.getState().setShowModuleManager(false));
            expect(screen.getByRole('button', { name })).toHaveFocus();
        });

        it('모듈이 없으면 먼저 받은 뒤 처음에 고른 흐름을 연다', async () => {
            const api = window.api as unknown as Record<string, ReturnType<typeof vi.fn>>;
            api.moduleInstallFromManifest = vi.fn().mockResolvedValue({ success: true });
            useServerStore.setState({ fetchModules: vi.fn().mockResolvedValue(undefined) });
            render(page());
            await act(async () => {});
            fireEvent.click(screen.getByRole('button', { name }));
            expect(useGuideStore.getState()).toMatchObject({ step: 'modules', after: mode });
            fireEvent.click(await screen.findByRole('button', { name: 'Get' }));
            await waitFor(() => expect(useUIStore.getState().showModuleManager).toBe(true));
            expect(useGuideStore.getState().addServerMode).toBe(mode);
            act(() => useUIStore.getState().setShowModuleManager(false));
            expect(screen.getByRole('button', { name })).toHaveFocus();
        });
    });

    it('모듈을 받으면 체크리스트의 다음 할 일도 다시 묻는다', async () => {
        const api = window.api as unknown as Record<string, ReturnType<typeof vi.fn>>;
        api.moduleInstallFromManifest = vi.fn().mockResolvedValue({ success: true });
        useServerStore.setState({ fetchModules: vi.fn().mockResolvedValue(undefined) });
        useGuideStore.setState({ step: 'modules', after: null });
        render(page());
        await act(async () => {});
        const before = api.onboarding.mock.calls.length;
        fireEvent.click(await screen.findByRole('button', { name: 'Get' }));
        await waitFor(() => expect(api.onboarding.mock.calls.length).toBe(before + 1));
    });

    it('첫 화면에 머문 채 서버가 생기면 가이드를 접고 서버 목록을 보인다', async () => {
        const { rerender } = render(page());
        expect(screen.getByRole('region', { name: 'Getting started' })).toBeInTheDocument();
        const server = { id: 's1', name: 'Alpha', module: 'minecraft', status: 'stopped' };
        rerender(<ServersPage servers={[server]} modules={[]} onAddServer={vi.fn()} drag={{ cardRefs: { current: {} } }} />);
        await act(async () => {});
        expect(useGuideStore.getState().step).toBeNull();
        expect(screen.queryByRole('region', { name: 'Getting started' })).toBeNull();
    });

    it('✕로 닫으면 빈 화면으로 돌아간다', async () => {
        render(page());
        await act(async () => {});
        fireEvent.click(screen.getAllByRole('button', { name: 'Close' })[0]);
        expect(useSettingsStore.getState().closedGuides).toContain('firstRun');
        expect(screen.queryByRole('heading', { name: "Hi, I'm Saba-chan!" })).toBeNull();
    });
});

describe('가이드가 게임 서버를 고르게 할 때', () => {
    it('검색어를 비워 모든 서버를 고를 수 있게 하고, 빈 선택을 첫 서버로 채우지 않는다', async () => {
        window.api = {
            onboarding: vi.fn().mockResolvedValue({ steps: [], next: null }),
            guides: vi.fn().mockResolvedValue({ guides: [] }),
        } as unknown as typeof window.api;
        useUIStore.getState()._resetForTest();
        useSettingsStore.setState({ settingsReady: true, closedGuides: [] });
        const servers = Array.from({ length: 6 }, (_, i) => ({ id: `s${i}`, name: `srv${i}`, module: 'minecraft', status: 'stopped' }));
        const { unmount } = await act(async () =>
            render(<ServersPage servers={servers} modules={[]} onAddServer={vi.fn()} drag={{ cardRefs: { current: {} } }} />),
        );
        fireEvent.change(screen.getByPlaceholderText('Find a server'), { target: { value: 'srv5' } });
        const serverList = () => within(screen.getByRole('list', { name: 'Servers' })).getAllByRole('listitem');
        expect(serverList()).toHaveLength(1);
        await act(async () => {
            useUIStore.getState().setActiveServerId(null);
            useGuideStore.setState({ active: { id: 'g', step: 0, pick: 'server' } });
        });
        expect(serverList()).toHaveLength(6);
        expect(useUIStore.getState().activeServerId).toBeNull();
        unmount();
        useGuideStore.setState({ active: null });
    });
});
