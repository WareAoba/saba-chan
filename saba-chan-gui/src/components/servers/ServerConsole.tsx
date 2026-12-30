import clsx from 'clsx';
import { memo, type MouseEvent, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { usePageActive } from '../../hooks/usePageActive';
import type { Server } from '../../stores/useServerStore';
import { type ConsoleEntry, type ConsoleLine as ConsoleLineData, useConsoleStore } from '../../stores/useConsoleStore';
import { useSettingsStore } from '../../stores/useSettingsStore';
import { useCommandCatalog } from '../../hooks/useInstanceCommands';
import { type CommandField, commandDisplay, consoleCommand, sensitiveCommand } from '../../utils/commandRisk';
import { type ConsoleLevel as Level, consoleStamper, levelOf, rememberCommand, type Stamp } from '../../utils/consoleLine';
import { commandText, consoleQuickCommands } from '../../utils/serverView';
import type { HighlightRule } from '../../types/daemon';
import { sourceText } from '../../utils/audit';
import { type CompiledRule, getCachedRules } from '../../utils/syntaxHighlight';
import { HighlightedContent } from '../ConsoleView';
import { Icon } from '../Icon';
import { useContextMenu } from '../ui/ContextMenu';

// 서버별 보낸 명령 기록 (탭을 오가도 남도록 모듈 범위). 앱을 다시 켜면 비운다.
const histories = new Map<string, string[]>();
const historyOf = (id: string) => {
    if (!histories.has(id)) histories.set(id, []);
    return histories.get(id) as string[];
};

// 서버별 수준 필터 (탭을 오가도 남는다. 앱을 다시 켜면 전체로)
const levelFilters = new Map<string, Level[]>();
const lineKey = (line: ConsoleLineData | undefined) => line?.key ?? line?.id;

interface ConsoleLineProps {
    line: ConsoleLineData;
    syntaxEnabled: boolean;
    compiledRules: CompiledRule[];
    stamp: Stamp;
}

/**
 * 콘솔 한 줄. 줄 객체는 받은 뒤 바뀌지 않으므로, 새 줄이 붙거나 입력칸을 칠 때
 * 이미 그린 줄(최대 수천 개)을 다시 그리지 않는다.
 */
const ConsoleLine = memo(function ConsoleLine({ line, syntaxEnabled, compiledRules, stamp }: ConsoleLineProps) {
    const input = line.source?.toLowerCase() === 'input';
    return (
        <div
            className={clsx(
                'console-line',
                // 보낸 줄은 입력칸(.console-input)과 이름이 겹치지 않게 따로 부른다
                input ? 'console-sent' : `console-${line.source?.toLowerCase() || 'stdout'}`,
                `console-level-${line.level?.toLowerCase() || 'info'}`,
            )}
            data-find=""
        >
            {stamp && line.timestamp != null && <span className="console-time">{stamp(line.timestamp)}</span>}
            {input ? (
                <InputEcho line={line} />
            ) : (
                <HighlightedContent
                    text={line.content}
                    spans={syntaxEnabled ? line.spans : undefined}
                    compiledRules={compiledRules}
                />
            )}
        </div>
    );
});

/** 보낸 명령 한 줄: 옅은 띠에 "› list", 오른쪽 끝에 보낸 곳 "디스코드 · jace" (#18) */
function InputEcho({ line }: { line: ConsoleLineData }) {
    const { t } = useTranslation('gui');
    const by = line.by?.source ? sourceText({ source: line.by.source, userName: line.by.userName }, t) : '';
    return (
        <>
            <span className="console-echo-prompt">›</span>
            <span className="console-echo">{line.content}</span>
            {by && <span className="console-echo-by">{by}</span>}
        </>
    );
}

/** 줄 목록. 입력칸을 칠 때는 줄 배열이 그대로라 통째로 건너뛴다 */
const ConsoleLines = memo(function ConsoleLines({
    lines,
    syntaxEnabled,
    compiledRules,
    stamp,
}: Omit<ConsoleLineProps, 'line'> & { lines: ConsoleLineData[] }) {
    return lines.map((line) => (
        <ConsoleLine
            key={line.key ?? line.id}
            line={line}
            syntaxEnabled={syntaxEnabled}
            compiledRules={compiledRules}
            stamp={stamp}
        />
    ));
});

/**
 * 상세 화면에 박힌 콘솔. 창을 따로 열지 않아도 로그를 보고 명령을 보낼 수 있다(L).
 * 상태는 useMultiConsole이 들고 있고, 이 컴포넌트는 그 한 칸을 그린다.
 * `readOnly`: 콘솔 입력을 받지 않는 서버(REST 전용). 출력만 보이고 명령은 명령 탭에서 보낸다.
 */
interface ServerConsoleProps {
    server: Server;
    state?: ConsoleEntry;
    highlightRules?: HighlightRule[] | null;
    quickCommands?: CommandField[];
    openConsole: (id: string, name: string) => void;
    /** 이 콘솔이 화면에 떠 있다고 알린다 (해제 함수를 돌려준다) */
    watchConsole?: (id: string) => () => void;
    setConsoleInput: (id: string, value: string) => void;
    sendConsoleCommand: (id: string, sensitive?: boolean) => void | Promise<string | undefined>;
    poppedOut?: boolean;
    onPopout?: () => void;
    onPopin?: () => void;
    autoFocus?: boolean;
    readOnly?: boolean;
}

export function ServerConsole({
    server,
    state,
    highlightRules,
    quickCommands = [],
    openConsole,
    watchConsole,
    setConsoleInput,
    sendConsoleCommand,
    poppedOut,
    onPopout,
    onPopin,
    autoFocus = false,
    readOnly = false,
}: ServerConsoleProps) {
    const { t, i18n } = useTranslation('gui');
    const syntaxEnabled = useSettingsStore((s) => s.consoleSyntaxHighlight);
    const stampMode = useSettingsStore((s) => s.consoleTimestamps);
    const stampDate = useSettingsStore((s) => s.consoleTimestampDate);
    const consoleWrap = useSettingsStore((s) => s.consoleWrap);
    const consoleAutoScroll = useSettingsStore((s) => s.consoleAutoScroll);
    const ghost = useConsoleStore((s) => (poppedOut ? s.ghosts[server.id] : undefined));
    const stamp = useMemo(
        () => consoleStamper(stampMode, stampDate, i18n.language),
        [stampMode, stampDate, i18n.language],
    );
    const outputRef = useRef<HTMLDivElement>(null);
    const inputRef = useRef<HTMLInputElement>(null);
    const stickRef = useRef(true);
    const cursorRef = useRef(-1); // 기록에서 몇 번째를 보고 있는지 (-1 = 새로 입력 중)
    const draftRef = useRef('');
    const [focused, setFocused] = useState(false);
    const [armed, setArmed] = useState(false);
    const catalog = useCommandCatalog(window.api, readOnly ? null : server, quickCommands);
    const quick = consoleQuickCommands(catalog.commands);
    const text = state?.input?.trim() || '';
    const selected = consoleCommand(catalog.commands, text);
    const hidden = sensitiveCommand(selected);
    const send = async () => {
        if (!text || stdinDisabled) return;
        if (selected?.risk === 'danger' && !armed) {
            setArmed(true);
            return;
        }
        setArmed(false);
        cursorRef.current = -1;
        draftRef.current = '';
        const sent = await sendConsoleCommand(server.id, hidden);
        if (sent && !hidden) rememberCommand(historyOf(server.id), sent);
    };
    const [levels, setLevels] = useState<Level[]>(() => levelFilters.get(server.id) ?? []);
    // 위로 올려 읽는 중 ("맨 아래로" 단추). seenRef: 맨 아래에 있던 마지막 순간의 끝 줄
    const [away, setAway] = useState(false);
    const seenRef = useRef<string | number | undefined>(undefined);

    // 나갔을 때도 상단 탭은 마운트 상태라 실제로 보이는 동안만 구독한다.
    const visible = usePageActive() && !poppedOut;
    useEffect(() => {
        if (visible && !state) openConsole(server.id, server.name);
    }, [server.id, server.name, state, visible, openConsole]);
    useEffect(() => {
        if (visible) return watchConsole?.(server.id);
    }, [server.id, visible, watchConsole]);

    const compiledRules = useMemo(
        () => (syntaxEnabled && highlightRules ? getCachedRules(server.module || '_', highlightRules) : []),
        [syntaxEnabled, highlightRules, server.module],
    );

    const lines = state?.lines || [];
    const levelCounts = useMemo(() => {
        const counts = { warn: 0, error: 0 };
        for (const line of lines) {
            const level = levelOf(line);
            if (level) counts[level]++;
        }
        return counts;
    }, [lines]);
    const shown = useMemo(
        () => (levels.length ? lines.filter((line) => levels.includes(levelOf(line) as Level)) : lines),
        [lines, levels],
    );
    const pickLevels = (next: Level[]) => {
        levelFilters.set(server.id, next);
        setLevels(next);
    };
    /** 맨 아래를 보고 있는지 다시 잰다 */
    const measure = () => {
        const el = outputRef.current;
        if (!el) return;
        stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
        if (stickRef.current || seenRef.current === undefined) seenRef.current = lineKey(lines[lines.length - 1]);
        setAway(!stickRef.current);
    };
    const seenAt = away ? lines.findIndex((line) => lineKey(line) === seenRef.current) : lines.length - 1;
    const newLines = lines.length - 1 - seenAt;

    const openMenu = useContextMenu();
    const outputMenu = (e: MouseEvent) => {
        const sel = window.getSelection() as Selection;
        const text = String(sel || '');
        const inside = !!text && !!outputRef.current?.contains(sel.anchorNode);
        openMenu(e, [
            {
                id: 'copy',
                label: t('context_menu.copy'),
                icon: 'copy',

                disabled: !inside,
                onSelect: () => navigator.clipboard?.writeText(text),
            },
            {
                id: 'select_all',
                label: t('context_menu.select_all'),
                icon: 'selectAll',
                onSelect: () => {
                    const range = document.createRange();
                    range.selectNodeContents(outputRef.current as HTMLDivElement);
                    sel.removeAllRanges();
                    sel.addRange(range);
                },
            },
            'separator',
            {
                // 화면에서만 지운다: 데몬은 이어서 새 줄만 보내므로 지운 줄이 다시 붙지 않는다
                id: 'clear',
                label: t('context_menu.clear_console'),
                icon: 'eraser',
                disabled: lines.length === 0,
                onSelect: () =>
                    useConsoleStore
                        .getState()
                        .setConsoles((all) =>
                            all[server.id] ? { ...all, [server.id]: { ...all[server.id], lines: [] } } : all,
                        ),
            },
        ]);
    };

    // 따로 띄운 창은 명령을 치려고 여는 창이라 열리자마자 입력칸에 커서를 둔다
    useEffect(() => {
        if (autoFocus) inputRef.current?.focus();
    }, [autoFocus]);

    // 맨 아래를 보고 있을 때만 새 줄을 따라 내려간다
    // biome-ignore lint/correctness/useExhaustiveDependencies: 보이는 줄이 바뀔 때만 스크롤
    useLayoutEffect(() => {
        const el = outputRef.current;
        if (el && stickRef.current && consoleAutoScroll) el.scrollTop = el.scrollHeight;
        measure();
    }, [shown]);

    // PIP로 띄운 동안: 지난 줄을 흐리게 깔고 그 위에 안내 창을 띄운다
    if (poppedOut) {
        return (
            <div className="term term-popped">
                <div className="term-output term-popped-ghost" aria-hidden="true">
                    {ghost?.map((text, i) => (
                        // biome-ignore lint/suspicious/noArrayIndexKey: 흐린 그림일 뿐인 고정 목록
                        <div key={i} className="console-line">
                            {text}
                        </div>
                    ))}
                </div>
                <div className="term-popped-veil">
                    <div className="term-popped-card" role="status">
                        <div className="term-popped-art" aria-hidden="true">
                            <i />
                        </div>
                        <strong className="term-popped-title">{t('shell.console_popped_out')}</strong>
                        <p className="term-popped-desc">{t('shell.console_popped_out_desc')}</p>
                        <div className="term-popped-actions">
                            {onPopout && (
                                <button type="button" className="btn btn-primary" onClick={onPopout}>
                                    <Icon name="pictureInPicture" size={14} />
                                    {t('shell.console_popout_show')}
                                </button>
                            )}
                            <button type="button" className="btn btn-ghost" onClick={onPopin}>
                                {t('shell.console_popin')}
                            </button>
                        </div>
                    </div>
                </div>
            </div>
        );
    }

    const stdinDisabled = readOnly || catalog.console === false || state?.stdinDisabled || server.status !== 'running';
    // 꺼진 서버는 지난 로그를 그대로 보이고, 위에 꺼져 있다는 줄을 붙인다
    const offline = !['running', 'starting', 'stopping'].includes(server.status);

    return (
        <div className={clsx('term', { 'is-offline': offline })}>
            {offline && lines.length > 0 && (
                <div className="term-offline" role="status">
                    <span className="term-offline-dot" aria-hidden="true" />
                    {t('shell.console_offline_history')}
                </div>
            )}
            <div className="term-bar">
                <fieldset className="term-levels" aria-label={t('console.level_filter')}>
                    <button
                        type="button"
                        className={clsx('term-chip', { on: !levels.length })}
                        aria-pressed={!levels.length}
                        onClick={() => pickLevels([])}
                    >
                        {t('console.level_all')}
                    </button>
                    {(['warn', 'error'] as const).map((level) => (
                        <button
                            key={level}
                            type="button"
                            className={clsx('term-chip', `level-${level}`, { on: levels.includes(level) })}
                            aria-pressed={levels.includes(level)}
                            onClick={() =>
                                pickLevels(
                                    levels.includes(level) ? levels.filter((l) => l !== level) : [...levels, level],
                                )
                            }
                        >
                            {t(`console.level_${level}`)} {levelCounts[level]}
                        </button>
                    ))}
                </fieldset>
                {onPopout && (
                    <button type="button" data-spot="console.popout" className="term-chip term-pip" onClick={onPopout}>
                        <Icon name="pictureInPicture" size={13} />
                        {t('console.popout')}
                    </button>
                )}
            </div>
            <div className="term-view">
                <div
                    className={clsx('term-output', { 'no-wrap': !consoleWrap })}
                    ref={outputRef}
                    onScroll={measure}
                    onContextMenu={outputMenu}
                    role="log"
                    // biome-ignore lint/a11y/noNoninteractiveTabindex: 키보드만으로도 긴 기록을 Page Up/Down으로 읽을 수 있어야 한다.
                    tabIndex={0}
                    aria-live="polite"
                    data-find-scroll=""
                >
                    {lines.length === 0 && (
                        <div className="term-empty">
                            {server.status === 'running' ? t('console.waiting') : t('shell.console_offline')}
                        </div>
                    )}
                    <ConsoleLines
                        lines={shown}
                        syntaxEnabled={syntaxEnabled}
                        compiledRules={compiledRules}
                        stamp={stamp}
                    />
                    {shown.length < lines.length && (
                        <div className="term-hidden">
                            {t('console.lines_hidden', { count: lines.length - shown.length })}
                        </div>
                    )}
                </div>
                {away && (
                    <button
                        type="button"
                        className="term-jump"
                        onClick={() => {
                            const el = outputRef.current as HTMLDivElement;
                            el.scrollTop = el.scrollHeight;
                            measure();
                        }}
                    >
                        <Icon name="chevronDown" size="sm" />
                        {t('console.jump_bottom')}{' '}
                        {newLines > 0 && <b>{t('console.new_lines', { count: newLines })}</b>}
                    </button>
                )}
            </div>
            {!stdinDisabled && quick.length > 0 && (
                <fieldset className="term-quick" aria-label={t('shell.console_quick')}>
                    {quick.slice(0, 6).map((c) => (
                        <button
                            key={c.name}
                            type="button"
                            className={clsx('term-chip', c.risk && `risk-${c.risk}`)}
                            data-tooltip={commandText(t, server.module, c).description || c.name}
                            onClick={() => {
                                // 바로 보내지 않고 채워만 둔다: 인자가 필요하거나 위험한 명령도 있으니까
                                setArmed(false);
                                setConsoleInput(server.id, c.inputs?.length ? `${c.name} ` : c.name);
                                inputRef.current?.focus();
                            }}
                        >
                            {commandText(t, server.module, c).label}
                        </button>
                    ))}
                </fieldset>
            )}
            {armed && text && (
                <div className="notice tone-stop risk-confirm term-confirm" role="alert">
                    <Icon name="alertTriangle" size="sm" />
                    <span className="risk-confirm-text">
                        {t('shell.risk_confirm', { command: commandDisplay(selected, text, null, true) })}
                    </span>
                    <button type="button" className="btn btn-danger btn-sm" onClick={send}>
                        {t('shell.risk_run')}
                    </button>
                    <button type="button" className="btn btn-ghost btn-sm" onClick={() => setArmed(false)}>
                        {t('common:cancel', { defaultValue: '취소' })}
                    </button>
                </div>
            )}
            <form
                className={clsx('term-input', { focused, disabled: stdinDisabled })}
                onSubmit={(e) => {
                    e.preventDefault();
                    send();
                }}
            >
                <Icon name="chevronRight" size="sm" />
                <input
                    ref={inputRef}
                    type={hidden ? 'password' : 'text'}
                    className="term-field"
                    value={state?.input || ''}
                    onChange={(e) => {
                        cursorRef.current = -1;
                        setArmed(false);
                        setConsoleInput(server.id, e.target.value);
                    }}
                    onFocus={() => setFocused(true)}
                    onBlur={() => setFocused(false)}
                    onKeyDown={(e) => {
                        // ↑/↓ 로 보냈던 명령을 다시 꺼낸다 (터미널과 같은 손버릇)
                        const hist = historyOf(server.id);
                        if (!hist.length || (e.key !== 'ArrowUp' && e.key !== 'ArrowDown')) return;
                        e.preventDefault();
                        setArmed(false);
                        if (cursorRef.current === -1) draftRef.current = hidden ? '' : state?.input || '';
                        const next =
                            e.key === 'ArrowUp'
                                ? cursorRef.current === -1
                                    ? hist.length - 1
                                    : Math.max(0, cursorRef.current - 1)
                                : cursorRef.current === -1 || cursorRef.current >= hist.length - 1
                                  ? -1
                                  : cursorRef.current + 1;
                        cursorRef.current = next;
                        setConsoleInput(server.id, next === -1 ? draftRef.current : hist[next]);
                    }}
                    placeholder={
                        readOnly
                            ? t('shell.console_read_only')
                            : server.status !== 'running'
                              ? t('shell.console_offline_input')
                              : state?.stdinDisabled
                                ? t('console.stdin_disabled')
                                : t('console.input_placeholder')
                    }
                    disabled={stdinDisabled}
                    aria-label={t('console.input_placeholder')}
                    autoComplete="off"
                    spellCheck={false}
                />
                {!stdinDisabled && <span className="term-hint">{t('shell.console_hint')}</span>}
                <button
                    type="submit"
                    className="term-send"
                    disabled={stdinDisabled || !state?.input?.trim()}
                    data-tooltip={t('console.send')}
                    aria-label={t('console.send')}
                >
                    <Icon name="arrowUp" size="sm" />
                </button>
            </form>
        </div>
    );
}
