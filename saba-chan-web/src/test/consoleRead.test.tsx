import { act, render } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { ServerDetail } from '../components/ServerDetail';
import { initI18n } from '../i18n';
import { useData } from '../store';
import type { WebApi } from '../types';
import { asModules, asServer, mockApi } from './mocks';

const apiWith = (own: Record<string, unknown>) =>
    mockApi(
        new Proxy(own, {
            get: (target, prop: string) => {
                if (!(prop in target)) target[prop] = vi.fn().mockResolvedValue({});
                return target[prop];
            },
        }),
    );
const minecraft = { name: 'minecraft', game_name: 'Minecraft', protocols: { supported: ['stdin'] }, commands: { fields: [] } };

/** 콘솔을 열고 읽기 주기를 `polls`번 더 돌린 뒤 보이는 줄 */
async function shown(managedConsole: unknown, status: string, polls: number, between?: () => void) {
    const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status });
    let container!: HTMLElement;
    await act(async () => {
        container = render(<ServerDetail api={apiWith({ managedConsole })} server={server} />).container;
    });
    for (let i = 0; i < polls; i++) {
        if (i === 1) between?.();
        await act(async () => {
            await vi.advanceTimersByTimeAsync(1500);
        });
    }
    return [...container.querySelectorAll('.console-lines .line')].map((el) => el.textContent);
}

