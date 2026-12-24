/**
 * 얇은 클라이언트 점검 2번: 목록 줄이 나타날 때마다(탭을 옮겨 올 때마다) 서버별 업데이트 확인을
 * 데몬에 시키던 것을 없앴다. 데몬이 주기적으로 확인하고 목록의 `update_check`에 결과를 싣는다.
 */
import { act, renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
    applyInstanceUpdate,
    dismissInstanceProvision,
    useInstanceMaintenance,
    useMaintenanceStore,
} from '../hooks/useInstanceMaintenance';
import i18n from '../i18n';
import { type Server, useServerStore } from '../stores/useServerStore';
import { applyServerUpdateFromNotice } from '../utils/serverUpdateNotice';

const t = i18n.getFixedT('en', 'gui');
const { setServers } = useServerStore.getState();
const check = { update_available: true, local_buildid: '1', remote_buildid: '2', checked_at: 10 };

const steam = (extra: Partial<Server>) =>
    ({
        id: 's1',
        name: 'pal',
        module: 'palworld',
        status: 'stopped',
        extension_data: { install_method_steamcmd: true },
        ...extra,
    }) as Server;

beforeEach(() => {
    useMaintenanceStore.setState({ byId: {} });
    useServerStore.setState({ servers: [] });
    window.api = {
        instanceCheckUpdate: vi.fn().mockResolvedValue({ update_available: false }),
        instanceApplyUpdate: vi.fn().mockResolvedValue({ success: true, provisioning: true }),
    } as unknown as typeof window.api;
});

describe('게임 서버 업데이트 확인', () => {
    it('알림함에서 요청한 서버를 상세에서 다시 눌러도 수락 대기와 진행 중에는 중복 요청하지 않는다', async () => {
        const server = steam({ provisioning: false });
        setServers([server]);
        window.api.noticeRemove = vi.fn().mockResolvedValue({ success: true }) as never;
        const notice = { id: 7, data: { instanceId: server.id, name: server.name } } as never;

        const fromNotice = applyServerUpdateFromNotice(notice, t);
        await Promise.all([fromNotice, applyInstanceUpdate(server, setServers, t)]);
        expect(window.api.instanceApplyUpdate).toHaveBeenCalledTimes(1);
        expect(window.api.noticeRemove).toHaveBeenCalledWith(7);
        await applyInstanceUpdate(useServerStore.getState().servers[0], setServers, t);
        expect(window.api.instanceApplyUpdate).toHaveBeenCalledTimes(1);
    });

    it('백업 실패 뒤 같은 확인 결과가 돌아오면 다시 업데이트할 수 있다', async () => {
        const server = steam({ provisioning: false, update_check: check });
        setServers([server]);
        window.api.instanceProvisionProgress = vi
            .fn()
            .mockResolvedValueOnce({ active: true, done: true, error: 'backup failed' })
            .mockResolvedValueOnce({ active: true, done: true }) as never;
        renderHook(() => useInstanceMaintenance(useServerStore((s) => s.servers[0])));

        await act(() => applyInstanceUpdate(server, setServers, t));
        expect(useMaintenanceStore.getState().byId.s1.updateInfo).toBeNull();
        act(() => setServers([{ ...server, update_check: { ...check } }]));
        expect(useMaintenanceStore.getState().byId.s1).toMatchObject({ updateInfo: check, updatingServer: false });

        await act(() => applyInstanceUpdate(server, setServers, t));
        expect(window.api.instanceApplyUpdate).toHaveBeenCalledTimes(2);
        act(() => setServers([{ ...server, update_check: null }]));
        expect(useMaintenanceStore.getState().byId.s1.updateInfo).toBeNull();
        expect(window.api.instanceCheckUpdate).not.toHaveBeenCalled();
    });

    it('업데이트 실패 카드를 닫으면 데몬이 닫기를 확인한 뒤에만 안내를 다시 표시한다', async () => {
        const server = steam({ provisioning: true, update_check: check });
        setServers([server]);
        window.api.instanceProvisionProgress = vi
            .fn()
            .mockResolvedValue({ active: true, done: true, error: 'apply failed' }) as never;
        window.api.instanceDismissProvision = vi
            .fn()
            .mockResolvedValueOnce({ success: false })
            .mockResolvedValueOnce({ success: true, rolled_back: false }) as never;
        renderHook(() => useInstanceMaintenance(useServerStore((s) => s.servers[0])));
        await act(async () => {});

        await act(() => dismissInstanceProvision(server, setServers));
        expect(window.api.instanceDismissProvision).toHaveBeenCalledWith(server.id);
        expect(useMaintenanceStore.getState().byId.s1).toMatchObject({
            updateInfo: null,
            provisionProgress: { error: 'apply failed' },
        });
        await act(() => dismissInstanceProvision(server, setServers));
        expect(useMaintenanceStore.getState().byId.s1).toMatchObject({ updateInfo: check, provisionProgress: null });
    });

    it('데몬이 확인한 결과가 목록에 있으면 직접 확인을 시키지 않는다', () => {
        renderHook(() => useInstanceMaintenance(steam({ update_check: check })));
        expect(window.api.instanceCheckUpdate).not.toHaveBeenCalled();
        expect(useMaintenanceStore.getState().byId.s1?.updateInfo).toMatchObject({ remote_buildid: '2' });
    });

    it('데몬의 확인 실패는 줄의 경고로, 아직 확인 전이면 아무것도 보이지 않는다', () => {
        const { rerender } = renderHook(({ s }) => useInstanceMaintenance(s), {
            initialProps: {
                s: steam({ update_check: { update_available: false, reason: 'check_failed', error: 'timed out' } }),
            },
        });
        expect(useMaintenanceStore.getState().byId.s1).toMatchObject({
            updateInfo: null,
            updateCheckError: 'timed out',
        });
        rerender({ s: steam({ update_check: null }) });
        expect(useMaintenanceStore.getState().byId.s1).toMatchObject({ updateInfo: null, updateCheckError: null });
        expect(window.api.instanceCheckUpdate).not.toHaveBeenCalled();
    });
});
