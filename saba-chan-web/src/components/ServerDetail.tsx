import { HighlightedContent } from '@gui/components/ConsoleView';
import { useUptime } from '@gui/hooks/useUptime';
import { sourceText } from '@gui/utils/audit';
import { useCommandCatalog } from '@gui/hooks/useInstanceCommands';
import { commandResult } from '@gui/utils/commandReply';
import { consoleCommand, sensitiveCommand, withCommandAliases } from '@gui/utils/commandRisk';
import { consoleStep, type FeedRules, feedCursor, newConsoleFeed, notePid } from '@gui/utils/consoleFeed';
import { type ConsoleLevel, consoleStamper, levelOf, rememberCommand, withoutOwnStamp } from '@gui/utils/consoleLine';
import {
    commandText,
    consoleQuickCommands,
    defaultServerTab,
    gameNameOf,
    interactionOf,
    playersText,
    primaryAction,
    viewStatus,
} from '@gui/utils/serverView';
import { DropdownMenu } from 'radix-ui';
import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { useTranslation } from 'react-i18next';
import { useApp, useData } from '../store';
import { BackupsPanel } from './BackupsPanel';
import { CheckPanel } from './CheckPanel';
import { CommandsPanel } from './CommandsPanel';
import { InfoPanel } from './InfoPanel';
import { InstanceWords } from './InstanceWords';
import { Icon } from './icons';
import { PlayersPanel } from './PlayersPanel';
import { watchConsole } from '@gui/utils/consoleStream';
import { SabaSettings } from './SabaSettings';
import { SchedulePanel } from './SchedulePanel';
import { ServerIcon } from './ServerIcon';
import { SettingsPanel } from './SettingsPanel';
import { Button, Card, errorText, failed, Segments, Sheet, StatusDot } from './ui';
import { useProvision } from './useProvision';
import { useServerControl } from './useServerControl';
import { useStickToBottom } from '@gui/hooks/useStickToBottom';
import type { ApiBody, Module, Server, ServerPanelProps, WebApi } from '../types';
import type { ProvisionView } from './useProvision';

/** 콘솔 한 줄 (managedConsole). source: input은 사바쨩이 보낸 명령, by는 보낸 쪽 */
interface ConsoleLine {
    id: number;
    /** 데몬이 받은 시각 (unix 초) */
    timestamp?: number;
    level?: string;
    source?: string;
    content: string;
    /** 데몬이 나눈 하이라이트 조각 (`?spans=1`) */
    spans?: unknown;
    by?: { source?: string; userName?: string };
    /** 화면 key. 줄 id는 실행마다 0부터 다시 세어 겹친다 */
    key?: number;
}

const MAX_LINES = 500;
let lineSeq = 0;
/** 웹 콘솔 읽기 규칙 (앱과 다른 곳은 FeedRules 설명) */
const FEED_RULES: FeedRules = {
    diskUnseenOnly: false,
    diskThenNewRun: true,
    noStdinCloses: true,
    pidResetsWithoutEpoch: false,
};

// 서버별 보낸 명령 기록 (탭을 오가도 남는다. 화면을 다시 열면 비운다, 앱 콘솔과 같다)
const histories = new Map<string, string[]>();

