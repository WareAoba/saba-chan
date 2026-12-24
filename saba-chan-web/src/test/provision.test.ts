import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { provisionView, useProvision } from '../components/useProvision';
import type { WebApi } from '../types';

it('서버 이름이 바뀌어도 같은 ID로 설치를 확인하고 닫기가 거절되면 실패 표시를 유지한다', async () => {
    const api = {
        instanceProvisionProgress: vi.fn().mockResolvedValue({ active: true, done: true, error: 'failed' }),
        instanceDismissProvision: vi.fn().mockResolvedValueOnce({ success: false }).mockResolvedValueOnce({ success: true }),
    } as unknown as WebApi;
    const server = { provisioning: true, id: 'same-id', name: 'first' };
    const { result, rerender, unmount } = renderHook((s) => useProvision(api, s), { initialProps: server });
    await act(async () => {});
    rerender({ ...server, name: 'second' });
    await act(async () => { await result.current.dismiss(); });
    expect(result.current.view?.state).toBe('failed');
    expect(api.instanceProvisionProgress).toHaveBeenCalledWith(server.id);
    expect(api.instanceDismissProvision).toHaveBeenCalledWith(server.id);
    await act(async () => { await result.current.dismiss(); });
    expect(result.current.view).toBeNull();
    unmount();
});

describe('설치 진행 보기', () => {
    it('설치 중이 아니면 아무것도 보이지 않는다', () => {
        expect(provisionView(null)).toBe(null);
        expect(provisionView({ active: false })).toBe(null);
    });

    it('끝나지 않았으면 진행률과 메시지', () => {
        expect(provisionView({ active: true, done: false, percent: 40, message: 'jar' })).toEqual({
            state: 'running',
            percent: 40,
            message: 'jar',
        });
    });

    it('실패로 끝나면 오류와, PC 에서 할 일이 있는지', () => {
        const v = provisionView({
            active: true,
            done: true,
            success: false,
            error: 'no',
            action_required: 'sandbox_unavailable',
        });
        expect(v).toEqual({ state: 'failed', error: 'no', pcNeeded: true });
    });

    it('성공으로 끝나면 done', () => {
        expect(provisionView({ active: true, done: true, success: true })).toEqual({ state: 'done' });
    });
});
