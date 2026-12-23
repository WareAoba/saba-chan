import type { TFunction } from 'i18next';
import clsx from 'clsx';
import { type ReactNode, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { ApiBody } from '../../types/daemon';
import { type AuditEntry as AuditRecord, auditWhat } from '../../utils/audit';
import { useStickToBottom } from '../../hooks/useStickToBottom';
import { watchDaemonLog } from '../../utils/consoleStream';
import { auditEntryOf, eventsLive, subscribeDaemonEvents } from '../../utils/daemonEvents';
import { startPoll } from '../../utils/poll';
import { type DaemonLogEntry, DaemonLogLine } from '../DaemonLogLine';
import { Icon } from '../Icon';
import { Popover } from '../ui/Popover';

/** 감사 한 건 (GET /api/audit 항목) */
interface AuditEntry extends AuditRecord {
    ts: number;
    instanceId: string;
    instance?: string;
}

export const ACTIVITY_POLL_MS = 3000;
/** 이벤트 스트림이 있으면 놓친 것만 메우는 느린 폴링 */
export const ACTIVITY_SLOW_POLL_MS = 30000;
export const CONSOLE_POLL_MS = 1000;
/** 이어 읽을 때 새 줄이 없으면 데몬이 붙잡는 시간(초). 원격 데몬 중계가 다시 쓴 연결의 답을 10초까지만 기다린다 */
export const CONSOLE_WAIT_S = 8;
const CONSOLE_MAX = 2000;
const SOURCES = ['gui', 'cli', 'api', 'discord', 'schedule', 'daemon', 'web', 'remote', 'mcp', 'agent', 'restart'];

/** 몇 초 전·몇 분 전 (현재 언어로) */
export function ago(ts: number, now: number, lang: string) {
    const s = Math.max(0, Math.round(now / 1000 - ts));
    const rtf = new Intl.RelativeTimeFormat(lang, { numeric: 'auto' });
    if (s < 60) return rtf.format(-s, 'second');
    if (s < 3600) return rtf.format(-Math.floor(s / 60), 'minute');
    if (s < 86400) return rtf.format(-Math.floor(s / 3600), 'hour');
    return rtf.format(-Math.floor(s / 86400), 'day');
}

/** 감사 한 건 → "디스코드 · 김치 · 마크서버 · 정지" (성공 여부·시각은 따로 그린다) */
export function activityText(e: AuditEntry, t: TFunction) {
    const source = SOURCES.includes(e.source) ? t(`audit.source_${e.source}`) : e.source;
    return [source, e.userName || e.user, e.instance || e.instanceId, auditWhat(e, t)].filter(Boolean).join(' · ');
}

/** 펼친 보기: 데몬이 남긴 로그 전체 (GET /api/daemon/console, 새 줄만 이어 받는다) */
function DaemonConsole() {
    const { t, i18n } = useTranslation('gui');
    const [lines, setLines] = useState<DaemonLogEntry[]>([]);
    const [error, setError] = useState<string | null>(null);
    const box = useStickToBottom<HTMLDivElement>(lines);

    // 언어가 바뀌어도 폴링을 다시 시작하지 않는다 (받은 줄이 겹치지 않게)
    const tRef = useRef(t);
    tRef.current = t;

    useEffect(() => watchDaemonLog(
        window.api,
        CONSOLE_POLL_MS,
        (got, replace) => {
            setError(null);
            if (!got.length && !replace) return;
            setLines((prev) => {
                const all = replace ? got : prev.concat(got);
                return all.length > CONSOLE_MAX ? all.slice(-CONSOLE_MAX) : all;
            });
        },
        CONSOLE_WAIT_S,
        (message) => setError(message || tRef.current('activity.console_failed')),
    ), []);

    return (
        <div
            className="activity-console"
            ref={box.ref}
            role="log"
            aria-label={t('activity.console_title')}
            onScroll={box.onScroll}
        >
            {error && <div className="activity-console-error">{error}</div>}
            {lines.length === 0 && !error && (
                <div className="activity-console-empty">{t('activity.console_empty')}</div>
            )}
            {lines.map((l) => (
                <DaemonLogLine key={l.id} line={l} locale={i18n.language} />
            ))}
        </div>
    );
}

/** 방금 실행된 명령을 줄에 보여 주는 시간. 지나면 기본 문구로 돌아간다 */
export const RECENT_SHOW_MS = 6000;
const SLIDE_MS = 360;

/** 내용이 바뀔 때 위로 밀려 올라가며 바뀌고, 새 글자 위로 빛이 한 번 지나간다 */
function Ticker({ id, children }: { id: string; children: ReactNode }) {
    const [items, setItems] = useState<{ id: string; node: ReactNode; state: string }[]>([{ id, node: children, state: 'still' }]);
    useEffect(() => {
        setItems((prev) => {
            const cur = prev[prev.length - 1];
            if (cur.id === id) return [...prev.slice(0, -1), { ...cur, node: children }];
            return [{ ...cur, state: 'leaving' }, { id, node: children, state: 'entering' }];
        });
    }, [id, children]);
    useEffect(() => {
        if (!items.some((it) => it.state !== 'still')) return;
        const timer = setTimeout(
            () => setItems((prev) => prev.filter((it) => it.state !== 'leaving').map((it) => ({ ...it, state: 'still' }))),
            SLIDE_MS,
        );
        return () => clearTimeout(timer);
    }, [items]);
    return (
        <span className="activity-ticker">
            {items.map((it) => (
                <span key={it.id} className={clsx('activity-slide', it.state)} aria-hidden={it.state === 'leaving'}>
                    {it.node}
                </span>
            ))}
        </span>
    );
}

/**
 * 앱 맨 아래 한 줄: 데몬이 방금 실행한 서버 관련 명령을 잠깐 보이고 기본 문구로 돌아간다.
 * 누르면 데몬 콘솔 전체가 줄 위로 튀어나오듯 떠서 다른 화면을 밀지 않고 덮는다.
 * 이벤트 스트림(action.run)이 있으면 바로 바꾸고, 폴링은 느리게 메우기만 한다.
 */
export function ActivityBar() {
    const { t, i18n } = useTranslation('gui');
    const [last, setLast] = useState<AuditEntry | null | undefined>(undefined); // undefined = 아직 모름, null = 기록 없음
    const [now, setNow] = useState(() => Date.now());
    const [open, setOpen] = useState(false);
    const [recent, setRecent] = useState(false);
    const barRef = useRef<HTMLElement>(null);

    useEffect(() => {
        let alive = true;
        let revision = 0;
        const fetchLast = async () => {
            const requested = ++revision;
            try {
                const res = await window.api.auditList({ limit: 1 });
                if (alive && requested === revision && Array.isArray(res?.entries)) setLast(res.entries[0] || null);
            } catch {
                // 데몬이 잠깐 안 받아도 마지막 줄은 그대로 둔다
            }
        };
        const stop = startPoll(fetchLast, () => (eventsLive() ? ACTIVITY_SLOW_POLL_MS : ACTIVITY_POLL_MS));
        const off = subscribeDaemonEvents((ev: { type: string; data: ApiBody }) => {
            if (!alive) return;
            if (ev.type === 'action.run') {
                revision++;
                setLast(auditEntryOf(ev.data) as AuditEntry);
            } else if (ev.type === 'resync') {
                stop.refresh();
            }
        });
        return () => {
            alive = false;
            stop();
            off();
        };
    }, []);

    // 새 명령이 방금 실행됐으면 잠깐 보여 주고 기본 문구로 돌아간다
    const lastKey = last ? `${last.ts}|${last.action}|${last.instanceId}|${last.source}` : '';
    // biome-ignore lint/correctness/useExhaustiveDependencies: 명령이 바뀔 때(lastKey)만 다시 잰다
    useEffect(() => {
        if (!last) return setRecent(false);
        const left = RECENT_SHOW_MS - (Date.now() - last.ts * 1000);
        if (left <= 0) return setRecent(false);
        setRecent(true);
        setNow(Date.now());
        const timer = setTimeout(() => setRecent(false), Math.min(left, RECENT_SHOW_MS));
        return () => clearTimeout(timer);
    }, [lastKey]);

    useEffect(() => {
        if (recent) return startPoll(() => setNow(Date.now()), ACTIVITY_POLL_MS, { immediate: false });
    }, [recent]);

    const toggle = () => setOpen(!open);

    if (last === undefined) return null;

    // 평소엔 안내 문구, 방금 실행된 명령이 있을 때만 그 명령을 보인다
    const showCommand = last && recent;
    const summary = showCommand ? (
        <Ticker id={`cmd:${lastKey}`}>
            <span className="activity-text activity-shine">{activityText(last, t)}</span>
            <span className={clsx('activity-result', last.ok ? 'ok' : 'fail')}>
                {last.ok ? t('audit.ok') : t('audit.failed')}
            </span>
            <span className="activity-time">{ago(last.ts, now, i18n.language)}</span>
        </Ticker>
    ) : (
        <Ticker id="idle">
            <span className="activity-text activity-shine muted">{t('activity.idle')}</span>
        </Ticker>
    );

    const shown = open;

    return (
        <footer className={clsx('activity-bar', shown && 'open')} ref={barRef}>
            {/* 바 전체 폭에 맞춰 위로 띄운다. Esc·바깥 누르기·닫힘 움직임은 Popover(Radix)가 맡는다 */}
            <Popover
                open={open}
                onOpenChange={setOpen}
                anchorRef={barRef}
                side="top"
                align="center"
                sideOffset={8}
                label={t('activity.expand')}
                className="activity-console-pop"
                autoFocus={false}
            >
                <DaemonConsole />
            </Popover>
            <button
                type="button"
                className="activity-line"
                onClick={toggle}
                aria-expanded={shown}
                data-tooltip={shown ? t('activity.collapse') : t('activity.expand')}
            >
                <Icon name="terminal" size="xs" />
                {summary}
                <span className={clsx('activity-chevron', { flipped: shown })}>
                    <Icon name="chevronUp" size="xs" />
                </span>
            </button>
        </footer>
    );
}
