import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { initI18n } from '../i18n';
import { useApp } from '../store';
import { mockApi, mockSession } from './mocks';

// PC 없는 계정 세션 (hostId null): 디스코드 탭만 열리고, 디스코드 설정은 릴레이 API(/relay/*)로 바꾼다
const G = '111111111111111111';
const CH = '222222222222222222';
const U = '333333333333333333';
const ALL = { manage: true, channels: true, messages: true, members: true };

const settings = {
    locale: 'auto',
    sleeping: false,
    bigEmoji: false,
    music: { enabled: true, ui: true, queueLines: 5, refreshInterval: 5000, normalize: true },
    tts: { volume: 100, speed: 110, pitch: 0, names: 'multi' },
};

function fakeSession(can = ALL) {
    const routes = {
        'GET /relay/guilds': [{ id: G, name: 'Gather Craft', icon: null, hasPc: false, can }],
        [`GET /relay/guilds/${G}/settings`]: settings,
        [`GET /relay/guilds/${G}/channels`]: {
            chatbot: [],
            music: null,
            notify: null,
            gameChat: null,
            board: null,
            botAvailable: true,
            channels: [{ id: CH, name: 'chat', category: null }],
        },
        [`GET /relay/guilds/${G}/chatbot`]: { settings: { enabled: false }, hasApiKey: true },
        [`GET /relay/guilds/${G}/moderation`]: {
            botAvailable: true,
            can: { manageMessages: true, manageChannels: true, manageRoles: true, moderateMembers: true },
            channels: [
                { id: CH, name: 'chat', category: null, topic: null, slowmode: 10, locked: null, autoClear: null },
            ],
            mutes: [],
            sanctions: [
                {
                    userId: U,
                    name: 'Acorn',
                    kind: 'all',
                    until: new Date(Date.now() + 1_800_000).toISOString(),
                    inGuild: true,
                },
            ],
        },
    };
    return {
        extend: vi.fn(),
        request: vi.fn(async (method: string, path: string, body?: object): Promise<{ status: number; data: unknown }> => {
            if (method === 'GET') return { status: 200, data: (routes as Record<string, unknown>)[`GET ${path}`] };
            if (path.endsWith('/settings')) return { status: 200, data: { ...settings, ...body } };
            return { status: 200, data: {} };
        }),
    };
}

const flush = () => act(async () => {});