function ConsolePanel({ api, server, moduleData }: Omit<ServerPanelProps, 'running'>) {
    const { t, i18n } = useTranslation();
    const { t: tg } = useTranslation('gui');
    const { toast } = useApp.getState();
    const [lines, setLines] = useState<ConsoleLine[]>([]);
    const [stdin, setStdin] = useState(false);
    const [input, setInput] = useState('');
    const [sending, setSending] = useState(false);
    const [levels, setLevels] = useState<ConsoleLevel[]>([]);
    const [armed, setArmed] = useState(false);
    const cursor = useRef(-1); // 기록에서 몇 번째를 보고 있는지 (-1 = 새로 입력 중)
    const draft = useRef('');
    const field = useRef<HTMLInputElement>(null);
    const stamp = useMemo(() => consoleStamper('24h', false, i18n.language), [i18n.language]);
    const levelCounts = useMemo(() => {
        const counts = { warn: 0, error: 0 };
        for (const line of lines) {
            const level = levelOf(line);
            if (level) counts[level]++;
        }
        return counts;
    }, [lines]);
    const shown = useMemo(
        () => (levels.length ? lines.filter((line) => levels.includes(levelOf(line) as ConsoleLevel)) : lines),
        [lines, levels],
    );
    const catalog = useCommandCatalog(
        api,
        server,
        withCommandAliases(moduleData?.commands?.fields, moduleData?.command_aliases),
    );
    const quick = consoleQuickCommands(catalog.commands);
    const confirmCommand = consoleCommand(catalog.commands, input);
    const hidden = sensitiveCommand(confirmCommand);
    const confirmWhat = confirmCommand
        ? commandText(t, server.module, confirmCommand).description.replace(/[.。!?！？\s]+$/u, '')
        : '';
    const pid = useRef(server.pid);
    pid.current = server.pid;
    const viewport = useSyncExternalStore(watchViewport, () =>
        window.innerWidth < 768 ? `${window.innerWidth}x${window.innerHeight}` : '',
    );
    const box = useStickToBottom<HTMLPreElement>(useMemo(() => ({ shown, viewport }), [shown, viewport]));
    useLayoutEffect(() => {
        if (viewport && document.activeElement === field.current) {
            field.current?.scrollIntoView({ block: 'nearest' });
        }
    }, [viewport]);

    useEffect(() => {
        setLines([]);
        let feed = newConsoleFeed();
        const apply = (res: ApiBody, fromStream: boolean) => {
            const noted = notePid(feed, pid.current, FEED_RULES);
            const step = consoleStep<ConsoleLine>(noted.feed, res, { pidChanged: noted.changed, fromStream }, FEED_RULES);
            feed = step.feed;
            if (step.refetch) return false;
            if (step.stdin !== undefined) setStdin(step.stdin);
            if (!step.lines.length) return true;
            // 데몬 시각을 줄 앞에 붙이므로, 게임이 스스로 찍은 줄 앞 시각은 뺀다 (시각이 두 번 보이지 않게)
            const received: ConsoleLine[] = step.lines.map((l) => ({
                ...l,
                ...(l.timestamp != null && withoutOwnStamp(l.content, l.spans)),
                key: ++lineSeq,
            }));
            setLines((prev) => (step.replace ? received : [...prev, ...received]).slice(-MAX_LINES));
            return true;
        };
        return watchConsole({
            interval: 1500,
            apply,
            read: (resumed) => api.managedConsole(server.id, feed.since, 200, { spans: true, diskSeen: feedCursor(feed, resumed).diskSeen }),
            open: (update, end) => api.managedConsoleStream(server.id, { ...feedCursor(feed), spans: true }, update, end),
        });
    }, [api, server.id]);

    const send = async () => {
        const command = input.trim();
        if (!command || sending || catalog.console === false) return;
        if (confirmCommand?.risk === 'danger' && !armed) {
            setArmed(true);
            return;
        }
        setArmed(false);
        cursor.current = -1;
        draft.current = '';
        setSending(true);
        setInput('');
        try {
            const res = stdin
                ? await api.managedStdin(server.id, command)
                : await api.executeCommand(server.id, { mode: 'console', command });
            const result = commandResult(res, tg, hidden);
            if (!result.ok) {
                toast(result.notice, 'error');
                return;
            }
            if (!result.hidden) {
                const history = histories.get(server.id) ?? [];
                histories.set(server.id, history);
                rememberCommand(history, command);
            }
            if (res.outcome) toast(result.title, result.outcome === 'confirmed' ? 'ok' : 'info');
        } catch {
            toast(tg('servers.stdin_unconfirmed'), 'error');
        } finally {
            setSending(false);
        }
    };

    /** ↑/↓ 로 보냈던 명령을 다시 꺼낸다 */
    const recall = (e: React.KeyboardEvent) => {
        const history = histories.get(server.id) ?? [];
        if (!history.length || (e.key !== 'ArrowUp' && e.key !== 'ArrowDown')) return;
        e.preventDefault();
        setArmed(false);
        if (cursor.current === -1) draft.current = hidden ? '' : input;
        const at = cursor.current;
        const next =
            e.key === 'ArrowUp'
                ? at === -1
                    ? history.length - 1
                    : Math.max(0, at - 1)
                : at === -1 || at >= history.length - 1
                  ? -1
                  : at + 1;
        cursor.current = next;
        setInput(next === -1 ? draft.current : history[next]);
    };

    return (
        <div className="console">
            <fieldset className="console-chips" aria-label={tg('console.level_filter')}>
                <button
                    type="button"
                    className={`console-chip${levels.length ? '' : ' on'}`}
                    aria-pressed={!levels.length}
                    onClick={() => setLevels([])}
                >
                    {tg('console.level_all')}
                </button>
                {(['warn', 'error'] as const).map((level) => (
                    <button
                        key={level}
                        type="button"
                        className={`console-chip level-${level}${levels.includes(level) ? ' on' : ''}`}
                        aria-pressed={levels.includes(level)}
                        onClick={() =>
                            setLevels(levels.includes(level) ? levels.filter((l) => l !== level) : [...levels, level])
                        }
                    >
                        {tg(`console.level_${level}`)} {levelCounts[level]}
                    </button>
                ))}
            </fieldset>
            <pre
                className="console-lines"
                ref={box.ref}
                onScroll={box.onScroll}
                role="log"
                aria-label={tg('shell.tab_console')}
                // biome-ignore lint/a11y/noNoninteractiveTabindex: 키보드로도 긴 기록을 스크롤할 수 있어야 한다
                tabIndex={0}
            >
                {lines.length === 0 ? (
                    <span className="console-empty">{t('console.empty')}</span>
                ) : (
                    shown.map((l) =>
                        l.source === 'input' ? (
                            // 보낸 명령 (#18): "› list · 디스코드 · jace"
                            <div key={l.key} className="line line-input">
                                <span className="echo">› {l.content}</span>
                                {l.by?.source && <span className="echo-by"> · {sourceText(l.by, tg)}</span>}
                            </div>
                        ) : (
                            <div key={l.key} className={`line line-${levelOf(l) ?? 'info'}`}>
                                {stamp && l.timestamp != null && <span className="console-time">{stamp(l.timestamp)}</span>}
                                <HighlightedContent text={l.content} spans={l.spans} />
                            </div>
                        ),
                    )
                )}
                {shown.length < lines.length && (
                    <div className="console-empty">{tg('console.lines_hidden', { count: lines.length - shown.length })}</div>
                )}
            </pre>
            {armed && confirmCommand && (
                <div className="banner banner-error console-confirm" role="alert">
                    <Icon name="alertTriangle" size={16} />
                    <span>
                        {confirmWhat
                            ? t('console.danger_again_described', { description: confirmWhat })
                            : t('console.danger_again', { command: confirmCommand.name })}
                    </span>
                </div>
            )}
            {stdin && server.status === 'running' && quick.length > 0 && (
                <fieldset className="console-chips" aria-label={tg('shell.console_quick')}>
                    {quick.slice(0, 6).map((c) => (
                        <button
                            key={c.name}
                            type="button"
                            className={`console-chip${c.risk ? ` risk-${c.risk}` : ''}`}
                            title={commandText(t, server.module, c).description || commandText(t, server.module, c).label}
                            onClick={() => {
                                // 바로 보내지 않고 채워만 둔다: 인자가 필요하거나 위험한 명령도 있으니까
                                setArmed(false);
                                cursor.current = -1;
                                setInput(c.inputs?.length ? `${c.name} ` : c.name);
                                field.current?.focus();
                            }}
                        >
                            {c.name}
                            {c.inputs?.length ? ' …' : ''}
                        </button>
                    ))}
                </fieldset>
            )}
            <form
                className="console-input"
                onSubmit={(e) => {
                    e.preventDefault();
                    send();
                }}
            >
                <input
                    ref={field}
                    value={input}
                    disabled={catalog.console === false}
                    type={hidden ? 'password' : 'text'}
                    autoComplete={hidden ? 'new-password' : 'off'}
                    onChange={(e) => {
                        cursor.current = -1;
                        setArmed(false);
                        setInput(e.target.value);
                    }}
                    onKeyDown={recall}
                    onFocus={(event) => {
                        if (viewport) event.currentTarget.scrollIntoView({ block: 'nearest' });
                    }}
                    aria-label={t('console.placeholder')}
                    placeholder={t('console.placeholder')}
                    autoCapitalize="off"
                    autoCorrect="off"
                    spellCheck={false}
                    enterKeyHint="send"
                />
                <Button
                    tone="accent"
                    type="submit"
                    busy={sending}
                    disabled={catalog.console === false || !input.trim()}
                >
                    {t('console.send')}
                </Button>
            </form>
        </div>
    );
}

