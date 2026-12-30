import type { TFunction } from 'i18next';
import { useEffect } from 'react';
import { create } from 'zustand';
import type { Server } from '../stores/useServerStore';
import type { ApiBody } from '../types/daemon';
import { eventsLive, subscribeDaemonEvents } from '../utils/daemonEvents';
import { codedErrorText, safeShowToast } from '../utils/helpers';
import { startPoll } from '../utils/poll';

const PROVISION_POLL_MS = 1200;
/** 데몬의 `provision.progress` 이벤트를 받는 동안 놓친 것을 메우는 간격 */
const PROVISION_SLOW_POLL_MS = 10_000;

/**
 * 인스턴스별 "관리" 상태 — 게임 서버 업데이트 정보, 설치(프로비저닝) 진행률, 설치 완성 카드(cooked).
 * 서버 페이지가 서버마다 확인 작업을 돌리고(`InstanceMaintenance`), 목록 줄과 상세 화면은 같은 값을 읽기만 한다.
 */
interface Maintenance {
    provisionProgress: ApiBody | null;
    cooked: boolean;
    updateInfo: ApiBody | null;
    /** 마지막 업데이트 확인이 실패한 이유 (`reason: check_failed`). 성공하면 null */
    updateCheckError: string | null;
    updatingServer: boolean;
}

interface MaintenanceState {
    byId: Record<string, Partial<Maintenance>>;
    patch: (id: string, partial: Partial<Maintenance>) => void;
}

type SetServers = (updater: (prev: Server[]) => Server[]) => void;

export const useMaintenanceStore = create<MaintenanceState>()((set) => ({
    byId: {},
    patch: (id, partial) => set((state) => ({ byId: { ...state.byId, [id]: { ...state.byId[id], ...partial } } })),
}));

const EMPTY: Maintenance = {
    provisionProgress: null,
    cooked: false,
    updateInfo: null,
    updateCheckError: null,
    updatingServer: false,
};

/** 읽기 전용: 한 인스턴스의 관리 상태 */
export function useMaintenanceOf(id: string) {
    return useMaintenanceStore((s) => s.byId[id]) || EMPTY;
}

/** 확인 작업 실행: 서버마다 정확히 한 곳(`InstanceMaintenance`)에서 호출한다 */
export function useInstanceMaintenance(server: Server) {
    const patch = useMaintenanceStore((s) => s.patch);

    // 진행 중에만 숨긴다. 백업·업데이트가 실패하면 데몬은 같은 확인 결과를 다시 보낸다.
    const check = server.provisioning ? null : (server.update_check ?? null);
    const checkKey = JSON.stringify(check);
    // biome-ignore lint/correctness/useExhaustiveDependencies: 결과가 바뀔 때만 (목록을 받을 때마다 새 객체다)
    useEffect(() => {
        patch(server.id, updateStateOf(check));
    }, [server.id, checkKey, patch]);

    // 프로비저닝 진행률 폴링 — server.provisioning이 true인 동안
    useEffect(() => {
        if (!server.provisioning) {
            patch(server.id, { provisionProgress: null });
            return;
        }
        // 새 설치·업데이트가 시작됐다: 예전 완성 카드는 지운다 (이번에 실패하면 다시 보이지 않게)
        patch(server.id, { cooked: false });
        let cancelled = false;
        let finished = false;
        let revision = 0;
        let stopPoll: ReturnType<typeof startPoll> | null = null;
        const interval = () => (eventsLive() ? PROVISION_SLOW_POLL_MS : PROVISION_POLL_MS);
        const apply = (result: ApiBody | null | undefined) => {
            if (cancelled || !result?.active || (finished && result.done)) return;
            // 이전 완료 표시가 사라지기 전에 다음 작업의 첫 단계가 올 수 있다.
            finished = !!result.done;
            patch(server.id, { provisionProgress: result, cooked: finished && !result.error });
            if (finished) {
                stopPoll?.();
                stopPoll = null;
            } else if (!stopPoll) {
                stopPoll = startPoll(poll, interval, { immediate: false });
            }
        };
        const poll = async () => {
            const sent = revision;
            const result = await window.api.instanceProvisionProgress(server.id);
            if (sent === revision) apply(result);
        };
        // 데몬이 단계마다 진행률을 알린다: 이벤트를 받으면 가끔만 묻는다 (놓친 것 메우기)
        const offEvents = subscribeDaemonEvents((ev) => {
            if (ev.type === 'provision.progress' && ev.data?.instance === server.name) {
                revision++;
                const { instance: _instance, ...progress } = ev.data;
                apply({ ...progress, active: true });
            }
        });
        stopPoll = startPoll(poll, interval);
        return () => {
            cancelled = true;
            offEvents();
            stopPoll?.();
        };
    }, [server.id, server.provisioning, server.name, patch]);
}