describe('웹 콘솔 읽기', () => {
    beforeAll(() => initI18n('en'));
    beforeEach(() => {
        vi.useFakeTimers();
        useData.setState({ modules: asModules([minecraft]), modulesLoaded: true });
    });
    afterEach(() => {
        Reflect.deleteProperty(document, 'hidden');
        vi.useRealTimers();
    });

    it('꺼진 서버의 지난 로그는 읽을 때마다 다시 붙지 않는다', async () => {
        // 데몬은 프로세스가 없으면 since 를 무시하고 매번 같은 디스크 꼬리를 준다
        const managedConsole = vi.fn().mockResolvedValue({
            running: false,
            source: 'disk',
            lines: [
                { id: 0, content: 'A' },
                { id: 1, content: 'B' },
            ],
        });
        expect(await shown(managedConsole, 'stopped', 3)).toEqual(['A', 'B']);
        expect(managedConsole).toHaveBeenLastCalledWith('s1', 0, 200, expect.objectContaining({ diskSeen: true }));
    });

    it.each([false, true])('탭 복귀 후 디스크 기록을 다시 읽는다 (첫 조회 실패 %s)', async (failFirst) => {
        let content = 'old';
        let failOnce = false;
        const managedConsole = vi.fn(async (_id, _since, _count, opts) => {
            if (failOnce) {
                failOnce = false;
                return { success: false, error: 'remote_host_gone' };
            }
            return { source: 'disk', lines: opts?.diskSeen ? [] : [{ id: 0, content }] };
        });
        const lines = await shown(managedConsole, 'stopped', 4, () => {
            content = 'new';
            failOnce = failFirst;
            for (const hidden of [true, false]) {
                Object.defineProperty(document, 'hidden', { configurable: true, value: hidden });
                document.dispatchEvent(new Event('visibilitychange'));
            }
        });
        expect(failOnce).toBe(false);
        expect(lines).toEqual(['new']);
        expect(managedConsole).toHaveBeenLastCalledWith('s1', 0, 200, expect.objectContaining({ diskSeen: true }));
    });

    it.each(['스트림 종료', '조회 오류', '조회 예외'])('%s 뒤 놓친 디스크 기록을 한 번 다시 읽는다', async (failure) => {
        let content = 'old';
        const tail = vi.fn(() => [{ id: 0, content }]);
        const managedConsole = vi.fn<WebApi['managedConsole']>(async (_id, _since, _count, opts) => ({
            source: 'disk',
            lines: opts?.diskSeen ? [] : tail(),
        }));
        let end: (() => void) | undefined;
        const managedConsoleStream: WebApi['managedConsoleStream'] = async (_id, _opts, update, onEnd) => {
            if (failure !== '스트림 종료') return null;
            // 릴레이는 요청을 받았지만 데몬은 스트림을 지원하지 않아 첫 조각 없이 끝낼 수도 있다.
            if (end) {
                const timer = setTimeout(onEnd, 10);
                return () => clearTimeout(timer);
            }
            end = onEnd;
            update({ source: 'disk', lines: [] });
            return () => {};
        };
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'stopped' });
        const api = apiWith({ managedConsole, managedConsoleStream });
        const view = render(<ServerDetail api={api} server={server} />);
        await act(async () => vi.advanceTimersByTimeAsync(10));
        const lines = () => [...view.container.querySelectorAll('.console-lines .line')].map((el) => el.textContent);
        expect(lines()).toEqual(['old']);
        if (failure === '스트림 종료') await act(async () => end?.());
        else if (failure === '조회 오류') managedConsole.mockResolvedValueOnce({ error: 'remote_host_gone' });
        else managedConsole.mockRejectedValueOnce(new Error('lost connection'));
        content = 'new';
        await act(async () => vi.advanceTimersByTimeAsync(40_000));
        expect(lines()).toEqual(['new']);
        expect(tail).toHaveBeenCalledTimes(2);
    });

    it('다시 시작한 서버의 새 줄이 이어서 보인다', async () => {
        // 새 프로세스의 버퍼는 세대(epoch)가 바뀌고 줄 번호가 0부터 다시 시작한다
        let run = 1;
        const managedConsole = vi.fn().mockImplementation(async (_id: string, since: number) => {
            const all =
                run === 1
                    ? Array.from({ length: 50 }, (_, i) => ({ id: i, content: `old${i}` }))
                    : [
                          { id: 0, content: 'new0' },
                          { id: 1, content: 'new1' },
                      ];
            return { running: true, epoch: run, stdin_available: true, lines: all.filter((l) => l.id >= since) };
        });
        const lines = await shown(managedConsole, 'running', 4, () => {
            run = 2;
        });
        expect(lines.slice(-2)).toEqual(['new0', 'new1']);
    });

    it('껐다 켜는 사이에 지난 로그를 읽어도 새 실행의 첫 줄을 놓치지 않는다', async () => {
        let phase = 0;
        const managedConsole = vi.fn().mockImplementation(async (_id: string, since: number) => {
            if (phase === 0)
                return { source: 'disk', lines: Array.from({ length: 5 }, (_, i) => ({ id: i, content: `disk${i}` })) };
            return { epoch: 7, lines: [{ id: 0, content: 'boot' }].filter((l) => l.id >= since) };
        });
        const lines = await shown(managedConsole, 'stopped', 3, () => {
            phase = 1;
        });
        expect(lines).toEqual(['disk0', 'disk1', 'disk2', 'disk3', 'disk4', 'boot']);
    });

    it('처음 읽은 뒤로는 스트림으로 받아 주기 조회를 쉬고, 프로세스에 다시 붙으면 그 버퍼로 바꾼다', async () => {
        const managedConsole = vi.fn().mockResolvedValue({ epoch: 1, stdin_available: true, lines: [{ id: 0, content: 'hello' }] });
        let update: (body: unknown) => void = () => {};
        const close = vi.fn();
        const managedConsoleStream = vi.fn(async (_id: string, _opts: object, onUpdate: (body: unknown) => void) => {
            update = onUpdate;
            return close;
        });
        const server = asServer({ id: 's1', name: 'MC', module: 'minecraft', status: 'running' });
        let view!: ReturnType<typeof render>;
        await act(async () => {
            view = render(<ServerDetail api={apiWith({ managedConsole, managedConsoleStream })} server={server} />);
        });
        expect(managedConsoleStream).toHaveBeenCalledWith('s1', expect.objectContaining({ since: 1, epoch: 1 }), expect.any(Function), expect.any(Function));
        const text = () => [...view.container.querySelectorAll('.console-lines .line')].map((el) => el.textContent);
        await act(async () => update({ epoch: 1, lines: [{ id: 1, content: 'world' }] }));
        expect(text()).toEqual(['hello', 'world']);
        await act(async () => update({ epoch: 2, reset: true, lines: [{ id: 0, content: 'again' }] }));
        expect(text()).toEqual(['again']);
        await act(async () => {
            await vi.advanceTimersByTimeAsync(10_000);
        });
        expect(managedConsole).toHaveBeenCalledTimes(1);
        Object.defineProperty(document, 'hidden', { value: true, configurable: true });
        document.dispatchEvent(new Event('visibilitychange'));
        await act(async () => update({ epoch: 2, lines: [{ id: 1, content: 'late' }] }));
        Object.defineProperty(document, 'hidden', { value: false, configurable: true });
        expect(text()).toEqual(['again']);
        view.unmount();
        expect(close).toHaveBeenCalledTimes(1);
    });
});