describe('PC 없는 사람의 웹', () => {
    beforeAll(() => initI18n('en'));
    beforeEach(() => {
        useApp.setState({
            session: { phase: 'ready', reason: null, expiresAt: Date.now() + 900_000, hostId: null, warning: false },
            tab: 'servers',
            installBandClosed: false,
        });
    });
    afterEach(cleanup);

    it('디스코드 탭으로 열고, 서버·모듈·PC 탭은 자물쇠를 달고 설치 안내를 보인다', async () => {
        render(<App api={mockApi({})} session={mockSession(fakeSession())} />);
        await flush();
        const tabs = screen.getByRole('navigation');
        expect(
            within(tabs)
                .getByRole('button', { name: /Discord/ })
                .getAttribute('aria-current'),
        ).toBe('page');
        fireEvent.click(within(tabs).getByRole('button', { name: /Servers/ }));
        const locked = screen.getByRole('heading', { name: 'PC required' }).closest('section') as HTMLElement;
        // 내려받는 곳은 이 화면을 연 사이트다 (웹은 사이트와 같은 호스트의 /remote/ 아래에 놓인다)
        expect(within(locked).getByRole('link', { name: window.location.host }).getAttribute('href')).toBe(
            window.location.origin,
        );
    });

    it('설치 안내 띠는 닫으면 이 세션 동안 다시 나오지 않는다', async () => {
        render(<App api={mockApi({})} session={mockSession(fakeSession())} />);
        await screen.findByRole('region', { name: 'Basics' });
        fireEvent.click(screen.getByRole('button', { name: 'Close install notice' }));
        expect(screen.queryByRole('button', { name: 'Close install notice' })).toBeNull();

        const tabs = within(screen.getByRole('navigation'));
        fireEvent.click(tabs.getByRole('button', { name: /Servers/ }));
        expect(screen.queryByRole('region', { name: 'Basics' })).toBeNull();
        fireEvent.click(tabs.getByRole('button', { name: /Discord/ }));
        await screen.findByRole('region', { name: 'Basics' });
        expect(screen.queryByRole('button', { name: 'Close install notice' })).toBeNull();
    });

    it('PC 없는 서버의 설정은 릴레이에 바로 저장한다', async () => {
        const session = fakeSession();
        render(<App api={mockApi({})} session={mockSession(session)} />);
        await flush();
        fireEvent.click(screen.getByRole('checkbox', { name: /^Emoji upscale/ }));
        await flush();
        expect(session.request).toHaveBeenCalledWith('PATCH', `/relay/guilds/${G}/settings`, { bigEmoji: true });
        expect(screen.getByRole<HTMLInputElement>('checkbox', { name: /^Emoji upscale/ }).checked).toBe(true);
    });

    it('PC 없는 서버도 코코낸내를 릴레이에 바로 바꾸고, PC 가 있어야 하는 서버 조작·알림만 잠근다', async () => {
        const session = fakeSession();
        render(<App api={mockApi({})} session={mockSession(session)} />);
        await flush();
        const card = screen.getByRole('region', { name: 'Sleep mode' });
        const commands = within(card).getByRole<HTMLInputElement>('checkbox', { name: /Server control and alerts/ });
        expect(commands.disabled).toBe(true);
        expect(commands.checked).toBe(false);
        expect(commands.closest('label')?.textContent).toContain('Available once a PC is connected');
        expect(within(card).getByRole<HTMLInputElement>('checkbox', { name: /Singing Saba-chan/ }).disabled).toBe(false);
        fireEvent.click(within(card).getByRole('checkbox', { name: /Put to sleep now/ }));
        await flush();
        expect(session.request).toHaveBeenCalledWith('PATCH', `/relay/guilds/${G}/settings`, { sleeping: true });
    });

    it('제재(타임아웃)를 풀면 릴레이 서버 관리 경로로 보낸다', async () => {
        const session = fakeSession();
        render(<App api={mockApi({})} session={mockSession(session)} />);
        await flush();
        fireEvent.click(screen.getByRole('button', { name: 'Lift sanction on Acorn' }));
        await flush();
        expect(session.request).toHaveBeenCalledWith('PUT', `/relay/guilds/${G}/moderation/sanctions/${U}`, {
            kind: 'all',
            duration: 'off',
        });
    });

    it('디스코드 설정은 아이콘과 설명이 달린 카드로 묶인다', async () => {
        render(<App api={mockApi({})} session={mockSession(fakeSession())} />);
        await flush();
        const names = [
            'Basics',
            'Singing Saba-chan',
            'Reading Saba-chan',
            'Talking Saba-chan',
            'Channel assignments',
            'Server management',
        ];
        for (const name of names) {
            const card = screen.getByRole('region', { name });
            expect(card.classList.contains('set-card')).toBe(true);
            expect(card.querySelector('.set-card-icon svg')).toBeTruthy();
            expect(card.querySelector('.set-card-desc')?.textContent).toBeTruthy();
        }
        // 넓은 화면에서 두 줄로 쌓는 칸
        expect(screen.getByRole('region', { name: 'Basics' }).closest('.set-card-grid')).toBeTruthy();
    });

    it('서버 관리 권한만 있으면 서버 관리 칸만 보인다', async () => {
        const session = fakeSession({ manage: false, channels: true, messages: true, members: true });
        render(<App api={mockApi({})} session={mockSession(session)} />);
        await flush();
        expect(screen.queryByRole('heading', { name: 'Basics' })).toBeNull();
        expect(screen.getByRole('heading', { name: 'Server management' })).toBeTruthy();
        expect(session.request.mock.calls.map((c) => c[1])).not.toContain(`/relay/guilds/${G}/settings`);
    });

    it('읽기에 실패하면 숨기지 않고 알리고, 다시 읽으면 화면을 채운다', async () => {
        const session = fakeSession();
        const ok = session.request.getMockImplementation() as NonNullable<ReturnType<typeof session.request.getMockImplementation>>;
        let down = true;
        session.request.mockImplementation((method: string, path: string, body?: object) =>
            down && path.endsWith('/settings')
                ? Promise.resolve({ status: 0, code: 'ECONNRESET' } as unknown as { status: number; data: unknown })
                : ok(method, path, body),
        );
        render(<App api={mockApi({})} session={mockSession(session)} />);
        await flush();
        expect(screen.queryByRole('heading', { name: 'Basics' })).toBeNull();
        down = false;
        fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
        await flush();
        expect(screen.getByRole('heading', { name: 'Basics' })).toBeTruthy();
    });

    it('기억 지우기는 서버 관리 권한이 없어도 서버 관리를 다시 읽지 않는다', async () => {
        const session = fakeSession({ manage: true, channels: false, messages: false, members: false });
        render(<App api={mockApi({})} session={mockSession(session)} />);
        await flush();
        // 마지막 지우기 = 기억 지우기 (앞은 API 키)
        fireEvent.click(screen.getAllByRole('button', { name: 'Remove' }).at(-1) as HTMLElement);
        await flush();
        act(() => useApp.getState().confirm?.done(true));
        await flush();
        expect(session.request).toHaveBeenCalledWith('DELETE', `/relay/guilds/${G}/chatbot/memory`, undefined);
        expect(session.request.mock.calls.map((c) => c[1])).not.toContain(`/relay/guilds/${G}/moderation`);
        expect(screen.getByRole('heading', { name: 'Basics' })).toBeTruthy();
    });

    it('서버 목록을 못 읽으면 빈 목록 대신 알리고, 다시 읽으면 고른다', async () => {
        const session = fakeSession();
        const ok = session.request.getMockImplementation() as NonNullable<ReturnType<typeof session.request.getMockImplementation>>;
        let down = true;
        session.request.mockImplementation((method: string, path: string, body?: object) =>
            down && path === '/relay/guilds'
                ? Promise.resolve({ status: 0, code: 'ECONNRESET' } as unknown as { status: number; data: unknown })
                : ok(method, path, body),
        );
        render(<App api={mockApi({})} session={mockSession(session)} />);
        await flush();
        expect(screen.queryByText('There are no Discord servers you can manage.')).toBeNull();
        down = false;
        fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
        await flush();
        expect(screen.getByRole('heading', { name: 'Basics' })).toBeTruthy();
    });
});
