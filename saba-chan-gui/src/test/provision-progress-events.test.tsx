/**
 * 얇은 클라이언트 점검 7번: 설치 진행률을 1.2초마다 묻지 않고 데몬의 `provision.progress` 이벤트로 받는다.
 * 이벤트가 없는 셸에서만 예전처럼 자주 묻는다.
 */
import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useInstanceMaintenance, useMaintenanceStore } from '../hooks/useInstanceMaintenance';
import type { Server } from '../stores/useServerStore';

const server = { id: 's1', name: 'pal', module: 'palworld', status: 'stopped', provisioning: true } as Server;
let listeners: ((ev: unknown) => void)[] = [];
const emit = (data: object) => {
    for (const l of listeners) l({ type: 'provision.progress', data: { instance: 'pal', ...data } });
};

beforeEach(() => {
    vi.useFakeTimers();
    listeners = [];
    useMaintenanceStore.setState({ byId: {} });
    window.api = {
        instanceProvisionProgress: vi.fn().mockResolvedValue({ active: true, step: 1, done: false }),
        onDaemonEvent: vi.fn((cb: (ev: unknown) => void) => {
            listeners.push(cb);
            return () => {
                listeners = listeners.filter((l) => l !== cb);
            };
        }),
    } as unknown as typeof window.api;
});
afterEach(() => vi.useRealTimers());

describe('설치 진행률', () => {
    it('이벤트를 받는 동안에는 자주 묻지 않고 이벤트로 진행률과 완성을 보인다', async () => {
        const { unmount } = renderHook(() => useInstanceMaintenance(server));
        await act(async () => vi.advanceTimersByTimeAsync(5000));
        expect(window.api.instanceProvisionProgress).toHaveBeenCalledTimes(1);
        expect(window.api.instanceProvisionProgress).toHaveBeenCalledWith(server.id);
        expect(useMaintenanceStore.getState().byId.s1?.provisionProgress).toMatchObject({ step: 1 });

        act(() => emit({ step: 2, done: false }));
        expect(useMaintenanceStore.getState().byId.s1?.provisionProgress).toMatchObject({ step: 2, active: true });
        act(() => emit({ instance: 'other', step: 9 }));
        expect(useMaintenanceStore.getState().byId.s1?.provisionProgress).toMatchObject({ step: 2 });

        act(() => emit({ step: 3, done: true }));
        expect(useMaintenanceStore.getState().byId.s1).toMatchObject({ cooked: true, provisionProgress: { done: true } });
        unmount();
    });

    it('조회 중에 받은 진행률을 이전 응답이 덮어쓰지 않는다', async () => {
        const { unmount } = renderHook(() => useInstanceMaintenance(server));
        act(() => emit({ step: 2, done: false }));
        await act(async () => vi.advanceTimersByTimeAsync(1));
        expect(useMaintenanceStore.getState().byId.s1?.provisionProgress).toMatchObject({ step: 2 });
        unmount();
    });

    it('이전 완료 표시가 남아 있을 때도 다음 작업의 진행률과 결과를 받는다', async () => {
        const { unmount } = renderHook(() => useInstanceMaintenance(server));
        await act(async () => vi.advanceTimersByTimeAsync(1));
        act(() => emit({ step: 4, done: true }));
        act(() => emit({ step: 1, done: false }));
        expect(useMaintenanceStore.getState().byId.s1).toMatchObject({
            cooked: false,
            provisionProgress: { step: 1, done: false },
        });
        vi.mocked(window.api.instanceProvisionProgress).mockResolvedValue({ active: true, done: true, error: 'failed' });
        await act(async () => vi.advanceTimersByTimeAsync(11000));
        expect(useMaintenanceStore.getState().byId.s1?.provisionProgress).toMatchObject({ done: true, error: 'failed' });
        expect(window.api.instanceProvisionProgress).toHaveBeenCalledTimes(2);
        unmount();
    });

    it('이벤트 스트림이 끊겨 있으면 예전처럼 자주 묻는다', async () => {
        window.api.daemonEventsLive = vi.fn(() => false) as never;
        const { unmount } = renderHook(() => useInstanceMaintenance(server));
        await act(async () => vi.advanceTimersByTimeAsync(5000));
        expect((window.api.instanceProvisionProgress as ReturnType<typeof vi.fn>).mock.calls.length).toBeGreaterThanOrEqual(4);
        unmount();
        delete (window.api as Partial<typeof window.api>).daemonEventsLive;
    });

    it('숨은 창에서는 조회를 쉬고 다시 보이면 즉시 읽는다', async () => {
        const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
        const { unmount } = renderHook(() => useInstanceMaintenance(server));
        try {
            await act(async () => vi.advanceTimersByTimeAsync(11000));
            expect(window.api.instanceProvisionProgress).not.toHaveBeenCalled();
            hidden.mockReturnValue(false);
            await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
            expect(window.api.instanceProvisionProgress).toHaveBeenCalledOnce();
        } finally {
            unmount();
            hidden.mockRestore();
        }
    });
});
