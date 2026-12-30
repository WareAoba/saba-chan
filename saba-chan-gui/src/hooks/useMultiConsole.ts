import type React from 'react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { type ConsoleLine, type Consoles, useConsoleStore } from '../stores/useConsoleStore';
import { useServerStore } from '../stores/useServerStore';
import { useSettingsStore } from '../stores/useSettingsStore';
import type { ApiBody } from '../types/daemon';
import { failed } from '../utils/apiResult';
import { commandReplyLines, commandResult, isNoCommandPath } from '../utils/commandReply';
import { consoleStep, type FeedRules, feedCursor, newConsoleFeed, notePid } from '../utils/consoleFeed';
import { safeShowToast } from '../utils/helpers';
import { connectStream, STREAM_RETRY_MS } from '../utils/poll';

/** @constant 서버 Running이고 콘솔이 화면에 보일 때 polling 간격 (ms) */
const POLL_ACTIVE_MS = 500;
/** @constant 서버 비활성이거나 콘솔이 화면에 없을 때 polling 간격 (ms) */
const POLL_IDLE_MS = 5000;
// 새 줄이 없으면 데몬이 이만큼(초) 붙잡는다. 붙잡는 데몬(답에 waits: true)에는 답을 받고 POLL_ACTIVE_MS 뒤 다시 묻는다
// 원격 데몬 중계(remote_daemon peer)가 다시 쓴 연결의 답을 10초까지만 기다리므로 그보다 짧게 둔다
const CONSOLE_WAIT_S = 8;
/** PIP로 띄울 때 메인 창 콘솔 자리에 흐리게 남기는 줄 수 */
const GHOST_LINES = 40;
const UNCONFIRMED_STDIN = new Set([
    'ETIMEDOUT',
    'EOTHER',
    'remote_timeout',
    'shutting_down',
    'rcon_timeout',
    'rcon_failed',
]);
/** 앱 콘솔 읽기 규칙 (웹과 다른 곳은 FeedRules 설명) */
const FEED_RULES: FeedRules = {
    diskUnseenOnly: true,
    diskThenNewRun: false,
    noStdinCloses: false,
    pidResetsWithoutEpoch: true,
};

// Map of instanceId -> console state. 이 훅을 쓰는 App이 줄마다 다시 그려지지 않도록 구독하지 않고 쓰기만 한다
type ConsolesOrUpdater = Consoles | ((prev: Consoles) => Consoles);
const setConsoles = (consolesOrUpdater: ConsolesOrUpdater) => useConsoleStore.getState().setConsoles(consolesOrUpdater);

// 줄마다 GUI가 매기는 key. 데몬 id는 프로세스·디스크 읽기마다 0부터 다시 세서 겹친다
let lineSeq = 0;

/** 읽기 루프 하나의 ref (닫을 때 멈춘다) */
interface PollRef {
    active: boolean;
    timer: ReturnType<typeof setTimeout> | null;
    /** 보이는 상태가 바뀌면 읽기 주기를 조절한다. 다시 띄우면 바로 읽는다. */
    wake: (now?: boolean) => void;
    /** 열린 콘솔 스트림을 닫는다 (화면에 보이는 콘솔만 연다) */
    stream: (() => void) | null;
}

const keyed = (lines: ConsoleLine[]): ConsoleLine[] => lines.map((line) => ({ ...line, key: ++lineSeq }));

/**
 * Manages multiple simultaneous console instances with individual state.
 *
 * Each console instance tracks its own lines, input and polling.
 *
 * @param {Object} params
 * @param {boolean} params.isPopoutMode - Whether the app is in popout console mode
 * @param {Object|null} params.popoutParams - { instanceId, name } if popout mode
 * @param {React.MutableRefObject<number>} params.consoleBufferRef - Max console lines ref
 * @returns {Object} Multi-console state and handlers
 */
interface UseMultiConsoleParams {
    isPopoutMode: boolean;
    popoutParams: { instanceId: string; name: string } | null;
    consoleBufferRef: React.MutableRefObject<number>;
}