function Uptime({ startTime, compact = false }: { startTime: number | null; compact?: boolean }) {
    const { t } = useTranslation();
    const text = useUptime(startTime);
    if (!text) return null;
    const label = t('detail.uptime', { time: text });
    return compact ? (
        <span title={label}>
            <span className="sr-only">{label}</span>
            <span aria-hidden="true">{text}</span>
        </span>
    ) : (
        <span className="pill">{label}</span>
    );
}

/** 정보 탭 아래: 이름 바꾸기, 서버 삭제 (켜져 있으면 삭제는 막는다. 앱 정보 탭처럼) */
interface ManageSectionProps {
    api: WebApi;
    server: Server;
    running: boolean;
    control: ReturnType<typeof useServerControl>;
}

function ManageSection({ api, server, running, control }: ManageSectionProps) {
    const { t } = useTranslation();
    const { t: tg } = useTranslation('gui');
    const toast = useApp((s) => s.toast);
    const openServer = useApp((s) => s.openServer);
    const [name, setName] = useState(server.name);
    const [busy, setBusy] = useState(false);
    const changed = name.trim() && name.trim() !== server.name;

    const rename = async () => {
        if (!changed) return;
        setBusy(true);
        const res = await api.instanceRename(server.id, name.trim());
        setBusy(false);
        if (failed(res)) {
            const code = res?.error_code;
            const text = code === 'name_taken' ? t('settings.name_taken') : code === 'invalid_name' ? tg('servers.name_comma') : errorText(t, res);
            return toast(text, 'error');
        }
        toast(t('settings.renamed'), 'ok');
    };

    return (
        <div className="panel">
            <Card icon="edit" tone="1" title={t('settings.rename')}>
                <form
                    className="inline"
                    onSubmit={(e) => {
                        e.preventDefault();
                        rename();
                    }}
                >
                    <input
                        value={name}
                        onChange={(e) => setName(e.target.value)}
                        maxLength={64}
                        aria-label={t('servers.name')}
                    />
                    <Button type="submit" busy={busy} disabled={!changed}>
                        {t('settings.rename')}
                    </Button>
                </form>
            </Card>
            <Card icon="trash" tone="2" title={t('settings.danger_zone')} desc={t('settings.delete_hint')}>
                <Button
                    tone="ghost-danger"
                    disabled={running}
                    busy={control.busy}
                    onClick={async () => {
                        if (await control.remove(server)) openServer(null);
                    }}
                >
                    <Icon name="trash" size={16} /> {t('servers.delete')}
                </Button>
                {running && <small className="hint">{t('settings.stop_first')}</small>}
            </Card>
        </div>
    );
}

