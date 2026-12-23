import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { MoreTab } from '../components/MoreTab';
import { initI18n } from '../i18n';
import { mockApi } from './mocks';

beforeAll(() => initI18n('en'));
afterEach(cleanup);

const line = (id: number, message: string) => ({ id, timestamp: Date.now(), level: 'info', target: 'x', message });

describe('웹 데몬 로그', () => {
    it('스트림 없이 조회하다가 데몬이 재시작되면 이전 줄 번호를 버리고 새 기록만 보인다', async () => {
        vi.useFakeTimers();
        try {
            const daemonConsole = vi.fn()
                .mockResolvedValueOnce({ epoch: 5, lines: [line(49, 'old')] })
                .mockResolvedValueOnce({ epoch: 6, lines: [line(50, 'last')] })
                .mockResolvedValue({ epoch: 6, lines: [line(1, 'new'), line(50, 'last')] });
            const api = mockApi({ daemonConsole, systemMetrics: vi.fn().mockResolvedValue(null) });
            render(<MoreTab api={api} />);
            await act(async () => fireEvent.click(screen.getByText('Daemon log')));
            await act(async () => vi.advanceTimersByTimeAsync(3000));
            expect(screen.queryByText('old')).toBeNull();
            expect(screen.getByText('new')).toBeTruthy();
            expect(screen.getAllByText('last')).toHaveLength(1);
        } finally {
            vi.useRealTimers();
        }
    });

    it('처음 읽은 뒤로는 스트림으로 새 줄을 받고, 데몬이 다시 켜져 처음부터 오면 받은 줄을 바꾼다', async () => {
        const daemonConsole = vi.fn().mockResolvedValue({ epoch: 5, lines: [line(3, 'first')] });
        let update: (body: unknown) => void = () => {};
        const close = vi.fn();
        const daemonConsoleStream = vi.fn(async (_opts: object, onUpdate: (body: unknown) => void) => {
            update = onUpdate;
            return close;
        });
        const api = mockApi({ daemonConsole, daemonConsoleStream, systemMetrics: vi.fn().mockResolvedValue(null) });
        const view = render(<MoreTab api={api} />);
        await act(async () => fireEvent.click(screen.getByText('Daemon log')));
        await act(async () => {});
        expect(daemonConsoleStream).toHaveBeenCalledWith({ since: 4, epoch: 5 }, expect.any(Function), expect.any(Function));

        await act(async () => update({ epoch: 5, lines: [line(4, 'second')] }));
        expect(screen.queryByText('second')).not.toBeNull();
        await act(async () => update({ epoch: 6, reset: true, lines: [line(1, 'again')] }));
        expect(screen.queryByText('first')).toBeNull();
        expect(screen.queryByText('again')).not.toBeNull();
        Object.defineProperty(document, 'hidden', { value: true, configurable: true });
        fireEvent(document, new Event('visibilitychange'));
        await act(async () => update({ epoch: 6, lines: [line(2, 'late')] }));
        Object.defineProperty(document, 'hidden', { value: false, configurable: true });
        expect(screen.queryByText('late')).toBeNull();
        view.unmount();
        expect(close).toHaveBeenCalledTimes(1);
        expect(daemonConsole).toHaveBeenCalledTimes(1);
    });
});
