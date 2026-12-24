import { useEffect, useRef, useState } from 'react';
import { startPoll } from '@gui/utils/poll';
import type { ApiBody, Server, WebApi } from '../types';

/** 설치 진행 화면 상태 */
export type ProvisionView =
    | { state: 'running'; percent: number; message: string }
    | { state: 'failed'; error: string; pcNeeded: boolean }
    | { state: 'done' };

export function provisionView(p: ApiBody | null | undefined): ProvisionView | null {
    if (!p?.active) return null;
    if (!p.done) return { state: 'running', percent: p.percent ?? 0, message: p.message ?? '' };
    if (p.success === false || p.error) return { state: 'failed', error: p.error ?? '', pcNeeded: !!p.action_required };
    return { state: 'done' };
}

/** 설치 중인 서버의 진행을 2초마다 읽는다. 성공으로 끝나면 알아서 치운다 */
export function useProvision(api: WebApi, server: Pick<Server, 'provisioning' | 'id'>) {
    const [view, setView] = useState<ProvisionView | null>(null);
    const id = server.provisioning ? server.id : null;
    const revision = useRef(0);
    useEffect(() => {
        setView(null);
        if (!id) return;
        const load = async () => {
            const sent = revision.current;
            const v = provisionView(await api.instanceProvisionProgress(id));
            if (sent !== revision.current) return;
            setView(v);
            if (v?.state === 'done') await api.instanceDismissProvision(id);
        };
        const stop = startPoll(load, 2000);
        return () => {
            revision.current++;
            stop();
        };
    }, [api, id]);
    const dismiss = async () => {
        if (!id) return;
        const sent = revision.current;
        const result = await api.instanceDismissProvision(id);
        if (result?.success && sent === revision.current) {
            revision.current++;
            setView((current) => (current === view ? null : current));
        }
    };
    return { view, dismiss };
}
