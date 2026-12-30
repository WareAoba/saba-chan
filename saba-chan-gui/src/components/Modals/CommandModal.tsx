import clsx from 'clsx';
import { type KeyboardEvent, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useCommandCatalog } from '../../hooks/useInstanceCommands';
import {
    type CommandField,
    commandDisplay,
    consoleCommand,
    matchesCommand,
    pluginCommand,
    sensitiveCommand,
    sensitiveInput,
    withCommandAliases,
} from '../../utils/commandRisk';
import {
    commandArgs,
    commandDefaults,
    commandInputProps,
    missingInputs,
    readCommandLine,
} from '../../utils/commandSyntax';
import { Icon } from '../Icon';
import { CliText, commandCli } from '../CliLine';
import CustomDropdown from '../CustomDropdown/CustomDropdown';
import {
    CatalogTools,
    CommandInputHint,
    CommandLineField,
    CommandLineHelp,
    CommandModePicker,
    PluginStatus,
} from '../ui/CommandLine';
import { SabaToggle } from '../ui/SabaUI';
import { CommandOutput } from './CommandOutput';
import type { Server } from '../../stores/useServerStore';
import { useUIStore } from '../../stores/useUIStore';
import type { CommandInput, CommandMode, CommandRequest, ModuleInfo } from '../../types/daemon';
import { commandEntry, outcomeText, outcomeTone, unavailableText } from '../../utils/commandReply';
import { commandInputLabel, commandText } from '../../utils/serverView';
import { isImeKey } from '../../utils/ime';

// 서버 상세의 "명령" 탭 (이름은 옛 모달에서 왔다).
// 입력 줄과 양식은 같은 카탈로그를 쓴다. 서버 콘솔에 원문을 보낼 때만 모드를 바꾼다.
interface CommandModalProps {
    server: Server;
    modules: ModuleInfo[];
}

