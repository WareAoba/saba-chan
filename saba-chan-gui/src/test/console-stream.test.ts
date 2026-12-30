import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useMultiConsole } from '../hooks/useMultiConsole';
import { useConsoleStore } from '../stores/useConsoleStore';
import { useServerStore } from '../stores/useServerStore';
import type { Server } from '../stores/useServerStore';

const contents = () => useConsoleStore.getState().consoles.a.lines.map((l: { content: string }) => l.content);

type Update = (body: unknown) => void;

const setup = (managedConsoleStream: unknown) => {
    window.api.managedConsole = vi.fn(async () => ({ epoch: 1, lines: [{ id: 0, content: 'hello' }] })) as never;
    window.api.managedConsoleStream = managedConsoleStream as never;
    return renderHook(() => useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }));
};

describe('콘솔: 화면에 보이는 콘솔은 스트림으로 받는다', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        useServerStore.setState({ servers: [{ id: 'a', name: 'A', pid: 10 }] as Server[] });
    });
    afterEach(() => {
        useConsoleStore.setState({ consoles: {} });
        vi.useRealTimers();
    });

    it('받은 데부터 스트림을 열어 오는 줄을 붙이고, 프로세스에 다시 붙으면 그 버퍼로 바꾸고, 화면에서 사라지면 닫는다', async () => {
        let update: Update = () => {};
        const close = vi.fn();
        const stream = vi.fn(async (_id: string, _opts: object, onUpdate: Update) => {
            update = onUpdate;
            return close;
        });
        const { result } = setup(stream);
        act(() => result.current.openConsole('a', 'A'));
        await act(async () => vi.advanceTimersByTimeAsync(100));
        let unwatch: () => void = () => {};
        act(() => {
            unwatch = result.current.watchConsole('a');
        });
        await act(async () => vi.advanceTimersByTimeAsync(100));
        expect(stream).toHaveBeenCalledTimes(1);
        expect(stream.mock.calls[0][1]).toMatchObject({ since: 1, epoch: 1 });

        const polls = (window.api.managedConsole as ReturnType<typeof vi.fn>).mock.calls.length;
        act(() => update({ epoch: 1, lines: [{ id: 1, content: 'world' }] }));
        expect(contents()).toEqual(['hello', 'world']);
        act(() => update({ epoch: 2, reset: true, lines: [{ id: 0, content: 'again' }] }));
        expect(contents()).toEqual(['again']);
        // 스트림이 열려 있는 동안은 주기 조회를 하지 않는다
        await act(async () => vi.advanceTimersByTimeAsync(10_000));
        expect((window.api.managedConsole as ReturnType<typeof vi.fn>).mock.calls.length).toBe(polls);

        act(() => unwatch());
        expect(close).toHaveBeenCalledTimes(1);
        act(() => update({ epoch: 1, lines: [{ id: 2, content: 'late' }] }));
        expect(contents()).toEqual(['again']);
        result.current.closeConsole('a');
    });

    it.each(['스트림 종료', '조회 오류', '조회 예외'])('%s 뒤 놓친 디스크 기록만 한 번 잇는다', async (failure) => {
        useServerStore.setState({ servers: [{ id: 'a', name: 'A', pid: 0 }] as Server[] });
        const history = ['old'];
        const tail = vi.fn(() => history.map((content, id) => ({ id, content })));
        let end: (() => void) | undefined;
        const stream: typeof window.api.managedConsoleStream = async (_id, _opts, update, onEnd) => {
            if (failure !== '스트림 종료') return null;
            if (end) {
                const timer = setTimeout(onEnd, 10);
                return () => clearTimeout(timer);
            }
            end = onEnd;
            update({ source: 'disk', lines: tail() });
            return () => {};
        };
        const { result } = setup(stream);
        const read = vi.fn<typeof window.api.managedConsole>(async (_id, _since, _count, opts) => ({
            source: 'disk',
            lines: opts?.diskSeen ? [] : tail(),
        }));
        window.api.managedConsole = read;
        act(() => {
            result.current.openConsole('a', 'A');
            result.current.watchConsole('a');
        });
        await act(async () => vi.advanceTimersByTimeAsync(10));
        expect(contents()).toEqual(['old']);
        if (failure === '스트림 종료') act(() => end?.());
        else if (failure === '조회 오류') read.mockResolvedValueOnce({ error: 'remote_host_gone' });
        else read.mockRejectedValueOnce(new Error('lost connection'));
        history.push('new');
        // 스트림을 다시 열 수 없어도 정상 조회가 이어지면 디스크를 매번 읽지 않는다.
        await act(async () => vi.advanceTimersByTimeAsync(40_000));
        expect(contents()).toEqual(['old', 'new']);
        expect(tail).toHaveBeenCalledTimes(2);
        result.current.closeConsole('a');
    });

    it.each(['원격 PC 오프라인', '조회 예외'])(
        '%s 때는 실행 중이던 서버도 천천히 조회하고, 복구되면 이어 읽는다',
        async (failure) => {
            const { result } = setup(vi.fn().mockResolvedValue(null));
            const read = vi
                .fn<typeof window.api.managedConsole>()
                .mockResolvedValueOnce({ epoch: 1, lines: [{ id: 0, content: 'old' }] });
            if (failure === '원격 PC 오프라인')
                read.mockResolvedValue({ error: 'offline', error_code: 'remote_unreachable' });
            else read.mockRejectedValue(new Error('lost connection'));
            window.api.managedConsole = read;
            act(() => {
                result.current.openConsole('a', 'A');
                result.current.watchConsole('a');
            });
            await act(async () => vi.advanceTimersByTimeAsync(5_000));
            expect(read).toHaveBeenCalledTimes(2);
            expect(contents()).toEqual(['old']);

            read.mockResolvedValueOnce({ epoch: 1, lines: [{ id: 1, content: 'new' }] }).mockResolvedValue({
                epoch: 1,
                lines: [],
            });
            await act(async () => vi.advanceTimersByTimeAsync(1_100));
            expect(read.mock.calls[2][1]).toBe(1);
            expect(read.mock.calls[3][1]).toBe(2);
            expect(contents()).toEqual(['old', 'new']);
            result.current.closeConsole('a');
        },
    );

    it('콘솔을 닫으면 스트림도 닫는다', async () => {
        const close = vi.fn();
        const { result } = setup(vi.fn(async () => close));
        act(() => result.current.openConsole('a', 'A'));
        act(() => void result.current.watchConsole('a'));
        await act(async () => vi.advanceTimersByTimeAsync(100));
        act(() => result.current.closeConsole('a'));
        expect(close).toHaveBeenCalledTimes(1);
    });

    it('스트림을 열지 못하면(옛 릴레이·연결 실패) 기다리는 조회로 읽고, 한동안 다시 열어 보지 않는다', async () => {
        const stream = vi.fn(async () => null);
        const { result } = setup(stream);
        act(() => result.current.openConsole('a', 'A'));
        act(() => void result.current.watchConsole('a'));
        await act(async () => vi.advanceTimersByTimeAsync(5_000));
        expect(stream).toHaveBeenCalledTimes(1);
        const calls = (window.api.managedConsole as ReturnType<typeof vi.fn>).mock.calls;
        expect(calls.at(-1)?.[3]).toMatchObject({ wait: expect.any(Number) });
        result.current.closeConsole('a');
    });
});
