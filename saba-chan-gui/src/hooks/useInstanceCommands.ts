import { useEffect, useState } from 'react';
import type { SabaApi } from '../api/createApi';
import type { ApiBody, ServerInfo } from '../types/daemon';
import type { CommandField } from '../utils/commandRisk';

export interface CommandComponent {
    name: string;
    enabled?: boolean;
    status?: string;
}

interface Catalog {
    commands: CommandField[];
    console?: boolean;
    components?: CommandComponent[];
}

type Identity = Partial<Pick<ServerInfo, 'id' | 'status' | 'pid' | 'revision' | 'server_version'>>;

/** 데몬이 계산한 값과 동적 명령을 우선한다. 구버전의 누락된 표시 정보만 모듈에서 가져온다. */
export function mergeCommands(catalog: CommandField[] | null, own: CommandField[]) {
    if (!catalog) return own;
    const byName = new Map(own.map((c) => [c.name, c]));
    return catalog.map((c) => (c.source === 'extension' || c.group ? c : { ...byName.get(c.name), ...c }));
}

/** GUI와 웹이 공유하는 카탈로그. 서버나 설정·버전이 바뀌면 이전 응답을 사용하지 않는다. */
export function useCommandCatalog(
    api: Pick<SabaApi, 'instanceCommands'>,
    server: Identity | null | undefined,
    own: CommandField[],
) {
    const id = server?.id;
    const key = JSON.stringify([id, server?.status, server?.pid, server?.revision, server?.server_version]);
    const [stored, setStored] = useState<{ key: string; data?: Catalog }>();
    const [refresh, setRefresh] = useState<{ key: string; seq: number }>();
    const [refreshing, setRefreshing] = useState(false);
    useEffect(() => {
        if (!id || !api?.instanceCommands) return;
        let alive = true;
        setRefreshing(true);
        void (async () => {
            try {
                const result = await (refresh?.key === key ? api.instanceCommands(id, true) : api.instanceCommands(id));
                if (alive && Array.isArray(result?.commands)) setStored({ key, data: result as Catalog });
            } catch {
                // 이전 데몬은 이 목록이 없다. 이미 확인한 목록이 있으면 그대로 쓴다.
            } finally {
                if (alive) setRefreshing(false);
            }
        })();
        return () => {
            alive = false;
        };
    }, [api, id, key, refresh]);
    const data = stored?.key === key ? stored.data : undefined;
    return {
        commands: mergeCommands(data?.commands ?? null, own),
        hasCatalog: !!data,
        console: data?.console,
        components: Array.isArray(data?.components) ? data.components : [],
        refreshing,
        refresh: () => setRefresh((prev) => ({ key, seq: (prev?.seq ?? 0) + 1 })),
    };
}

export function useInstanceCommands(server: Identity | null | undefined, moduleCommands: ApiBody[]) {
    return useCommandCatalog(window.api, server, moduleCommands as CommandField[]).commands;
}
