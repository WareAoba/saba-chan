import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { InfoPanel } from '../components/InfoPanel';
import { PlayersPanel } from '../components/PlayersPanel';
import { ServerDetail } from '../components/ServerDetail';
import { initI18n } from '../i18n';
import { useData } from '../store';
import { asModules, asServer, mockApi } from './mocks';

/** 부른 함수마다 빈 답을 주는 가짜 (따로 정한 것만 그 답) */
const apiWith = (own: Record<string, unknown> = {}) =>
    mockApi(
        new Proxy(own, {
            get: (target, prop: string) => {
                if (!(prop in target)) target[prop] = vi.fn().mockResolvedValue({});
                return target[prop];
            },
        }),
    );

const minecraft = {
    name: 'minecraft',
    game_name: 'Minecraft',
    protocols: { supported: ['stdin'] },
    commands: { fields: [{ name: 'say', inputs: [{ name: 'message' }] }] },
};

function pendingPlayers() {
    let resolve!: (result: object) => void;
    const promise = new Promise<object>((done) => {
        resolve = done;
    });
    return { promise, resolve };
}

const tabNames = () =>
    within(screen.getByRole('tablist', { name: 'Server menu' }))
        .getAllByRole('tab')
        .map((b) => b.textContent);

// 웹 서버 탭을 앱과 같은 이름·순서로, 모듈이 지원하는 것만
describe('웹 서버 탭', () => {
    beforeAll(() => initI18n('en'));
    beforeEach(() => useData.setState({ modules: asModules([minecraft]), modulesLoaded: true }));

    it('좁은 화면에서도 모든 서버 탭에 접근하고, 고른 탭은 너비가 바뀌어도 표시한다', async () => {
        vi.stubGlobal('innerWidth', 320);
        try {
            const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'running' });
            await act(async () => render(<ServerDetail api={apiWith()} server={server} />));
            expect(tabNames()).toEqual(['Console', 'Commands', 'Settings']);
            const more = screen.getByRole('button', { name: /Server menu/ });
            fireEvent.keyDown(more, { key: 'Enter' });
            const extra = await screen.findAllByRole('menuitem');
            expect(extra.map((item) => item.textContent)).toEqual(['Saba-chan', 'Backups', 'Discord', 'Info']);
            expect(document.activeElement).toBe(extra[0]);
            await act(async () => fireEvent.click(extra[3]));
            expect(screen.getByRole('tab', { selected: true }).textContent).toBe('Info');
            vi.stubGlobal('innerWidth', 390);
            act(() => window.dispatchEvent(new Event('resize')));
            expect(tabNames()).toEqual(['Console', 'Commands', 'Settings', 'Info']);
            vi.stubGlobal('innerWidth', 980);
            act(() => window.dispatchEvent(new Event('resize')));
            expect(tabNames()).toHaveLength(7);
            expect(screen.getByRole('tab', { selected: true }).textContent).toBe('Info');
            expect(screen.queryByRole('button', { name: /Server menu/ })).toBeNull();
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('앱과 같은 이름·순서 (기록 탭은 PC에만 있어 빼고, 플레이어·점검 탭은 없다)', async () => {
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'stopped' });
        await act(async () => render(<ServerDetail api={apiWith()} server={server} />));
        expect(tabNames()).toEqual(['Console', 'Commands', 'Settings', 'Saba-chan', 'Backups', 'Discord', 'Info']);
    });

    it('사바쨩이 출력을 쥐지 않는 서버는 콘솔 탭이 없다 (모듈·실행 방식이 지원할 때만)', async () => {
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'stopped', managed: false });
        await act(async () => render(<ServerDetail api={apiWith()} server={server} />));
        expect(tabNames()[0]).toBe('Commands');
        expect(tabNames()).not.toContain('Console');
    });

    it('접속자를 알려 주는 서버만 머리에 접속 칩을 두고, 누르면 접속자 목록을 연다', async () => {
        const instancePlayers = vi.fn().mockResolvedValue({ online: 2, max: 10, players: [{ name: 'Steve' }, { name: 'Alex' }] });
        const server = asServer({
            id: 's1',
            name: 'MC',
            module: 'minecraft',
            status: 'running',
            players: { online: 2, max: 10 },
        });
        await act(async () => render(<ServerDetail api={apiWith({ instancePlayers })} server={server} />));
        await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Players 2/10' })));
        expect(instancePlayers).toHaveBeenCalledWith('s1');
        expect(screen.getByText('Steve')).toBeTruthy();
    });

    it('접속자 이름을 못 읽어도 인원이 있으면 접속자 없음으로 표시하지 않는다', async () => {
        const instancePlayers = vi.fn().mockResolvedValueOnce({ online: 2, players: [] }).mockResolvedValueOnce({ online: 0, players: [] });
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'running', players: { online: 2, max: 10 } });
        await act(async () => render(<ServerDetail api={apiWith({ instancePlayers })} server={server} />));
        await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Players 2/10' })));
        expect(screen.getByText('Players 2')).toBeTruthy();
        expect(screen.getByText('2 online · names unavailable')).toBeTruthy();
        expect(screen.queryByText('Nobody online')).toBeNull();
        await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Refresh' })));
        expect(screen.getByText('Nobody online')).toBeTruthy();
    });

    it('접속자 목록을 새로고침하는 중 서버가 멈추면 늦은 응답에 인원과 이름이 다시 나타나지 않는다', async () => {
        const refresh = pendingPlayers();
        const instancePlayers = vi
            .fn()
            .mockResolvedValueOnce({ online: 1, players: [{ name: 'Alex' }] })
            .mockReturnValueOnce(refresh.promise);
        const api = apiWith({ instancePlayers });
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'running', players: { online: 1, max: 10 } });
        const { rerender } = render(<ServerDetail api={api} server={server} />);
        await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Players 1/10' })));
        expect(screen.getByText('Alex')).toBeTruthy();
        fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
        rerender(<ServerDetail api={api} server={{ ...server, status: 'stopped' }} />);
        expect(screen.getByText('Players appear once the server starts.')).toBeTruthy();

        await act(async () => refresh.resolve({ online: 3, players: [{ name: 'Steve' }] }));
        expect(screen.queryByText('Players 3')).toBeNull();
        expect(screen.queryByText('Steve')).toBeNull();
        expect(screen.getByText('Players appear once the server starts.')).toBeTruthy();
        expect(instancePlayers).toHaveBeenCalledTimes(2);
    });

    it('서버 이름만 바뀌면 목록을 유지하고 ID가 바뀌면 이전 목록과 늦은 오류를 버린다', async () => {
        const old = pendingPlayers();
        const next = pendingPlayers();
        const instancePlayers = vi
            .fn()
            .mockResolvedValueOnce({ online: 2, players: [{ name: 'Alex' }, { name: 'Alex' }] })
            .mockReturnValueOnce(old.promise)
            .mockReturnValueOnce(next.promise);
        const api = apiWith({ instancePlayers });
        const panel = (id: string, name: string) => <PlayersPanel api={api} server={asServer({ id, name })} running />;
        const { rerender } = render(panel('s1', 'One'));
        await screen.findAllByText('Alex');
        rerender(panel('s1', 'Two'));
        expect(screen.getAllByText('Alex')).toHaveLength(2);
        expect(instancePlayers).toHaveBeenCalledTimes(1);

        const refresh = screen.getByRole('button', { name: 'Refresh' });
        fireEvent.click(refresh);
        rerender(panel('s2', 'Two'));
        expect(instancePlayers).toHaveBeenLastCalledWith('s2');
        expect(screen.queryByText('Players 2')).toBeNull();
        expect(screen.queryAllByText('Alex')).toHaveLength(0);
        await act(async () => old.resolve({ success: false, error: 'previous failure' }));
        expect(screen.queryByText('previous failure')).toBeNull();
        expect(refresh.hasAttribute('disabled')).toBe(true);
        await act(async () => next.resolve({ online: 1, players: [{ name: 'Steve' }] }));
        expect(screen.getByText('Steve')).toBeTruthy();
        expect(refresh.hasAttribute('disabled')).toBe(false);
    });

    it('접속자를 모르는 서버는 접속 칩이 없다', async () => {
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'running' });
        await act(async () => render(<ServerDetail api={apiWith()} server={server} />));
        expect(screen.queryByRole('button', { name: /^Players/ })).toBeNull();
    });
});