function CommandModal({ server, modules }: CommandModalProps) {
    const { t } = useTranslation('gui');
    const [mode, setMode] = useState<CommandMode>('form');
    const [group, setGroup] = useState('server');
    const [commandInput, setCommandInput] = useState('');
    const [loading, setLoading] = useState(false);
    const history = useUIStore((s) => s.commandHistoryMap[server.id]) || [];
    const pushHistory = useUIStore((s) => s.pushCommandHistory);
    const [highlightIdx, setHighlightIdx] = useState(-1);
    const [expandedId, setExpandedId] = useState<number | null>(null);
    const [armed, setArmed] = useState(false);
    const [selection, setSelection] = useState<{ name: string; values: Record<string, unknown> } | null>(null);
    const inputRef = useRef<HTMLInputElement>(null);
    const historyEndRef = useRef<HTMLDivElement>(null);
    const composeRef = useRef<HTMLDivElement>(null);
    const previousForm = useRef<string | undefined>(undefined);

    // 모듈 명령 + 켜진 익스텐션이 주는 명령
    const currentModule = modules.find((m) => m.name === server.module);
    const catalog = useCommandCatalog(
        window.api,
        server,
        withCommandAliases(currentModule?.commands?.fields, currentModule?.command_aliases),
    );
    const { commands } = catalog;
    const raw = mode === 'console';
    const syntax = readCommandLine(commandInput, raw ? [] : commands);
    const picked = selection && commands.find((cmd) => cmd.name === selection.name);
    const form = picked && selection ? { cmd: picked, values: selection.values } : null;
    const command = picked || (raw ? consoleCommand(commands, commandInput) : syntax.command);
    const canConsole = catalog.console ?? server.status === 'running';
    const ready = raw ? canConsole : (command?.ready ?? server.status === 'running');
    const cliLine =
        !raw && !form && command && !sensitiveCommand(command)
            ? commandCli(server.name, commandInput, commands)
            : null;
    const head = raw ? '' : commandInput.trim().split(/\s+/)[0].toLowerCase();
    const filteredHints = commands.filter(
        (cmd) => pluginCommand(cmd) === (group === 'plugin') && (matchesCommand(cmd, head) || cmd === syntax.command),
    );
    const changeLine = (text: string) => {
        setArmed(false);
        setCommandInput(text);
    };
    const changeMode = (next: CommandMode) => {
        setMode(next);
        setSelection(null);
        changeLine('');
    };
    // 첫 낱말을 치는 중인지 (뒤에 빈칸이 없다)
    const typingName = !!head && !/\s/.test(commandInput.trimStart());

    // 키보드로 명령을 고른 뒤 첫 칸으로, 양식을 닫으면 입력 줄로 돌아간다.
    const formName = form?.cmd.name;
    useEffect(() => {
        if (formName) {
            composeRef.current
                ?.querySelector<HTMLElement>('.cmd-form-field :is(input:not([type=hidden]), button)')
                ?.focus();
        } else if (previousForm.current) {
            inputRef.current?.focus();
        }
        previousForm.current = formName;
    }, [formName]);

    // 히스토리 추가 시 자동 스크롤
    useEffect(() => {
        if (history.length) historyEndRef.current?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' });
    }, [history]);

    // Tab 자동완성 & 방향키 힌트 탐색
    const handleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
        if (isImeKey(e)) return;
        if (!raw && !e.shiftKey && e.key === 'Tab') {
            if (!head || typingName) {
                if (head && filteredHints.length > 0) {
                    const idx = highlightIdx >= 0 && highlightIdx < filteredHints.length ? highlightIdx : 0;
                    if (filteredHints[idx].ready === false) return;
                    e.preventDefault();
                    pickCommand(filteredHints[idx]);
                    setHighlightIdx(-1);
                }
            } else if (syntax.suggestions?.kind === 'option') {
                // 칸을 치는 중이면 고를 값의 첫째로 채운다
                e.preventDefault();
                const v = syntax.suggestions.values[0];
                changeLine(
                    /\s$/.test(commandInput) ? `${commandInput}${v} ` : `${commandInput.replace(/\S+$/, '')}${v} `,
                );
            }
        } else if (!raw && e.key === 'ArrowDown') {
            e.preventDefault();
            setHighlightIdx((prev) => (prev + 1) % (filteredHints.length || 1));
        } else if (!raw && e.key === 'ArrowUp') {
            e.preventDefault();
            setHighlightIdx((prev) => (prev <= 0 ? filteredHints.length - 1 : prev - 1));
        } else if (e.key === 'Enter') {
            if (!raw && typingName && highlightIdx >= 0 && !syntax.command && filteredHints[highlightIdx]) {
                pickCommand(filteredHints[highlightIdx]);
            } else handleExecuteCommand();
        }
    };

    // 입력 변경 시 첫 번째 매칭 항목을 자동 하이라이트
    useEffect(() => {
        setHighlightIdx(commandInput.trim() && filteredHints.length > 0 ? 0 : -1);
    }, [commandInput, filteredHints.length]);

    const pickCommand = (cmd: CommandField) => {
        if (cmd.ready === false || loading) return;
        changeMode('form');
        if (cmd.inputs?.length) {
            setSelection({ name: cmd.name, values: commandDefaults(cmd.inputs) });
        } else {
            changeLine(cmd.name + ' ');
            inputRef.current?.focus();
        }
    };
    const formMissing = form ? missingInputs(form.cmd.inputs, form.values) : [];
    const body: CommandRequest = form
        ? { mode: 'form', command: form.cmd.name, args: commandArgs(form.cmd.inputs, form.values) }
        : { command: commandInput.trim(), mode };
    const display = commandDisplay(command, body.command, body.args, raw);
    const disabled = loading || !ready || !body.command || !!formMissing.length;

    const handleExecuteCommand = async () => {
        if (disabled) return;
        if (command?.risk === 'danger' && !armed) {
            setArmed(true);
            return;
        }
        setArmed(false);
        setLoading(true);
        try {
            const result = await window.api
                .executeCommand(server.id, body)
                .catch(() => ({ success: false, sensitive: true }));
            const entry = commandEntry(result, t, command, body);
            pushHistory(server.id, entry);
            if (entry.ok || entry.hidden) setSelection(null);
        } finally {
            setLoading(false);
            if (!form) {
                changeLine('');
                inputRef.current?.focus();
            }
        }
    };

    return (
        <div className="cmd-runner">
            {/* ── 왼쪽: 명령 목록 + 입력 ── */}
            <section className="cmd-panel cmd-main">
                <header className="cmd-panel-head">
                    <Icon name="command" size="sm" />
                    <h3>{t('command_modal.command_label')}</h3>
                    <CatalogTools
                        group={group}
                        onGroup={(value) => {
                            setGroup(value);
                            changeMode('form');
                        }}
                        refreshing={catalog.refreshing}
                        refresh={() => {
                            setArmed(false);
                            setSelection(null);
                            catalog.refresh();
                        }}
                    />
                </header>

                {group === 'plugin' && <PluginStatus components={catalog.components} />}
                <div className="cmd-list" role="listbox" aria-label={t('command_modal.command_label')}>
                    {filteredHints.length > 0 ? (
                        filteredHints.map((cmd, idx) => {
                            const text = commandText(t, server.module, cmd);
                            return (
                                <div
                                    key={cmd.name}
                                    role="option"
                                    aria-selected={idx === highlightIdx}
                                    aria-disabled={cmd.ready === false || loading}
                                    tabIndex={idx === Math.max(highlightIdx, 0) ? 0 : -1}
                                    onKeyDown={(e) => {
                                        if (e.key === 'Enter' || e.key === ' ') {
                                            e.preventDefault();
                                            pickCommand(cmd);
                                        }
                                        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                                            e.preventDefault();
                                            const next =
                                                (idx + (e.key === 'ArrowDown' ? 1 : -1) + filteredHints.length) %
                                                filteredHints.length;
                                            setHighlightIdx(next);
                                            (e.currentTarget.parentElement?.children[next] as HTMLElement)?.focus();
                                        }
                                    }}
                                    className={clsx('cmd-item', { active: idx === highlightIdx })}
                                    onMouseDown={(e) => e.preventDefault()}
                                    onClick={() => pickCommand(cmd)}
                                    data-tooltip={cmd.name}
                                >
                                    <span className="cmd-item-title">
                                        <span className="cmd-item-name">{text.label}</span>
                                        <small>{[cmd.name, ...(cmd.aliases || [])].join(' · ')}</small>
                                    </span>
                                    {cmd.ready === false ? (
                                        <span className="cmd-unavailable">{unavailableText(cmd.reason, t)}</span>
                                    ) : (
                                        text.description && <span className="cmd-item-desc">{text.description}</span>
                                    )}
                                    {cmd.group && (
                                        <span className="cmd-source" data-tooltip={cmd.group}>
                                            <Icon name="extension" size="xs" /> {cmd.group}
                                        </span>
                                    )}
                                    {cmd.source === 'extension' && (
                                        <span className="cmd-source" data-tooltip={cmd.extension}>
                                            <Icon name="extension" size="xs" /> {cmd.extension}
                                        </span>
                                    )}
                                    {cmd.risk && cmd.risk !== 'safe' && (
                                        <span className={clsx('cmd-risk', `risk-${cmd.risk}`)}>
                                            {t(`shell.risk_${cmd.risk}`)}
                                        </span>
                                    )}
                                </div>
                            );
                        })
                    ) : (
                        <p className="cmd-empty">
                            {commandInput.trim() ? t('command_modal.no_match') : t('command_modal.type_to_filter')}
                        </p>
                    )}
                </div>

                {/* 입력줄 (항상 아래 고정). 칸이 있는 입력 창이 열리면 그 자리에 뜬다 */}
                <div className="cmd-compose" ref={composeRef}>
                    {armed && (
                        <div className="notice tone-stop risk-confirm" role="alert">
                            <Icon name="alertTriangle" size="sm" />
                            <span className="risk-confirm-text">{t('shell.risk_confirm', { command: display })}</span>
                            <button
                                type="button"
                                className="btn btn-danger btn-sm"
                                disabled={disabled}
                                onClick={handleExecuteCommand}
                            >
                                {t('shell.risk_run')}
                            </button>
                            <button type="button" className="btn btn-ghost btn-sm" onClick={() => setArmed(false)}>
                                {t('common:cancel', { defaultValue: '취소' })}
                            </button>
                        </div>
                    )}
                    {form ? (
                        <CommandForm
                            form={form}
                            moduleName={server.module}
                            missing={formMissing}
                            loading={loading || !ready}
                            onChange={(name, value) => {
                                setArmed(false);
                                setSelection((f) => (f ? { ...f, values: { ...f.values, [name]: value } } : f));
                            }}
                            onSubmit={handleExecuteCommand}
                            onClose={() => {
                                setSelection(null);
                                setArmed(false);
                            }}
                        />
                    ) : (
                        <div className="cmd-input">
                            <CommandModePicker mode={mode} onChange={changeMode} enabled={canConsole} busy={loading} />
                            <CommandLineField
                                state={syntax}
                                inputRef={inputRef}
                                type={sensitiveCommand(command) ? 'password' : 'text'}
                                className="cmd-field"
                                value={commandInput}
                                onChange={(e) => changeLine(e.target.value)}
                                onKeyDown={handleKeyDown}
                                placeholder={t(raw ? 'console.input_placeholder' : 'command_modal.search')}
                                aria-label={t('command_modal.command_label')}
                                autoComplete="off"
                                spellCheck={false}
                                disabled={loading}
                            />
                            {!raw && <kbd className="cmd-tab-hint">Tab {t('command_modal.autocomplete')}</kbd>}
                            <button
                                type="button"
                                className="term-send"
                                onClick={handleExecuteCommand}
                                disabled={disabled}
                                data-tooltip={t('command_modal.execute')}
                                aria-label={t('command_modal.execute')}
                            >
                                <Icon name={loading ? 'loader' : 'arrowUp'} size="sm" />
                            </button>
                        </div>
                    )}
                    {!raw && !form && commands.length > 0 && (
                        <CommandLineHelp
                            text={commandInput}
                            state={syntax}
                            moduleName={server.module}
                            onPick={(v) => {
                                changeLine(v);
                                inputRef.current?.focus();
                            }}
                        />
                    )}
                    {!form && cliLine && <CliText line={cliLine} />}
                </div>
            </section>

            {/* ── 오른쪽: 실행 기록 ── */}
            <section className="cmd-panel cmd-history">
                <header className="cmd-panel-head">
                    <Icon name="clock" size="sm" />
                    <h3>{t('command_modal.history')}</h3>
                </header>
                <div className="cmd-history-list" aria-live="polite" aria-relevant="additions">
                    {history.length === 0 && <p className="cmd-empty">{t('command_modal.no_history')}</p>}
                    {history.map((entry) => {
                        const expanded = expandedId === entry.id;
                        const outcome = entry.outcome || (entry.status === 'success' ? 'sent' : 'failed');
                        const tone = outcomeTone(outcome);
                        return (
                            <div key={entry.id} className={clsx('cmd-entry', { expanded })}>
                                <button
                                    type="button"
                                    className="cmd-entry-head"
                                    aria-expanded={expanded}
                                    onClick={() => setExpandedId((prev) => (prev === entry.id ? null : entry.id))}
                                    data-tooltip={t('command_modal.click_to_expand')}
                                >
                                    <span className={clsx('status-chip-dot', `tone-${tone}`)} aria-hidden="true" />
                                    <code className="cmd-entry-cmd">{entry.command}</code>
                                    {entry.via && <span className="cmd-entry-via">{entry.via}</span>}
                                    <span className={clsx('cmd-entry-status', `tone-${tone}`)}>
                                        {outcomeText(outcome, t)}
                                    </span>
                                    <span className="cmd-entry-time">{entry.time}</span>
                                </button>
                                {entry.output && !expanded && <CommandOutput output={entry.output} />}
                                {entry.status === 'failure' &&
                                    !expanded &&
                                    entry.message &&
                                    entry.message !== outcomeText(outcome, t) && (
                                        <pre className="cmd-entry-out">{entry.message}</pre>
                                    )}
                                {entry.reply && !expanded && <pre className="cmd-entry-out">{entry.reply}</pre>}
                                {expanded && (entry.message || entry.detail) && (
                                    <pre className="cmd-entry-out">{entry.detail || entry.message}</pre>
                                )}
                            </div>
                        );
                    })}
                    <div ref={historyEndRef} />
                </div>
            </section>
        </div>
    );
}

