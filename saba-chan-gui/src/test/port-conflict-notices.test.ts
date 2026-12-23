/**
 * 포트 충돌 강제 정지 알림은 데몬이 읽어도 지우지 않고 id를 붙여 둔다.
 * GUI는 본 마지막 id를 `notices_after`로 실어 그 뒤 알림만 받고, 같은 알림을 두 번 띄우지 않는다.
 */
import { describe, expect, it, vi } from 'vitest';
import { createApi } from '../api/createApi';
import { required } from './assertions';

const stop = (id: number, port: number) => ({
    id,
    stopped_name: 'b',
    stopped_id: 'b-id',
    existing_name: 'a',
    existing_id: 'a-id',
    port,
    timestamp_ms: 1,
});

describe('포트 충돌 강제 정지 알림', () => {
    it('본 마지막 id 뒤의 알림만 받아 한 번씩 알린다', async () => {
        const replies = [
            { servers: [], port_conflict_stops: [stop(1760000000000001, 25565), stop(1760000000000002, 25566)] },
            { servers: [], port_conflict_stops: [] },
        ];
        const invoke = vi.fn(async (cmd: string, _args?: Record<string, unknown>) =>
            cmd === 'daemon_request' ? { status: 200, data: replies.shift() } : undefined,
        );
        const { api } = createApi({ invoke, hub: { dispatch: vi.fn() } as never });

        await api.serverList({ notices: true });
        await api.serverList({ notices: true });

        const paths = invoke.mock.calls.filter(([cmd]) => cmd === 'daemon_request').map(([, a]) => required(a).path);
        expect(paths).toEqual(['/api/servers?notices_after=0', '/api/servers?notices_after=1760000000000002']);
        expect(invoke.mock.calls.filter(([cmd]) => cmd === 'notify')).toHaveLength(2);
    });

    it('겹친 조회가 같은 알림을 받아도 한 번만 알리고 늦은 응답에서는 뺀다', async () => {
        const evt = stop(1760000000000003, 25565);
        const pending: ((v: unknown) => void)[] = [];
        const invoke = vi.fn((cmd: string) =>
            cmd === 'daemon_request' ? new Promise((resolve) => pending.push(resolve)) : Promise.resolve(),
        );
        const { api } = createApi({ invoke, hub: { dispatch: vi.fn() } as never });
        const first = api.serverList({ notices: true });
        const second = api.serverList({ notices: true });
        await vi.waitFor(() => expect(pending).toHaveLength(2));
        pending[0]({ status: 200, data: { servers: [], port_conflict_stops: [evt] } });
        pending[1]({ status: 200, data: { servers: [], port_conflict_stops: [evt] } });
        const [a, b] = await Promise.all([first, second]);
        expect(a.port_conflict_stops).toHaveLength(1);
        expect(b.port_conflict_stops).toHaveLength(0);
        expect(invoke.mock.calls.filter(([cmd]) => cmd === 'notify')).toHaveLength(1);
    });

    it('목록만 다시 읽는 조회는 알림을 받아 가지 않는다 (메인 창의 목록 조회가 알린다)', async () => {
        const evt = stop(1760000000000004, 25565);
        const invoke = vi.fn(async (cmd: string, _args?: Record<string, unknown>) =>
            cmd === 'daemon_request' ? { status: 200, data: { servers: [], port_conflict_stops: [evt] } } : undefined,
        );
        const { api } = createApi({ invoke, hub: { dispatch: vi.fn() } as never });

        const plain = await api.serverList();
        expect(plain.port_conflict_stops ?? []).toHaveLength(0);
        expect(invoke.mock.calls.filter(([cmd]) => cmd === 'notify')).toHaveLength(0);

        const owned = await api.serverList({ notices: true });
        expect(owned.port_conflict_stops).toHaveLength(1);
        expect(invoke.mock.calls.filter(([cmd]) => cmd === 'notify')).toHaveLength(1);
    });

    it('메인 창이 아닌 창(콘솔 팝아웃)은 알림을 받아 가지도 띄우지도 않는다', async () => {
        const invoke = vi.fn(async (cmd: string, _args?: Record<string, unknown>) =>
            cmd === 'daemon_request'
                ? { status: 200, data: { servers: [], port_conflict_stops: [stop(1760000000000005, 25565)] } }
                : undefined,
        );
        const { api } = createApi({ invoke, hub: { dispatch: vi.fn() } as never, mainWindow: false });

        const data = await api.serverList({ notices: true });
        expect(data.port_conflict_stops ?? []).toHaveLength(0);
        expect(invoke.mock.calls.filter(([cmd]) => cmd === 'notify')).toHaveLength(0);
    });
});