/**
 * 서버 탭: 앱과 같은 이름·순서. 콘솔·명령은 모듈과 실행 방식이 지원할 때만(@gui interactionOf).
 * 작업 기록은 PC에만 남아 기록 탭은 없다. 접속자는 탭 대신 머리의 접속 칩이 연다
 */
function serverTabs(server: Server, moduleData: Module | undefined) {
    const interaction = interactionOf(server, moduleData);
    return [
        interaction.console && 'console',
        interaction.commands && 'commands',
        'settings',
        'saba',
        'maintenance',
        'discord',
        'info',
    ].filter((x): x is string => !!x);
}

function watchViewport(update: () => void) {
    window.addEventListener('resize', update);
    return () => window.removeEventListener('resize', update);
}

interface ServerMenuProps {
    tabs: string[];
    tab: string;
    width: number;
    onChange: (tab: string) => void;
}

function ServerMenu({ tabs, tab, width, onChange }: ServerMenuProps) {
    const { t, i18n } = useTranslation();
    const { t: tg } = useTranslation('gui');
    const nav = useRef<HTMLDivElement>(null);
    const firstExtra = useRef<HTMLDivElement>(null);
    const [fit, setFit] = useState<{ layout: string; count: number }>();
    const layout = `${width}:${i18n.language}:${tab}:${tabs.join(',')}`;
    const limit = width < 390 ? 3 : width < 600 ? 4 : tabs.length;
    const count = fit?.layout === layout ? fit.count : limit;
    const direct = tabs.slice(0, count);
    // 더 보기로 고른 항목은 마지막 칸에 둬서 어느 화면을 보고 있는지 항상 보인다.
    if (!direct.includes(tab)) direct[direct.length - 1] = tab;
    const extra = tabs.filter((id) => !direct.includes(id));

    // 긴 번역은 단어가 잘리기 전에 한 칸씩 더 보기로 보낸다.
    useLayoutEffect(() => {
        const group = nav.current?.querySelector('[role="tablist"]');
        if (!group || width >= 768 || count <= 1) return;
        const measure = () => {
            if (group.scrollWidth > group.clientWidth + 1) setFit({ layout, count: count - 1 });
        };
        measure();
        const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure);
        for (const item of group.children) observer?.observe(item);
        return () => observer?.disconnect();
    }, [width, count, layout]);

    return (
        <div className="detail-tabs" ref={nav}>
            <Segments
                value={tab}
                onChange={onChange}
                scroll
                ariaLabel={t('detail.tabs')}
                options={direct.map((id) => ({ value: id, label: tg(`shell.tab_${id}`) }))}
            />
            {extra.length > 0 && (
                <DropdownMenu.Root>
                    <DropdownMenu.Trigger
                        className="more-tabs"
                        aria-label={`${tg('shell.nav_more')} · ${t('detail.tabs')}`}
                    >
                        {tg('shell.nav_more')} <Icon name="chevronDown" size={15} />
                    </DropdownMenu.Trigger>
                    <DropdownMenu.Portal>
                        <DropdownMenu.Content
                            className="more-choices"
                            align="end"
                            sideOffset={4}
                            collisionPadding={12}
                            onFocus={(event) => {
                                if (event.target === event.currentTarget) firstExtra.current?.focus();
                            }}
                        >
                            {extra.map((id, i) => (
                                <DropdownMenu.Item
                                    key={id}
                                    ref={i === 0 ? firstExtra : undefined}
                                    onSelect={() => onChange(id)}
                                >
                                    {tg(`shell.tab_${id}`)}
                                </DropdownMenu.Item>
                            ))}
                        </DropdownMenu.Content>
                    </DropdownMenu.Portal>
                </DropdownMenu.Root>
            )}
        </div>
    );
}