interface CommandFormProps {
    form: { cmd: CommandField; values: Record<string, unknown> };
    moduleName: string;
    /** 비어 있는 필수 칸 */
    missing: CommandInput[];
    loading: boolean;
    onChange: (name: string, value: unknown) => void;
    onSubmit: () => void;
    onClose: () => void;
}

/** API로 요청하는 명령의 입력 창: 모듈이 알려 준 칸(type·options·min·max·required)대로 그린다 */
function CommandForm({ form, moduleName, missing, loading, onChange, onSubmit, onClose }: CommandFormProps) {
    const { t } = useTranslation('gui');
    const { cmd } = form;
    const title = commandText(t, moduleName, cmd);
    const labelOf = (input: CommandInput) => commandInputLabel(t, moduleName, cmd.name, input);
    return (
        <form
            className="cmd-form"
            aria-label={title.label}
            onSubmit={(e) => {
                e.preventDefault();
                onSubmit();
            }}
        >
            <header className="cmd-form-head">
                <strong>{title.label}</strong>
                {title.description && <span className="cmd-form-desc">{title.description}</span>}
            </header>
            {(cmd.inputs || []).map((input) => {
                const id = `cmd-form-${input.name}`;
                const label = labelOf(input);
                const secret = sensitiveInput(cmd, input);
                const value = form.values[input.name];
                const placeholder = t(`mod_${moduleName}:commands.${cmd.name}.inputs.${input.name}.placeholder`, {
                    defaultValue: input.placeholder || '',
                });
                return (
                    <div className="cmd-form-field" key={input.name}>
                        <label htmlFor={id}>
                            {label}
                            {input.required && input.default == null && (
                                <span className="cmd-form-req" aria-hidden="true">
                                    {' '}
                                    *
                                </span>
                            )}
                        </label>
                        {input.type === 'boolean' ? (
                            <SabaToggle
                                id={id}
                                checked={value === true || value === 'true'}
                                onChange={(on) => onChange(input.name, on)}
                            />
                        ) : !secret && input.options?.length ? (
                            <CustomDropdown
                                id={id}
                                ariaLabel={label}
                                value={value == null ? '' : String(value)}
                                placeholder={placeholder || undefined}
                                options={[
                                    ...(input.required ? [] : [{ value: '', label: '—' }]),
                                    ...input.options.map((o) => ({ value: o, label: o })),
                                ]}
                                onChange={(v) => onChange(input.name, v)}
                            />
                        ) : (
                            <input
                                id={id}
                                className="input"
                                {...commandInputProps(input, secret)}
                                aria-required={!!input.required && input.default == null}
                                value={value == null ? '' : String(value)}
                                placeholder={placeholder || undefined}
                                onChange={(e) => onChange(input.name, e.target.value)}
                            />
                        )}
                        {!secret && <CommandInputHint input={input} />}
                    </div>
                );
            })}
            {missing.length > 0 && <p className="cmd-form-hint">{t('command_syntax.fill', { label: labelOf(missing[0]) })}</p>}
            <div className="cmd-form-actions">
                <button type="button" className="btn btn-ghost btn-sm" onClick={onClose}>
                    {t('common:close')}
                </button>
                <button type="submit" className="btn btn-primary btn-sm" disabled={loading || missing.length > 0}>
                    {t('command_modal.execute')}
                </button>
            </div>
        </form>
    );
}

export default CommandModal;
