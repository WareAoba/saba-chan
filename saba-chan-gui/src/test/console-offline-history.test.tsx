/**
 * 꺼진 서버의 콘솔: 지난 로그는 그대로 보이고, 꺼져 있다는 표시가 위에 붙는다.
 * 끄기를 눌러도 콘솔 기록을 비우지 않고, 처음 열 때는 5초를 기다리지 않고 바로 읽는다.
 */
import { act, render, renderHook, screen } from '@testing-library/react';
import i18n from 'i18next';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ServerConsole } from '../components/servers/ServerConsole';
import { useMultiConsole } from '../hooks/useMultiConsole';
import { PageActiveContext } from '../hooks/usePageActive';
import { type ConsoleEntry, useConsoleStore } from '../stores/useConsoleStore';
import { type Server, useServerStore } from '../stores/useServerStore';
import { lastModal, setupServerStore } from './serverStore';

const consoleOf = (server: Server, lines: unknown[]) =>
    render(
        <ServerConsole
            server={server}
            state={{ lines, input: '' } as ConsoleEntry}
            quickCommands={[]}
            openConsole={() => {}}
            setConsoleInput={() => {}}
            sendConsoleCommand={() => {}}
        />,
    );

describe('꺼진 서버의 콘솔', () => {
    afterEach(() => {
        Object.defineProperty(document, 'hidden', { configurable: true, value: false });
        useConsoleStore.setState({ consoles: {} });
        vi.useRealTimers();
    });

    it('지난 로그를 보이고 꺼져 있다는 표시를 붙인다', () => {
        consoleOf({ id: 'a', name: 'A', status: 'stopped' } as Server, [{ id: 0, content: 'Done (6.2s)!', key: 1 }]);
        expect(screen.getByText('Done (6.2s)!')).toBeTruthy();
        expect(i18n.t('gui:shell.console_offline_history')).not.toBe('shell.console_offline_history');
        expect(screen.getByRole('status').textContent).toContain(i18n.t('gui:shell.console_offline_history'));
    });

    it('켜져 있으면 꺼짐 표시가 없다', () => {
        consoleOf({ id: 'a', name: 'A', status: 'running' } as Server, [{ id: 0, content: 'tick', key: 1 }]);
        expect(screen.queryByText(i18n.t('gui:shell.console_offline_history'))).toBeNull();
    });

    it('서버 탭에서 나가면 스트림을 닫고 돌아온 뒤 새 기록을 받는다', async () => {
        vi.useFakeTimers();
        const server = { id: 'a', name: 'A', status: 'stopped' } as Server;
        useServerStore.setState({ servers: [server] });
        const close = vi.fn();
        let content = 'old';
        const stream: typeof window.api.managedConsoleStream = async (_id, options, update) => {
            update({ source: 'disk', lines: options.diskSeen ? [] : [{ id: 0, content }] });
            return close;
        };
        window.api.managedConsoleStream = vi.fn(stream);
        window.api.managedConsole = vi.fn().mockResolvedValue({ source: 'disk', lines: [] });
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        const page = (active: boolean) => (
            <PageActiveContext.Provider value={active}>
                <ServerConsole server={server} {...result.current} />
            </PageActiveContext.Provider>
        );
        const view = render(page(false));
        try {
            await act(async () => vi.advanceTimersByTimeAsync(10));
            expect(window.api.managedConsoleStream).not.toHaveBeenCalled();
            view.rerender(page(true));
            await act(async () => vi.advanceTimersByTimeAsync(10));
            expect(window.api.managedConsoleStream).toHaveBeenCalledTimes(1);
            view.rerender(page(false));
            expect(close).toHaveBeenCalledTimes(1);
            await act(async () => vi.advanceTimersByTimeAsync(500));
            expect(window.api.managedConsole).not.toHaveBeenCalled();
            content = 'new';
            view.rerender(page(true));
            await act(async () => vi.advanceTimersByTimeAsync(10));
            expect(window.api.managedConsoleStream).toHaveBeenCalledTimes(2);
            expect(useConsoleStore.getState().consoles.a.lines.map((l) => l.content)).toEqual(['old', 'new']);
        } finally {
            view.unmount();
            result.current.closeConsole('a');
            delete (window.api as Partial<typeof window.api>).managedConsoleStream;
        }
    });

    it('처음 열면 꺼진 서버도 기다리지 않고 지난 로그를 읽는다', async () => {
        vi.useFakeTimers();
        useServerStore.setState({ servers: [{ id: 'a', name: 'A', pid: 0 }] as Server[] });
        window.api.managedConsole = vi.fn(async () => ({
            source: 'disk',
            lines: [{ id: 0, content: 'old line' }],
        })) as never;
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        act(() => result.current.openConsole('a', 'A'));
        await act(async () => vi.advanceTimersByTimeAsync(50));
        expect(useConsoleStore.getState().consoles.a.lines.map((l: { content: string; key?: unknown }) => l.content)).toEqual(['old line']);
        await act(async () => vi.advanceTimersByTimeAsync(5000));
        expect(window.api.managedConsole).toHaveBeenLastCalledWith('a', 0, 200, expect.objectContaining({ diskSeen: true }));
        result.current.closeConsole('a');
    });

    it('창을 숨긴 사이 실행과 종료가 끝나면 지난 출력 뒤에 새 기록만 한 번 잇는다', async () => {
        vi.useFakeTimers();
        const contents = ['old'];
        useServerStore.setState({ servers: [{ id: 'a', name: 'A', pid: 0 }] as Server[] });
        window.api.managedConsole = vi.fn(async (_id, _since, _count, options) => ({
            source: 'disk',
            lines: options?.diskSeen ? [] : contents.map((content, id) => ({ content, id })),
        })) as typeof window.api.managedConsole;
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        act(() => result.current.openConsole('a', 'A'));
        await act(async () => vi.advanceTimersByTimeAsync(10));
        contents.push('new');
        for (let i = 0; i < 2; i++) {
            for (const hidden of [true, false]) {
                Object.defineProperty(document, 'hidden', { configurable: true, value: hidden });
                document.dispatchEvent(new Event('visibilitychange'));
            }
            await act(async () => vi.advanceTimersByTimeAsync(10));
        }
        expect(useConsoleStore.getState().consoles.a.lines.map((l) => l.content)).toEqual(['old', 'new']);
        result.current.closeConsole('a');
    });

    it.each([false, true])('복귀 때 스트림 실패 뒤 새 기록을 한 번 잇는다 (첫 조회 실패 %s)', async (failFirst) => {
        vi.useFakeTimers();
        const contents = ['old'];
        useServerStore.setState({ servers: [{ id: 'a', name: 'A', pid: 0 }] as Server[] });
        const read = vi.fn(async (_id, _since, _count, options) => ({
            source: 'disk',
            lines: options?.diskSeen ? [] : contents.map((content, id) => ({ content, id })),
        }));
        const close = vi.fn();
        const stream = vi.fn().mockResolvedValueOnce(close).mockResolvedValue(null);
        window.api.managedConsole = read as typeof window.api.managedConsole;
        window.api.managedConsoleStream = stream;
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        try {
            act(() => result.current.openConsole('a', 'A'));
            await act(async () => vi.advanceTimersByTimeAsync(10));
            act(() => void result.current.watchConsole('a'));
            await act(async () => vi.advanceTimersByTimeAsync(10));
            expect(stream).toHaveBeenCalledTimes(1);
            if (failFirst) read.mockRejectedValueOnce(new Error('lost connection'));
            for (const hidden of [true, false]) {
                Object.defineProperty(document, 'hidden', { configurable: true, value: hidden });
                document.dispatchEvent(new Event('visibilitychange'));
                if (hidden) contents.push('new');
            }
            await act(async () => vi.advanceTimersByTimeAsync(100));
            expect(read).toHaveBeenCalledTimes(2);
            await act(async () => vi.advanceTimersByTimeAsync(10_000));
            expect(close).toHaveBeenCalledTimes(1);
            expect(stream).toHaveBeenCalledTimes(2);
            expect(read).toHaveBeenLastCalledWith('a', 0, 200, expect.objectContaining({ diskSeen: true }));
            expect(useConsoleStore.getState().consoles.a.lines.map((l) => l.content)).toEqual(['old', 'new']);
        } finally {
            result.current.closeConsole('a');
            delete (window.api as Partial<typeof window.api>).managedConsoleStream;
        }
    });

    it('끄기를 눌러도 콘솔을 닫지 않는다 (지난 로그가 남는다)', async () => {
        vi.useFakeTimers({ shouldAdvanceTime: true });
        const servers = [{ id: 'a', name: 'A', module: 'game', status: 'running', pid: 5 }] as Server[];
        const closeConsole = vi.fn();
        window.api = {
            ...window.api,
            serverList: vi.fn().mockResolvedValue({ servers }),
            instanceStop: vi.fn().mockResolvedValue({ success: true }),
            instanceStatus: vi.fn().mockResolvedValue({ status: 'stopped' }),
        } as unknown as typeof window.api;
        window.showToast = vi.fn();
        const { result, setModal } = setupServerStore({ servers });
        await act(async () => result.current.stopServer('a'));
        await act(async () => lastModal(setModal).onConfirm());
        await act(async () => vi.advanceTimersByTimeAsync(1500));
        expect(window.api.instanceStop).toHaveBeenCalled();
        expect(closeConsole).not.toHaveBeenCalled();
    });
});
