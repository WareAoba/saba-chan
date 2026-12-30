/**
 * 서버 목록 요청 둘이 겹쳐 먼저 보낸 것이 늦게 오면, 옛 상태가 한 폴링 동안 보였다.
 */
import { act } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { setupServerStore } from './serverStore';

describe('서버 목록 응답 순서', () => {
    it.each([true, false])(
        '처음부터 원격 PC에 닿지 않으면 최신 요청만 재시도한다 (연결 복구 %s)',
        async (recovered) => {
            vi.useFakeTimers();
            try {
                const { result } = setupServerStore({ loading: true });
                const list = vi.fn().mockResolvedValue({ error: 'offline' });
                window.api = { serverList: list } as unknown as typeof window.api;
                window.showToast = vi.fn();
                await act(async () => {
                    const first = result.current.fetchServers();
                    await vi.advanceTimersByTimeAsync(300);
                    if (recovered)
                        list.mockResolvedValueOnce({ servers: [{ id: 's1', name: 'S', status: 'running' }] });
                    const second = result.current.fetchServers();
                    await vi.advanceTimersByTimeAsync(3000);
                    await Promise.all([first, second]);
                });
                expect(list).toHaveBeenCalledTimes(recovered ? 2 : 4);
                if (recovered) expect(result.current.servers[0].status).toBe('running');
                expect(result.current.loading).toBe(false);
                expect(window.showToast).not.toHaveBeenCalled();
            } finally {
                vi.useRealTimers();
            }
        },
    );

    it('늦게 온 옛 응답은 새 응답을 덮지 않는다', async () => {
        const { result } = setupServerStore();
        const srv = (status: string) => ({ servers: [{ id: 's1', name: 'S', module: 'game', status }] });
        let releaseOld!: (value?: unknown) => void;
        window.showToast = vi.fn();
        window.api = {
            serverList: vi
                .fn()
                .mockReturnValueOnce(new Promise((resolve) => (releaseOld = () => resolve(srv('stopped')))))
                .mockResolvedValueOnce(srv('running')),
        } as unknown as typeof window.api;
        let first: Promise<unknown>;
        await act(async () => {
            first = result.current.fetchServers();
            await result.current.fetchServers();
        });
        expect(result.current.servers[0].status).toBe('running');
        await act(async () => {
            releaseOld();
            await first;
        });
        expect(result.current.servers[0].status).toBe('running');
    });
});
