import { act, cleanup, renderHook } from '@testing-library/react';
import i18n from 'i18next';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useLiveData } from '../App';
import { initI18n } from '../i18n';
import { useApp, useData } from '../store';
import type { PcEvent } from '../types';
import { mockApi } from './mocks';

function pending() {
    let resolve!: (value: object) => void;
    const promise = new Promise<object>((done) => {
        resolve = done;
    });
    return { promise, resolve };
}

function pc() {
    let emit: (event: PcEvent) => void = () => {};
    const serverList = vi.fn().mockResolvedValue({ servers: [{ id: 'new' }] });
    const moduleList = vi.fn().mockResolvedValue({ modules: [{ name: 'game' }] });
    const moduleGetLocales = vi.fn().mockResolvedValue({});
    const api = mockApi({
        serverList,
        moduleList,
        moduleGetLocales,
        onDaemonEvent: (cb: typeof emit) => {
            emit = cb;
            return () => {
                emit = () => {};
            };
        },
    });
    return { api, serverList, moduleList, moduleGetLocales, event: (type: string) => emit({ type, data: {} }) };
}

function hide(hidden: boolean) {
    Object.defineProperty(document, 'hidden', { value: hidden, configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
}

describe('웹 PC 상태 갱신', () => {
    beforeEach(() => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        useApp.setState({ session: { ...useApp.getState().session, hostId: 'first', phase: 'ready' } });
        useData.setState(useData.getInitialState());
    });
    afterEach(() => {
        cleanup();
        Reflect.deleteProperty(document, 'hidden');
        useApp.setState(useApp.getInitialState());
        vi.useRealTimers();
    });

    it('숨긴 동안 이벤트와 정기 조회를 보류하고 복귀하면 목록을 한 번씩만 받는다', async () => {
        const { api, event, serverList, moduleList } = pc();
        hide(true);
        renderHook(() => useLiveData(api, true));
        await act(async () => {
            event('instance.started');
            event('module.installed');
            event('resync');
            await vi.advanceTimersByTimeAsync(8000);
        });
        expect(serverList).not.toHaveBeenCalled();
        expect(moduleList).not.toHaveBeenCalled();
        await act(async () => hide(false));
        expect(serverList).toHaveBeenCalledTimes(1);
        expect(moduleList).toHaveBeenCalledTimes(1);

        await act(async () => {
            hide(true);
            event('action.run');
            event('module.installed');
        });
        expect(serverList).toHaveBeenCalledTimes(1);
        expect(moduleList).toHaveBeenCalledTimes(1);
        await act(async () => hide(false));
        expect(serverList).toHaveBeenCalledTimes(2);
        expect(moduleList).toHaveBeenCalledTimes(2);
    });

    it('채팅이 목록 응답보다 자주 와도 서버가 보이고 조회 주기를 지킨다', async () => {
        const { api, event, serverList } = pc();
        serverList.mockImplementation(
            () =>
                new Promise((resolve) => {
                    setTimeout(() => resolve({ servers: [{ id: 'new' }] }), 600);
                }),
        );
        renderHook(() => useLiveData(api, true));
        await act(async () => {
            for (let i = 0; i < 10; i++) {
                await vi.advanceTimersByTimeAsync(300);
                event('instance.chat');
            }
        });
        expect(useData.getState().servers).toEqual([{ id: 'new' }]);
        expect(serverList).toHaveBeenCalledTimes(1);
        await act(async () => event('instance.started'));
        expect(serverList).toHaveBeenCalledTimes(2);
    });

    it('접속자가 연달아 바뀌어도 목록을 먼저 보여 주고 인원은 한 번만 다시 읽는다', async () => {
        const { api, event, serverList } = pc();
        const first = pending();
        const next = pending();
        serverList.mockReturnValueOnce(first.promise).mockReturnValueOnce(next.promise);
        renderHook(() => useLiveData(api, true));
        await act(async () => {
            for (let i = 0; i < 20; i++) event('instance.player');
        });
        expect(serverList).toHaveBeenCalledTimes(1);
        await act(async () => first.resolve({ servers: [{ id: 'live', players: { online: 1, max: 40 } }] }));
        expect(useData.getState().servers).toEqual([{ id: 'live', players: { online: 1, max: 40 } }]);
        await act(async () => next.resolve({ servers: [{ id: 'live', players: { online: 21, max: 40 } }] }));
        expect(useData.getState().servers).toEqual([{ id: 'live', players: { online: 21, max: 40 } }]);
        await act(async () => event('instance.player'));
        expect(serverList).toHaveBeenCalledTimes(2);
        await act(async () => event('instance.stopped'));
        expect(serverList).toHaveBeenCalledTimes(3);
    });

    it('요청 중 변경 신호가 몰리면 늦은 응답을 버리고 겹치지 않게 한 번 더 읽는다', async () => {
        const { api, event, serverList, moduleList } = pc();
        const old = pending();
        const fresh = pending();
        serverList.mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise);
        moduleList.mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise);
        renderHook(() => useLiveData(api, true));
        await act(async () => {
            for (let i = 0; i < 20; i++) event('resync');
        });
        expect(serverList).toHaveBeenCalledTimes(1);
        expect(moduleList).toHaveBeenCalledTimes(1);
        await act(async () => old.resolve({ servers: [{ id: 'old' }], modules: [{ name: 'old' }] }));
        expect(useData.getState()).toMatchObject({ servers: [], modules: [] });
        expect(serverList).toHaveBeenCalledTimes(2);
        expect(moduleList).toHaveBeenCalledTimes(2);
        await act(async () => fresh.resolve({ servers: [{ id: 'current' }], modules: [{ name: 'current' }] }));
        expect(useData.getState()).toMatchObject({ servers: [{ id: 'current' }], modules: [{ name: 'current' }] });
    });

    it('창을 다시 연 뒤 도착한 이전 응답은 표시하지 않는다', async () => {
        const { api, serverList } = pc();
        const old = pending();
        serverList.mockReturnValueOnce(old.promise).mockReturnValueOnce(pending().promise);
        renderHook(() => useLiveData(api, true));
        await act(async () => {
            hide(true);
            hide(false);
            old.resolve({ servers: [{ id: 'old' }] });
        });
        expect(serverList).toHaveBeenCalledTimes(2);
        expect(useData.getState().servers).toEqual([]);
    });

    it('같은 연결에서 PC를 바꾸면 이전 요청을 기다리지 않고 늦은 목록과 번역을 무시한다', async () => {
        const { api, serverList, moduleList, moduleGetLocales } = pc();
        const old = pending();
        serverList.mockReturnValueOnce(old.promise);
        moduleList.mockReturnValueOnce(old.promise);
        renderHook(() => useLiveData(api, true));
        await act(async () => useApp.setState({ session: { ...useApp.getState().session, hostId: 'second' } }));
        expect(useData.getState()).toMatchObject({ servers: [{ id: 'new' }], modules: [{ name: 'game' }] });
        await act(async () => old.resolve({ servers: [{ id: 'old' }], modules: [{ name: 'old' }] }));
        expect(useData.getState()).toMatchObject({ servers: [{ id: 'new' }], modules: [{ name: 'game' }] });
        expect(moduleGetLocales).not.toHaveBeenCalledWith('old');
    });

    it('이전 PC에서 늦게 도착한 번역이 새 PC의 모듈 이름을 덮지 않는다', async () => {
        await initI18n('en');
        const { api, event, serverList, moduleList, moduleGetLocales } = pc();
        const old = pending();
        moduleList
            .mockResolvedValueOnce({ modules: [{ name: 'switched', version: '1' }] })
            .mockResolvedValue({ modules: [{ name: 'switched', version: '2' }] });
        moduleGetLocales.mockReturnValueOnce(old.promise).mockResolvedValue({ en: { name: 'New' } });
        renderHook(() => useLiveData(api, true));
        await act(async () => {});
        await act(async () => {
            useApp.setState({ session: { ...useApp.getState().session, hostId: 'second' } });
            event('resync');
        });
        expect(serverList).toHaveBeenCalledTimes(2);
        await act(async () => old.resolve({ en: { name: 'Old' } }));
        expect(i18n.t('mod_switched:name')).toBe('New');
    });
});