export function ServerDetail({ api, server }: { api: WebApi; server: Server }) {
    const { t } = useTranslation();
    const { t: tg } = useTranslation('gui');
    const openServer = useApp((s) => s.openServer);
    const modules = useData((s) => s.modules);
    const modulesLoaded = useData((s) => s.modulesLoaded);
    const control = useServerControl(api);
    // 화면 주소 링크(server/<id>/<탭>)로 연 탭. 고르지 않았으면(null) 기본 탭
    const requestedTab = useApp((s) => s.serverTab);
    const [view, setView] = useState<string | null>(requestedTab);
    useEffect(() => {
        if (requestedTab) setView(requestedTab);
    }, [requestedTab]);
    const [playersOpen, setPlayersOpen] = useState(false);
    const moduleData = modules.find((m) => m.name === server.module);
    const provision = useProvision(api, server);
    const failure: Extract<ProvisionView, { state: 'failed' }> | null =
        provision.view?.state === 'failed' ? provision.view : null;
    const provisionFailed = !!failure;
    const status = provisionFailed ? 'provision_failed' : viewStatus(server, moduleData, modulesLoaded);
    const action = provisionFailed ? null : primaryAction(status);
    const players = playersText(server);
    const running = status !== 'stopped';
    const tabs = serverTabs(server, moduleData);
    const tab = view && tabs.includes(view) ? view : defaultServerTab(interactionOf(server, moduleData), server.status);
    const width = useSyncExternalStore(watchViewport, () => window.innerWidth);
    const compact = width < 600;
    const presence = (
        <>
            <StatusDot status={status} />
            {players && (
                <button
                    type="button"
                    className="pill pill-button"
                    aria-label={`${t('detail.players')} ${players}`}
                    onClick={() => setPlayersOpen(true)}
                >
                    <Icon name="user" size={12} /> {players}
                </button>
            )}
            {server.idle_stop_waiting && <span role="status">{tg('server_settings.idle_stop_waiting')}</span>}
        </>
    );

    return (
        <div className="detail">
            <button type="button" className="back" onClick={() => openServer(null)}>
                <Icon name="back" size={16} /> {t('servers.back')}
            </button>
            <header className="detail-head">
                <ServerIcon module={server.module} moduleData={moduleData} size={compact ? 32 : 48} />
                <div className="detail-title">
                    <h2>{server.name}</h2>
                    <p className="card-sub">
                        {!compact && presence}
                        {!compact && status === 'running' && <Uptime startTime={server.start_time} />}
                        <span>{gameNameOf(t, server.module, moduleData)}</span>
                        {server.port ? (
                            <span className={compact ? undefined : 'pill'}>
                                {compact ? `${tg('add_server_modal.port')} ` : ':'}
                                {server.port}
                            </span>
                        ) : null}
                        {compact && status === 'running' && <Uptime startTime={server.start_time} compact />}
                    </p>
                </div>
                {/* 앱 상세 머리처럼: 다시 시작은 아이콘, 시작·정지는 보통 크기 단추 하나 */}
                <div className="detail-actions">
                    {compact && <div className="card-sub">{presence}</div>}
                    {action === 'stop' && (
                        <button
                            type="button"
                            className="icon-btn"
                            disabled={control.busy}
                            onClick={() => control.restart(server)}
                            aria-label={t('servers.restart')}
                            title={t('servers.restart')}
                        >
                            <Icon name="refresh" size={16} />
                        </button>
                    )}
                    {action === 'start' && (
                        <Button tone="accent" busy={control.busy} onClick={() => control.start(server)}>
                            <Icon name="play" size={16} /> {t('servers.start')}
                        </Button>
                    )}
                    {action === 'stop' && (
                        <Button tone="danger" busy={control.busy} onClick={() => control.stop(server)}>
                            <Icon name="stop" size={16} /> {t('servers.stop')}
                        </Button>
                    )}
                    {action === 'busy' && <Button disabled>{t(`status.${status}`)}</Button>}
                </div>
            </header>
            {provision.view?.state === 'running' && (
                <div className="banner banner-info">
                    {t('provision.running', { percent: Math.round(provision.view.percent) })}
                    {provision.view.message ? ` · ${provision.view.message}` : ''}
                </div>
            )}
            {failure && (
                <div className="banner banner-error">
                    <p>{t('provision.failed')}</p>
                    {failure.error && <p className="hint">{failure.error}</p>}
                    {failure.pcNeeded && <p>{t('provision.pc_needed')}</p>}
                    <p className="hint">{t('provision.dismiss_hint')}</p>
                    <Button onClick={provision.dismiss}>{t('provision.dismiss')}</Button>
                </div>
            )}
            <ServerMenu tabs={tabs} tab={tab} width={width} onChange={setView} />
            {tab === 'console' && <ConsolePanel api={api} server={server} moduleData={moduleData} />}
            {tab === 'commands' && (
                <CommandsPanel api={api} server={server} moduleData={moduleData} running={status === 'running'} />
            )}
            {tab === 'settings' && <SettingsPanel api={api} server={server} moduleData={moduleData} running={running} />}
            {tab === 'saba' && <SabaSettings api={api} server={server} running={running} />}
            {tab === 'maintenance' && (
                <>
                    <BackupsPanel api={api} server={server} running={running} />
                    <SchedulePanel api={api} server={server} moduleData={moduleData} />
                </>
            )}
            {tab === 'discord' && <InstanceWords api={api} server={server} />}
            {tab === 'info' && (
                <>
                    <InfoPanel api={api} server={server} moduleData={moduleData} />
                    {/* 서버 점검·포트포워딩 확인은 앱과 같이 정보 탭에 (예전 점검 탭) */}
                    <CheckPanel api={api} server={server} moduleData={moduleData} running={running} />
                    <ManageSection api={api} server={server} running={running} control={control} />
                </>
            )}
            {playersOpen && (
                <Sheet title={t('detail.players')} onClose={() => setPlayersOpen(false)}>
                    <PlayersPanel api={api} server={server} running={status === 'running'} />
                </Sheet>
            )}
        </div>
    );
}
