import { act, cleanup, fireEvent, render, renderHook, screen } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { useLiveData } from '../App';
import { art } from '../art';
import { ServersTab } from '../components/ServersTab';
import { initI18n } from '../i18n';
import { useApp, useData } from '../store';
import type { PcEvent } from '../types';
import { mockApi } from './mocks';

const flush = () => act(async () => {});
const listed = { servers: [{ id: 'a', name: 'Alpha', status: 'stopped', module: 'mc' }] };
const failed = { error: 'internal detail (HTTP 502)' };

function pending() {
    let resolve!: (value: object) => void;
    const promise = new Promise<object>((done) => {
        resolve = done;
    });
    return { promise, resolve };
}

async function openList(serverList: () => Promise<unknown>) {
    let emit: (event: PcEvent) => void = () => {};
    const api = mockApi({
        serverList,
        moduleList: async () => ({ modules: [] }),
        onDaemonEvent: (cb: typeof emit) => {
            emit = cb;
        },
    });
    renderHook(() => useLiveData(api, true));
    render(<ServersTab api={api} />);
    await flush();
    return () => emit({ type: 'resync', data: {} });
}

describe('서버 목록의 첫 조회와 갱신', () => {
    beforeAll(() => initI18n('ko'));
    beforeEach(() => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        useApp.setState({ session: { ...useApp.getState().session, phase: 'ready', hostId: 'first' } });
        useData.setState(useData.getInitialState());
    });
    afterEach(() => {
        cleanup();
        useApp.setState(useApp.getInitialState());
        vi.useRealTimers();
    });

    it('실패는 빈 목록과 구분하고, 다시 시도 중에는 기존 로딩 표시만 쓴다', async () => {
        const next = pending();
        const list = vi.fn().mockResolvedValueOnce(failed).mockReturnValueOnce(next.promise);
        await openList(list);
        expect(screen.getByRole('heading', { name: '서버 목록을 불러오지 못했어요' })).toBeTruthy();
        expect(document.body.textContent).not.toMatch(/아직 서버|internal detail|502/);
        expect(useData.getState().serversLoaded).toBe(false);
        const retry = screen.getByRole('button', { name: '다시 시도' });
        retry.focus();
        fireEvent.click(retry);
        expect(screen.getByText('불러오는 중…')).toBeTruthy();
        expect(document.querySelector('.servers-list img')).toBeNull();
        await act(async () => vi.advanceTimersByTimeAsync(8000));
        expect(list).toHaveBeenCalledTimes(2);

        await act(async () => next.resolve({ servers: [] }));
        expect(screen.getByRole('heading', { name: '아직 서버가 없어요' })).toBeTruthy();
        expect(document.querySelector('img')?.getAttribute('src')).toBe(art.sleep);
        const add = screen.getByRole('button', { name: '서버 추가' });
        expect(document.activeElement).toBe(add);
        fireEvent.click(add);
        expect(screen.getByRole('dialog', { name: '서버 추가' })).toBeTruthy();
        expect(list).toHaveBeenCalledTimes(2);
    });

    it('거절된 요청과 실패 본문에 든 빈 배열을 오류로 처리하고, 기존 목록은 남긴다', async () => {
        const list = vi
            .fn()
            .mockResolvedValueOnce(listed)
            .mockRejectedValueOnce(new Error('private'))
            .mockResolvedValueOnce({ success: false, servers: [], error: 'private' })
            .mockResolvedValue(listed);
        await openList(list);
        await act(async () => vi.advanceTimersByTimeAsync(4000));
        expect(screen.getByText('Alpha')).toBeTruthy();
        fireEvent.click(screen.getByRole('button', { name: '다시 시도' }));
        await flush();
        expect(screen.getByText('Alpha')).toBeTruthy();
        expect(document.body.textContent).not.toMatch(/private|아직 서버/);
        expect(screen.getByRole('button', { name: '다시 시도' })).toBeTruthy();
        await act(async () => vi.advanceTimersByTimeAsync(4000));
        expect(screen.queryByRole('button', { name: '다시 시도' })).toBeNull();
        expect(screen.getByText('Alpha')).toBeTruthy();
    });

    it.each([
        ['실패 → 빈 목록', failed, { servers: [] }],
        ['빈 목록 → 실패', { servers: [] }, failed],
    ])('추가 창을 연 채 목록이 바뀌어도 닫으면 추가 버튼으로 돌아간다 (%s)', async (_label, first, next) => {
        const list = vi.fn().mockResolvedValueOnce(first).mockResolvedValue(next);
        await openList(list);
        const opener = screen.getByRole('button', { name: '서버 추가' });
        opener.focus();
        fireEvent.click(opener);
        await act(async () => vi.advanceTimersByTimeAsync(4000));
        const dialog = screen.getByRole('dialog', { name: '서버 추가' });
        fireEvent.keyDown(dialog, { key: 'Escape' });
        await act(async () => vi.advanceTimersByTimeAsync(100));
        expect(document.activeElement).toBe(screen.getByRole('button', { name: '서버 추가' }));
        expect(list).toHaveBeenCalledTimes(2);
    });

    it('자동 갱신이 진행 중이면 다시 시도해도 같은 응답을 기다리고 추가 요청을 예약하지 않는다', async () => {
        const auto = pending();
        const list = vi.fn().mockResolvedValueOnce(failed).mockReturnValueOnce(auto.promise);
        await openList(list);
        await act(async () => vi.advanceTimersByTimeAsync(4000));
        const retry = screen.getByRole('button', { name: '다시 시도' });
        fireEvent.click(retry);
        await act(async () => auto.resolve(listed));
        expect(screen.getByText('Alpha')).toBeTruthy();
        expect(list).toHaveBeenCalledTimes(2);
    });

    it('자동 갱신 중 다시 시도한 뒤 변경 신호 이전 응답은 버린다', async () => {
        const old = pending();
        const fresh = pending();
        const list = vi
            .fn()
            .mockResolvedValueOnce(failed)
            .mockReturnValueOnce(old.promise)
            .mockReturnValueOnce(fresh.promise);
        const resync = await openList(list);
        await act(async () => vi.advanceTimersByTimeAsync(4000));
        fireEvent.click(screen.getByRole('button', { name: '다시 시도' }));
        expect(list).toHaveBeenCalledTimes(2);
        act(() => resync());
        await act(async () => old.resolve({ servers: [] }));
        expect(list).toHaveBeenCalledTimes(3);
        expect(screen.queryByText('아직 서버가 없어요')).toBeNull();
        await act(async () => fresh.resolve(listed));
        expect(screen.getByText('Alpha')).toBeTruthy();
        expect(list).toHaveBeenCalledTimes(3);
    });

    it('PC 변경 전 다시 시도한 응답과 오류는 새 PC에 반영하지 않는다', async () => {
        const old = pending();
        const list = vi.fn().mockResolvedValueOnce(failed).mockReturnValueOnce(old.promise).mockResolvedValue(listed);
        await openList(list);
        fireEvent.click(screen.getByRole('button', { name: '다시 시도' }));
        await act(async () => useApp.setState({ session: { ...useApp.getState().session, hostId: 'second' } }));
        await act(async () => old.resolve(failed));
        expect(screen.getByText('Alpha')).toBeTruthy();
        expect(screen.queryByRole('button', { name: '다시 시도' })).toBeNull();
    });
});