// 정보 탭에 날것 값(exit 0, stdin)을 보이지 않는다. 인스턴스 ID는 그대로 보인다
describe('웹 정보 탭', () => {
    beforeAll(() => initI18n('en'));

    it('통신 방식은 자세히 안에, 모르는 값은 줄째 숨기고, 최근 종료 기록은 없다', async () => {
        const api = apiWith();
        const server = asServer({ id: 'abc-123', name: 'MC', module: 'minecraft', status: 'stopped', protocol_mode: 'stdin' });
        await act(async () => render(<InfoPanel api={api} server={server} moduleData={minecraft as never} />));
        const text = document.body.textContent || '';
        expect(text).toContain('abc-123');
        expect(text).not.toContain('Exit code 3'); // 최근 종료 기록은 뺐다
        expect(text).not.toMatch(/exit 0|exit 3/);
        expect(text).not.toContain('—');
        const more = screen.getByText('Details').closest('details') as HTMLElement;
        expect(within(more).getByText('STDIN')).toBeTruthy();
    });

    // 시작·정지가 클 필요도, 다시 시작이 글자 단추일 이유도, … 메뉴도 없다 (앱 상세 머리처럼)
    it('머리 오른쪽에 다시 시작 아이콘과 정지 단추만 두고 … 메뉴는 없다', async () => {
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'running' });
        await act(async () => render(<ServerDetail api={apiWith()} server={server} />));
        const head = document.querySelector('.detail-head') as HTMLElement;
        expect(within(head).getByRole('button', { name: 'Stop' })).toBeTruthy();
        expect(within(head).getByRole('button', { name: 'Restart' }).textContent?.trim()).toBe('');
        expect(screen.queryByRole('button', { name: 'More' })).toBeNull();
    });

    it('이름 바꾸기와 서버 지우기는 정보 탭에 있다', async () => {
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'stopped' });
        await act(async () => render(<ServerDetail api={apiWith()} server={server} />));
        await act(async () => fireEvent.click(screen.getByRole('tab', { name: 'Info' })));
        expect(screen.getByRole('button', { name: 'Rename' })).toBeTruthy();
        expect(screen.getByRole('button', { name: /Delete server/ })).toBeTruthy();
    });
});