export function useMultiConsole({ isPopoutMode, popoutParams, consoleBufferRef }: UseMultiConsoleParams) {
    const { t } = useTranslation('gui');

    // Map of instanceId -> polling interval id
    const pollingRefs = useRef<Record<string, PollRef>>({});
    // 따로 띄운 창에 가 있는 콘솔들 (여러 서버를 동시에 띄울 수 있다)
    const [consolePopoutIds, setConsolePopoutIds] = useState<string[]>([]);
    // 화면에 떠 있는 콘솔 (instanceId → 그리고 있는 곳 수)
    const watching = useRef<Record<string, number>>({});

    // ── Close a single console ──

    const closeConsole = useCallback((instanceId: string) => {
        const ref = pollingRefs.current[instanceId];
        if (ref) {
            ref.active = false;
            clearTimeout(ref.timer ?? undefined);
            ref.stream?.();
            delete pollingRefs.current[instanceId];
        }
        setConsoles((prev) => {
            const next = { ...prev };
            delete next[instanceId];
            return next;
        });
    }, []);

    // ── Open a console ──

    const openConsole = useCallback((instanceId: string, serverName: string) => {
        setConsoles((prev) => {
            if (prev[instanceId]) return prev;
            return {
                ...prev,
                [instanceId]: {
                    server: { id: instanceId, name: serverName },
                    lines: [],
                    input: '',
                    stdinDisabled: false,
                },
            };
        });

        // Start polling if not already running
        // 서버 상태에 따라 polling 간격을 동적으로 조절합니다:
        //   Running (PID 추적 중)이고 화면에 보임 → 500ms (빠른 응답)
        //   Stopped / 화면에 없음                  → 5000ms (리소스 절약, since로 이어 받는다)
        //   창이 가려짐                            → 쉰다 (다시 보이면 바로 읽는다)
        if (!pollingRefs.current[instanceId]) {
            // 읽은 자리 (줄 번호·버퍼 세대·PID·디스크 기록)
            let feed = newConsoleFeed();
            let polling = false;
            // 창이 숨거나 연결이 끊기면 유효한 답을 받을 때까지 지난 기록을 다시 요청한다.
            let recheckDisk = false;
            // 원격 PC에 닿지 않으면 목록에 남은 PID만 보고 빠르게 다시 묻지 않는다.
            let readFailed = false;
            // 마지막 답이 데몬이 붙잡았다 온 것인가 (`waits`, 바로 답했으면 아니다)
            let daemonWaits = false;
            // 스트림을 여는 중이거나 열려 있다 (그동안은 주기 조회를 쉰다)
            let streaming = false;
            // 스트림을 열지 못했거나 끊긴 뒤 이때까지는 기다리는 조회로 읽는다
            let streamRetryAt = 0;
            // 숨기기 전 조회와 닫은 스트림에서 늦게 도착한 답을 버린다
            let generation = 0;
            // 이 루프의 ref. 닫았다 다시 열면 새 ref가 생기므로, 옛 루프는 자기 ref가 아니면 멈춘다(줄 중복 방지)
            const myRef: PollRef = { active: true, timer: null, wake: () => {}, stream: null };
            const isMine = () => pollingRefs.current[instanceId] === myRef && myRef.active;
            // 목록에서 본 적이 있는 서버가 사라지면 지워진 것이다 (목록을 받기 전에 연 콘솔은 닫지 않는다)
            let listed = false;
            /** 지금 PID를 기억하고, 앞서 본 것과 다른 프로세스인지 */
            const pidChanged = () => {
                const noted = notePid(feed, useServerStore.getState().servers.find((s) => s.id === instanceId)?.pid, FEED_RULES);
                feed = noted.feed;
                return noted.changed;
            };
            const append = (lines: ConsoleLine[], replace: boolean) =>
                setConsoles((prev) => {
                    if (!prev[instanceId]) return prev;
                    const maxLines = consoleBufferRef.current || 2000;
                    const newLines = replace ? lines : [...prev[instanceId].lines, ...lines];
                    return {
                        ...prev,
                        [instanceId]: {
                            ...prev[instanceId],
                            lines: newLines.length > maxLines ? newLines.slice(-maxLines) : newLines,
                        },
                    };
                });
            /** 콘솔 조회·스트림의 답 한 건을 화면에 넣는다. 조회에서 세대가 바뀌었으면 받은 줄을 버리고 false(처음부터 다시 묻는다) */
            const apply = (data: ApiBody | null | undefined, pidChanged: boolean, fromStream: boolean) => {
                const step = consoleStep<ConsoleLine>(feed, data, { pidChanged, fromStream }, FEED_RULES);
                feed = step.feed;
                readFailed = !Array.isArray(data?.lines);
                recheckDisk = readFailed || step.refetch;
                if (step.refetch) return false;
                if (step.lines.length) append(keyed(step.lines), step.replace);
                // Track stdin availability from backend
                if (step.stdin !== undefined) {
                    const disabled = !step.stdin;
                    setConsoles((prev) => {
                        if (!prev[instanceId]) return prev;
                        if (prev[instanceId].stdinDisabled === disabled) return prev;
                        return {
                            ...prev,
                            [instanceId]: {
                                ...prev[instanceId],
                                stdinDisabled: disabled,
                            },
                        };
                    });
                }
                return true;
            };
            const stopStream = () => {
                generation++;
                myRef.stream?.();
                myRef.stream = null;
                streaming = false;
            };
            /** 받은 데부터 스트림을 연다. 열지 못하면 한동안 기다리는 조회로 읽는다 */
            const startStream = async () => {
                streaming = true;
                const gen = ++generation;
                const cursor = feedCursor(feed, recheckDisk);
                let received = false;
                // 스트림이 없는 브리지(개발용 가짜 API)도 null로 받는다
                const open = () =>
                    window.api.managedConsoleStream(
                        instanceId,
                        {
                            ...cursor,
                            spans: useSettingsStore.getState().consoleSyntaxHighlight || undefined,
                        },
                        (data) => {
                            if (!isMine() || gen !== generation || !Array.isArray(data?.lines)) return;
                            received = true;
                            apply(data, pidChanged(), true);
                        },
                        () => {
                            if (!isMine() || gen !== generation) return;
                            generation++;
                            myRef.stream = null;
                            streaming = false;
                            if (received) recheckDisk = true;
                            streamRetryAt = Date.now() + STREAM_RETRY_MS;
                            schedulePoll();
                        },
                    );
                const close = await connectStream(open);
                if (!isMine() || gen !== generation) {
                    close?.();
                    return;
                }
                if (!close) {
                    streaming = false;
                    streamRetryAt = Date.now() + STREAM_RETRY_MS;
                    schedulePoll(true);
                    return;
                }
                myRef.stream = close;
            };
            const schedulePoll = (now = false) => {
                if (!isMine()) return;
                clearTimeout(myRef.timer ?? undefined);
                myRef.timer = null;
                // 화면에 보이는 콘솔만 데몬에 붙잡아 달라고 한다 (보이지 않는 콘솔은 5초마다 그냥 읽는다)
                const watched = !!watching.current[instanceId] && !document.hidden;
                if (streaming) {
                    if (watched) return;
                    stopStream();
                }
                if (document.hidden) return;
                const servers = useServerStore.getState().servers;
                const server = servers.find((s) => s.id === instanceId);
                if (server) listed = true;
                else if (listed) {
                    closeConsole(instanceId);
                    return;
                }
                // 화면에 보이면 스트림으로 받는다 (열지 못했으면 아래 기다리는 조회)
                if (watched && !polling && Date.now() >= streamRetryAt) {
                    void startStream();
                    return;
                }
                const isRunning = server && server.pid != null && server.pid > 0;
                const fast = watched && !readFailed && (isRunning || daemonWaits);
                const interval = now ? 0 : fast ? POLL_ACTIVE_MS : POLL_IDLE_MS;
                const waitFor = now || !watched ? 0 : CONSOLE_WAIT_S;
                myRef.timer = setTimeout(async () => {
                    if (polling) { schedulePoll(); return; }
                    polling = true;
                    const gen = generation;
                    let refetch = false;
                    try {
                        const { since, epoch, diskSeen } = feedCursor(feed, recheckDisk);
                        // 하이라이트가 켜져 있으면 데몬에게 조각 토큰(spans)도 달라고 한다
                        const opts = {
                            spans: useSettingsStore.getState().consoleSyntaxHighlight || undefined,
                            wait: waitFor || undefined,
                            epoch: waitFor ? epoch : undefined,
                            diskSeen,
                        };
                        const data = await window.api.managedConsole(instanceId, since, 200, opts);
                        if (!isMine()) return;
                        if (gen === generation) {
                            daemonWaits = data?.waits === true;
                            refetch = !apply(data, pidChanged(), false);
                        }
                    } catch {
                        if (isMine() && gen === generation) {
                            readFailed = true;
                            recheckDisk = true;
                        }
                    } finally {
                        polling = false;
                    }
                    schedulePoll(refetch || gen !== generation);
                }, interval);
            };
            myRef.wake = (now = true) => {
                if (now) {
                    recheckDisk = true;
                    if (polling) generation++;
                }
                if (!polling) schedulePoll(now);
            };
            pollingRefs.current[instanceId] = myRef;
            // 처음 한 번은 바로 읽는다: 꺼진 서버도 지난 로그가 5초 늦게 뜨지 않게
            schedulePoll(true);
        }
    }, [consoleBufferRef, closeConsole]);

    // ── 화면에 보이는 동안만 빠르게 읽는다 ──

    const watchConsole = useCallback((instanceId: string) => {
        watching.current[instanceId] = (watching.current[instanceId] ?? 0) + 1;
        if (watching.current[instanceId] === 1) pollingRefs.current[instanceId]?.wake();
        return () => {
            if (--watching.current[instanceId] > 0) return;
            delete watching.current[instanceId];
            // 안 보이게 됐으면 스트림을 닫고 느린 조회로 돌아간다
            pollingRefs.current[instanceId]?.wake(false);
        };
    }, []);

    useEffect(() => {
        // 다시 보이면 바로 읽고, 가려지면 스트림을 닫는다
        const onVisible = () => {
            for (const ref of Object.values(pollingRefs.current)) ref.wake();
        };
        document.addEventListener('visibilitychange', onVisible);
        return () => document.removeEventListener('visibilitychange', onVisible);
    }, []);

    // ── Popin (bring PiP back into app) ──

    const popinConsole = useCallback(async (instanceId: string) => {
        try {
            await window.api.consolePopin(instanceId);
            // the shell sends console:popinRequest → handled in useEffect below
        } catch (err) {
            console.error('Popin failed:', err);
        }
    }, []);

    // ── Update input ──

    const setConsoleInput = useCallback((instanceId: string, value: string) => {
        setConsoles((prev) => {
            if (!prev[instanceId]) return prev;
            return {
                ...prev,
                [instanceId]: { ...prev[instanceId], input: value },
            };
        });
    }, []);

    // ── Send command ──

    const sendConsoleCommand = useCallback(async (instanceId: string, sensitive = false) => {
        const cmd = useConsoleStore.getState().consoles[instanceId]?.input?.trim();
        if (!cmd) return;
        setConsoleInput(instanceId, '');
        try {
            let result = await window.api.managedStdin(instanceId, cmd);
            const code = result?.error_code;
            // 구버전 데몬에서 콘솔 입력을 받지 않았다고 명시한 때만 한 번 대체 전송한다.
            const fallback = !result?.outcome && !result?.rejected && failed(result) &&
                (code === 'stdin_not_supported' || isNoCommandPath(result));
            if (fallback) {
                result = await window.api.executeCommand(instanceId, { command: cmd, mode: 'console' });
            } else if (!result?.outcome && !result?.rejected && failed(result) && (!code || UNCONFIRMED_STDIN.has(code))) {
                safeShowToast(t('servers.stdin_unconfirmed'), 'warning', 5000);
                return;
            }
            const summary = commandResult(result, t, sensitive);
            if (!summary.ok) {
                safeShowToast(summary.notice, code === 'console_input_full' ? 'warning' : 'error', 5000);
                return;
            }
            if (result.outcome) safeShowToast(summary.title, summary.outcome === 'confirmed' ? 'success' : 'info', 3000);
            // 응답을 받기 전에는 방향키 기록과 대체 출력에 원문을 넣지 않는다.
            if (summary.hidden) return;
            if (fallback) {
                const lines: ConsoleLine[] = [{ id: Date.now(), content: cmd, source: 'input', level: 'INFO', by: { source: 'gui' } }];
                commandReplyLines(result).forEach((content, i) => {
                    lines.push({ id: Date.now() + 1 + i, content, source: 'STDOUT', level: 'INFO' });
                });
                setConsoles((prev) => {
                    if (!prev[instanceId]) return prev;
                    return {
                        ...prev,
                        [instanceId]: {
                            ...prev[instanceId],
                            lines: [...prev[instanceId].lines, ...keyed(lines)],
                        },
                    };
                });
            }
            return cmd;
        } catch {
            safeShowToast(t('servers.stdin_unconfirmed'), 'warning', 5000);
        }
    }, [setConsoleInput, t]);

    // ── Cleanup on unmount ──

    useEffect(() => {
        return () => {
            for (const ref of Object.values(pollingRefs.current)) {
                ref.active = false;
                clearTimeout(ref.timer ?? undefined);
                ref.stream?.();
            }
        };
    }, []);

    // ── Popout mode: auto-start on mount ──

    useEffect(() => {
        if (popoutParams) {
            openConsole(popoutParams.instanceId, popoutParams.name);
        }
    }, [popoutParams, openConsole]);

    // ── 메인 창이 새로고침돼도 이미 떠 있는 분리 창을 다시 기억한다 ──

    useEffect(() => {
        if (isPopoutMode) return;
        let alive = true;
        window.api.consolePopoutList().then(
            (ids: string[]) => {
                if (!alive || !Array.isArray(ids) || !ids.length) return;
                setConsolePopoutIds((prev) => [...new Set([...prev, ...ids])]);
                for (const id of ids) closeConsole(id);
            },
            () => {},
        );
        return () => {
            alive = false;
        };
    }, [isPopoutMode, closeConsole]);

    // ── Popout open/close events ──

    useEffect(() => {
        if (isPopoutMode) return;
        const handlePopoutOpened = (instanceId: string) => {
            setConsolePopoutIds((prev) => (prev.includes(instanceId) ? prev : [...prev, instanceId]));
            // 메인 창 콘솔 자리에 흐리게 깔 마지막 줄을 남긴다
            const lines = useConsoleStore.getState().consoles[instanceId]?.lines;
            if (Array.isArray(lines) && lines.length) {
                const ghost = lines.slice(-GHOST_LINES).map((l) => String(l?.content ?? ''));
                useConsoleStore.setState((st) => ({ ghosts: { ...st.ghosts, [instanceId]: ghost } }));
            }
            // 띄운 창이 따로 읽으니 이 창은 읽기를 멈춘다. 돌아오면 상세 화면이 다시 연다
            closeConsole(instanceId);
        };
        const handlePopoutClosed = (instanceId: string) => {
            setConsolePopoutIds((prev) => prev.filter((id) => id !== instanceId));
        };
        const handlePopinRequest = (instanceId: string, serverName: string) => {
            // PiP → 인앱 전환: 인앱 콘솔 창 열기
            openConsole(instanceId, serverName);
        };
        const offs = [
            window.api.onConsolePopoutOpened(handlePopoutOpened),
            window.api.onConsolePopoutClosed(handlePopoutClosed),
            window.api.onConsolePopinRequest(handlePopinRequest),
        ];
        return () => {
            for (const off of offs) if (typeof off === 'function') off();
        };
    }, [isPopoutMode, openConsole, closeConsole]);

    return {
        consolePopoutIds,
        openConsole,
        closeConsole,
        watchConsole,
        popinConsole,
        setConsoleInput,
        sendConsoleCommand,
    };
}