/** 서버 하나의 확인 작업. 줄이 화면에 없어도(좁은 창의 상세·검색·접힌 브랜치) 돌게 서버 페이지가 서버마다 둔다 */
export function InstanceMaintenance({ server }: { server: Server }) {
    useInstanceMaintenance(server);
    return null;
}

/** 데몬의 확인 결과 → 줄에 보일 값. 실패는 경고로, 새 빌드가 있으면 업데이트 버튼으로 */
function updateStateOf(check: ApiBody | null): Pick<Maintenance, 'updateInfo' | 'updateCheckError'> {
    if (check?.reason === 'check_failed') return { updateInfo: null, updateCheckError: String(check.error || '') };
    return { updateInfo: check?.update_available ? check : null, updateCheckError: null };
}

/** 상세와 알림함이 같은 서버의 요청을 공유한다. 게임 안 예고를 예약한 동안에는 서버가 계속 돈다. */
export async function applyInstanceUpdate(
    { id, name, provisioning }: Pick<Server, 'id' | 'name' | 'provisioning'>,
    setServers: SetServers,
    t: TFunction,
) {
    const { byId, patch } = useMaintenanceStore.getState();
    if (provisioning || byId[id]?.updatingServer) return false;
    patch(id, { updatingServer: true });
    try {
        const result = await window.api.instanceApplyUpdate(id);
        if (!result?.success) {
            safeShowToast(
                t('events.server_update_apply_failed', { name, error: codedErrorText(t, result) }).trim(),
                'error',
                5000,
            );
            return false;
        }
        if (result.scheduled && result.warn_minutes > 0) {
            safeShowToast(t('events.server_update_scheduled', { name, minutes: result.warn_minutes }), 'info', 5000);
        } else {
            safeShowToast(t('events.server_update_started', { name }), 'info', 5000);
        }
        if (!result.scheduled) setServers((prev) => prev.map((s) => (s.id === id ? { ...s, provisioning: true } : s)));
        return true;
    } finally {
        patch(id, { updatingServer: false });
    }
}

/** 설치 완성 카드 닫기 */
export function closeCookedCard(server: Server) {
    useMaintenanceStore.getState().patch(server.id, { cooked: false });
}

/** 설치 진행 표시 닫기. 설치 실패로 롤백됐으면 목록에서도 뺀다 */
export async function dismissInstanceProvision(server: Server, setServers: SetServers) {
    const { byId, patch } = useMaintenanceStore.getState();
    const shown = byId[server.id]?.provisionProgress;
    try {
        const result = await window.api.instanceDismissProvision(server.id);
        // 닫는 동안 시작된 다음 작업의 진행 표시는 그대로 둔다.
        if (!result?.success || useMaintenanceStore.getState().byId[server.id]?.provisionProgress !== shown) return;
        patch(server.id, { provisionProgress: null });
        if (result.rolled_back) {
            setServers((prev) => prev.filter((s) => s.id !== server.id));
        } else if (shown?.done) {
            setServers((prev) => prev.map((s) => (s.id === server.id ? { ...s, provisioning: false } : s)));
        }
    } catch {
        /* 무시 */
    }
}
