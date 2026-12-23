import type { SabaApi } from '../api/createApi';
import type { DaemonLogEntry } from '../components/DaemonLogLine';
import type { ApiBody } from '../types/daemon';
import { connectStream, startPoll, STREAM_RETRY_MS } from './poll';

interface ConsoleReader {
    interval: number;
    read: (resumed: boolean) => Promise<ApiBody | null | undefined>;
    /** 이전 세대의 번호로 조회했으면 false를 돌려주고 처음부터 다시 읽는다. */
    apply: (body: ApiBody, fromStream: boolean) => boolean;
    open: (update: (body: ApiBody) => void, end: () => void) => unknown;
    onError?: (message?: string) => void;
}

/** 첫 조회 뒤 스트림으로 이어 받는다. 스트림이 끝날 때까지 다음 조회 타이머를 잡지 않는다. */
export function watchConsole({ interval, read, apply, open, onError }: ConsoleReader) {
    let generation = 0;
    let resumed = false;
    let retryAt = 0;
    let disconnect: (() => void) | undefined;
    const cancel = () => {
        generation++;
        disconnect?.();
        disconnect = undefined;
    };
    const onHidden = () => {
        if (document.hidden) {
            resumed = true;
            cancel();
        }
    };
    document.addEventListener('visibilitychange', onHidden);
    const stop = startPoll(async () => {
        const id = ++generation;
        const current = () => id === generation && !document.hidden;
        try {
            for (let attempt = 0; attempt < 2; attempt++) {
                const body = await read(resumed);
                if (!current()) return;
                if (!Array.isArray(body?.lines)) {
                    resumed = true;
                    return onError?.(body?.error);
                }
                if (apply(body, false)) {
                    resumed = false;
                    break;
                }
                if (attempt === 1) return;
            }
        } catch (err) {
            if (current()) {
                resumed = true;
                onError?.(err instanceof Error ? err.message : String(err));
            }
            return;
        }
        if (Date.now() < retryAt) return;

        let finish!: () => void;
        const ended = new Promise<void>((resolve) => { finish = resolve; });
        let received = false;
        const close = await connectStream(() => open(
            (body) => {
                if (!current() || !Array.isArray(body?.lines)) return;
                received = true;
                apply(body, true);
            },
            () => {
                if (!current()) return;
                generation++;
                // 스트림을 지원하지 않는 데몬은 첫 조각 없이 거절한다. 이때는 다음 조회도 이어 읽는다.
                if (received) resumed = true;
                retryAt = Date.now() + STREAM_RETRY_MS;
                finish();
            },
        ));
        if (!current()) return close?.();
        if (!close) {
            retryAt = Date.now() + STREAM_RETRY_MS;
            return;
        }
        disconnect = () => {
            finish();
            close();
        };
        await ended;
        disconnect = undefined;
    }, interval);
    return () => {
        stop();
        document.removeEventListener('visibilitychange', onHidden);
        cancel();
    };
}

/** 앱과 웹의 데몬 로그는 본체가 재시작되면 이전 번호를 버리고 새 세대만 표시한다. */
export function watchDaemonLog(
    api: Pick<SabaApi, 'daemonConsole' | 'daemonConsoleStream'>,
    interval: number,
    add: (lines: DaemonLogEntry[], replace: boolean) => void,
    wait?: number,
    onError?: ConsoleReader['onError'],
) {
    let next: number | undefined;
    let epoch: number | undefined;
    return watchConsole({
        interval,
        onError,
        read: (resumed) => api.daemonConsole(next === undefined ? {} : { since: next, wait: resumed ? undefined : wait }),
        open: (update, end) => api.daemonConsoleStream({ since: next, epoch }, update, end),
        apply: (body, fromStream) => {
            const changed = typeof body.epoch === 'number' && epoch !== undefined && body.epoch !== epoch;
            if (typeof body.epoch === 'number') epoch = body.epoch;
            if (changed && !fromStream && next !== undefined) {
                next = undefined;
                add([], true);
                return false;
            }
            const replace = changed || body.reset === true;
            const lines: DaemonLogEntry[] = body.lines;
            if (replace) next = undefined;
            if (lines.length) next = lines[lines.length - 1].id + 1;
            add(lines, replace);
            return true;
        },
    });
}
