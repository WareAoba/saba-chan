/**
 * 작은 창(트레이 팝업·펫)의 서버 목록: 이벤트로 부른 읽기와 주기 읽기가 겹쳐도
 * 늦게 온 옛 목록이 새 목록을 덮지 않는다.
 */
import { act, renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { useQuickServers } from '../components/shell/ServerQuickList';

afterEach(() => {
    for (const k of ['daemonStatus', 'daemonTarget', 'serverList', 'onDaemonEvent'])
        delete (window.api as unknown as Record<string, unknown>)[k];
});

function openQuickServers() {
    let emit: (ev: unknown) => void = () => {};
    window.api.daemonStatus = vi.fn().mockResolvedValue({ running: true });
    window.api.daemonTarget = vi.fn().mockResolvedValue({ target: null });
    window.api.onDaemonEvent = vi.fn((cb) => {
        emit = cb;
        return () => {};
    }) as never;
    const { result, unmount } = renderHook(() => useQuickServers(60_000));
    return { result, unmount, emit };
}

it('먼저 보낸 읽기의 답이 늦게 와도 나중 읽기의 목록을 남긴다', async () => {
    const answers: ((v: unknown) => void)[] = [];
    window.api.serverList = vi.fn(() => new Promise((r) => answers.push(r))) as never;
    const { result, emit } = openQuickServers();
    await act(async () => {});
    await act(async () => emit({ type: 'instance.started', data: { instance_id: 'a' } }));
    expect(answers).toHaveLength(2);
    await act(async () => answers[1]({ servers: [{ id: 'a', name: '새', status: 'running' }] }));
    await act(async () => answers[0]({ servers: [{ id: 'a', name: '옛', status: 'stopped' }] }));
    expect(result.current.servers.map((s) => s.name)).toEqual(['새']);
});

it('숨긴 작은 창은 서버 변경 신호를 받아도 다시 보일 때 한 번만 읽는다', async () => {
    const visibility = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
    window.api.serverList = vi
        .fn()
        .mockResolvedValueOnce({ servers: [{ id: 'a', name: '옛' }] })
        .mockResolvedValueOnce({ servers: [{ id: 'a', name: '새' }] });
    const { result, emit, unmount } = openQuickServers();
    try {
        await act(async () => {});
        expect(result.current.servers.map((s) => s.name)).toEqual(['옛']);
        await act(async () => {
            visibility.mockReturnValue(true);
            document.dispatchEvent(new Event('visibilitychange'));
            emit({ type: 'instance.player', data: { instance_id: 'a' } });
            emit({ type: 'servers.changed', data: {} });
        });
        expect(window.api.daemonStatus).toHaveBeenCalledTimes(1);
        expect(window.api.serverList).toHaveBeenCalledTimes(1);
        await act(async () => {
            visibility.mockReturnValue(false);
            document.dispatchEvent(new Event('visibilitychange'));
        });
        expect(window.api.serverList).toHaveBeenCalledTimes(2);
        expect(result.current.servers.map((s) => s.name)).toEqual(['새']);
    } finally {
        unmount();
        visibility.mockRestore();
    }
});
