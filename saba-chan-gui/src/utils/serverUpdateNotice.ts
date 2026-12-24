import type { TFunction } from 'i18next';
import { applyInstanceUpdate } from '../hooks/useInstanceMaintenance';
import { useServerStore } from '../stores/useServerStore';
import type { Notice } from '../types/global';
import { removeNotice } from './noticeInbox';

/** 업데이트 알림을 눌렀다: 업데이트를 시키고, 시작(또는 예약)됐을 때만 알림을 지운다 (거절되면 다시 시도할 수 있게 남긴다) */
export async function applyServerUpdateFromNotice(notice: Notice, t: TFunction) {
    const { instanceId: id, name } = (notice.data || {}) as { instanceId?: string; name?: string };
    if (!id) return;
    const { servers, setServers } = useServerStore.getState();
    const server = servers.find((s) => s.id === id) ?? { id, name: name || id, provisioning: false };
    if (await applyInstanceUpdate(server, setServers, t)) removeNotice(notice.id);
}
