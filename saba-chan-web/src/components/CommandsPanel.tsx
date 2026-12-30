import {
    CatalogTools,
    CommandInputHint,
    CommandLineField,
    CommandLineHelp,
    CommandModePicker,
    PluginStatus,
} from '@gui/components/ui/CommandLine';
import { commandEntry, unavailableText } from '@gui/utils/commandReply';
import {
    commandDisplay,
    consoleCommand,
    matchesCommand,
    pluginCommand,
    sensitiveCommand,
    sensitiveInput,
} from '@gui/utils/commandRisk';
import { applySuggestion, commandDefaults, commandInputProps, readCommandLine } from '@gui/utils/commandSyntax';
import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useApp } from '../store';
import { commandArgs, missingInputs, useCommands } from './commands';
import { Dropdown } from './Dropdown';
import { Icon } from './icons';
import { Button, Empty, Section, Sheet } from './ui';
import type { CommandInput as CommandInputSpec, CommandMode, CommandRequest, CommandOutcome } from '@gui/types/daemon';
import type { ApiBody, ServerPanelProps } from '../types';

type LocalCommand = ReturnType<typeof useCommands>['commands'][number];

/** 데몬이 정리한 결과의 필드 한 칸 */
interface OutputField {
    key: string;
    label: string;
    value: string;
}

/** 데몬이 정리한 명령 결과 (데몬 commands::output) */
interface CommandOutputData {
    text?: string;
    fields?: OutputField[];
    table?: { label?: string; columns: { key: string; label: string }[]; rows: string[][] };
}

/** 받은 결과 한 건 */
interface CommandResult {
    id: number;
    label: string;
    title: string;
    outcome: CommandOutcome;
    output: CommandOutputData | null;
    text: string;
}

/** 명령 입력 하나 (module.toml `[[commands.fields.inputs]]`) */
export function CommandInput({
    input,
    value,
    onChange,
    secret = input.type === 'password',
}: {
    input: CommandInputSpec;
    secret?: boolean;
    value: unknown;
    onChange: (value: unknown) => void;
}) {
    const label = `${input.label || input.name}${input.required ? ' *' : ''}`;
    if (input.type === 'boolean') {
        return (
            <label className="field field-row">
                <span>{label}</span>
                <input
                    type="checkbox"
                    className="switch"
                    checked={value === true || value === 'true'}
                    onChange={(e) => onChange(e.target.checked)}
                />
            </label>
        );
    }
    if (!secret && Array.isArray(input.options) && input.options.length) {
        return (
            <div className="field">
                <span>{label}</span>
                <Dropdown
                    ariaLabel={label}
                    value={String(value ?? '')}
                    onChange={onChange}
                    options={[
                        ...(input.required ? [] : [{ value: '', label: '—' }]),
                        ...input.options.map((o) => ({ value: String(o), label: String(o) })),
                    ]}
                />
            </div>
        );
    }
    return (
        <label className="field">
            <span>{label}</span>
            <input
                {...commandInputProps(input, secret)}
                aria-required={!!input.required && input.default == null}
                value={String(value ?? '')}
                placeholder={input.placeholder || ''}
                onChange={(e) => onChange(e.target.value)}
            />
            {!secret && <CommandInputHint input={input} />}
        </label>
    );
}

/** 결과 글자: 게임의 실제 응답(`data.response`, REST는 `data`)을 전송 안내(`message`)보다 먼저 보인다 */
export const resultText = (res: ApiBody | null | undefined) => {
    if (res?.sensitive) return '';
    const data = res?.data;
    const v = data?.response ?? data ?? res?.message ?? res?.text ?? res?.output ?? res?.result;
    if (v == null || v === '') return '';
    return typeof v === 'string' ? v : JSON.stringify(v);
};

/** 처음에 보이는 결과 줄 수. 넘으면 "N개 더 보기" (앱 명령 탭과 같다) */
const PREVIEW_ROWS = 8;

/** 데몬이 정리한 명령 결과 (`output`: { text } | { fields } | { table }, 데몬 commands::output) */
export function CommandOutput({ output }: { output: CommandOutputData }) {
    const { t: tg } = useTranslation('gui');
    const [all, setAll] = useState(false);
    if (typeof output.text === 'string') return <pre className="row-sub command-output">{output.text}</pre>;
    const table = output.table;
    const rows = output.fields || table?.rows || [];
    const shown = all ? rows : rows.slice(0, PREVIEW_ROWS);
    const more = rows.length - shown.length;
    return (
        <div className="row-sub command-result">
            {table?.label && (
                <div className="command-result-title">
                    {table.label} ({rows.length})
                </div>
            )}
            {output.fields && (
                <dl className="command-result-fields">
                    {(shown as OutputField[]).map((f) => (
                        <div key={f.key} className="command-result-field">
                            <dt>{f.label}</dt>
                            <dd>{f.value}</dd>
                        </div>
                    ))}
                </dl>
            )}
            {table && shown.length > 0 && (
                <div className="command-result-scroll">
                    <table className="command-result-table">
                        <thead>
                            <tr>
                                {table.columns.map((c) => (
                                    <th key={c.key}>{c.label}</th>
                                ))}
                            </tr>
                        </thead>
                        <tbody>
                            {(shown as string[][]).map((row, i) => (
                                // biome-ignore lint/suspicious/noArrayIndexKey: 서버가 준 순서 그대로인 결과 줄 (고유 키가 없다)
                                <tr key={i}>
                                    {row.map((cell, j) => (
                                        // biome-ignore lint/suspicious/noArrayIndexKey: 열 순서 고정
                                        <td key={j}>{cell}</td>
                                    ))}
                                </tr>
                            ))}
                        </tbody>
                    </table>
                </div>
            )}
            {more > 0 && (
                <button type="button" className="command-result-more" onClick={() => setAll(true)}>
                    {tg('command_modal.show_more', { count: more })}
                </button>
            )}
        </div>
    );
}

// 웹도 GUI와 같은 카탈로그, 결과 분류와 비밀값 처리 규칙을 쓴다.
export function CommandsPanel({ api, server, moduleData, running }: ServerPanelProps) {
    const { t } = useTranslation();
    const { t: tg } = useTranslation('gui');
    const toast = useApp((s) => s.toast);
    const ask = useApp((s) => s.ask);
    const catalog = useCommands(api, server, moduleData, t);
    const { commands } = catalog;
    const [group, setGroup] = useState('server');
    const [mode, setMode] = useState<CommandMode>('form');
    const [filter, setFilter] = useState('');
    const [opened, setOpened] = useState<string | null>(null);
    const [values, setValues] = useState<Record<string, unknown>>({});
    const [busy, setBusy] = useState(false);
    const [results, setResults] = useState<CommandResult[]>([]);
    const [line, setLine] = useState('');
    const lineRef = useRef<HTMLInputElement>(null);
    const raw = mode === 'console';
    const open = commands.find((c) => c.name === opened);
    const hasLine = catalog.hasCatalog || commands.some((c) => c.method === 'console');
    const canConsole = catalog.console ?? (running && hasLine);
    const syntax = readCommandLine(line, raw ? [] : commands);
    const command = raw ? consoleCommand(commands, line) : syntax.command;
    const ready = raw ? canConsole : (command?.ready ?? running);
    const q = filter.trim().toLowerCase();
    const shown = commands.filter((c) => pluginCommand(c) === (group === 'plugin') && matchesCommand(c, q));
    const close = () => {
        setOpened(null);
        setValues({});
    };
    const send = async (body: CommandRequest, cmd?: typeof command) => {
        if (busy || (body.mode === 'console' ? !canConsole : !(cmd?.ready ?? running))) return;
        setBusy(true);
        try {
            if (
                cmd?.risk === 'danger' &&
                !(await ask({
                    title: t('console.danger_title'),
                    message: t('console.danger_message', {
                        command: commandDisplay(cmd, body.command, body.args, body.mode === 'console'),
                    }),
                    danger: true,
                }))
            )
                return;
            const res: ApiBody = await api
                .executeCommand(server.id, body)
                .catch(() => ({ success: false, sensitive: true }));
            const result = commandEntry(res, tg, cmd, body);
            const label = result.command;
            const text = result.hidden
                ? ''
                : result.ok
                  ? result.reply || (res.outcome ? '' : resultText(res))
                  : result.message === result.title
                    ? ''
                    : result.message;
            const row = {
                id: result.id,
                label,
                title: result.title,
                outcome: result.outcome,
                output: result.output,
                text,
            };
            setResults((prev) => [row, ...prev].slice(0, 20));
            if (!result.ok) toast(result.notice, 'error');
            if (result.ok || result.hidden) {
                if (body.args) close();
                else setLine('');
            }
        } finally {
            setBusy(false);
        }
    };

    const run = (cmd: LocalCommand, given: Record<string, unknown>) =>
        send({ mode: 'form', command: cmd.name, args: commandArgs(cmd.inputs, given) }, cmd);

    const sendLine = () => {
        const text = line.trim();
        if (text && ready) send({ command: text, mode }, command);
    };

    const pick = (cmd: LocalCommand) => {
        if (cmd.inputs?.length) {
            setValues(commandDefaults(cmd.inputs));
            setOpened(cmd.name);
        } else run(cmd, {});
    };

    const missing = open ? missingInputs(open.inputs, values) : [];

    return (
        <div className="panel">
            {!running && <p className="banner banner-info">{tg('shell.commands_offline')}</p>}
            <CatalogTools group={group} onGroup={setGroup} refresh={catalog.refresh} refreshing={catalog.refreshing} />
            {group === 'plugin' && <PluginStatus components={catalog.components} />}
            {hasLine && (
                <form
                    className="command-line"
                    onSubmit={(e) => {
                        e.preventDefault();
                        sendLine();
                    }}
                >
                    <div className="console-input">
                        <CommandModePicker
                            mode={mode}
                            enabled={canConsole}
                            busy={busy}
                            onChange={(value) => {
                                setLine('');
                                setMode(value);
                            }}
                        />
                        <span className="command-line-box">
                            <CommandLineField
                                state={syntax}
                                type={sensitiveCommand(command) ? 'password' : 'text'}
                                inputRef={lineRef}
                                value={line}
                                onChange={(e) => setLine(e.target.value)}
                                onKeyDown={(e) => {
                                    // Tab: 이어 칠 이름이나 고를 값의 첫째로 채운다
                                    if (!raw && !e.shiftKey && e.key === 'Tab' && syntax.suggestions) {
                                        e.preventDefault();
                                        setLine(applySuggestion(line, syntax, syntax.suggestions.values[0]));
                                    }
                                }}
                                placeholder={tg(
                                    raw ? 'console.input_placeholder' : 'command_modal.command_placeholder',
                                )}
                                aria-label={tg('command_modal.command_label')}
                                autoCapitalize="off"
                                autoCorrect="off"
                                autoComplete="off"
                                spellCheck={false}
                                enterKeyHint="send"
                                disabled={busy}
                            />
                        </span>
                        <Button tone="accent" type="submit" busy={busy} disabled={!ready || !line.trim()}>
                            {t('console.send')}
                        </Button>
                    </div>
                    {!raw && (
                        <CommandLineHelp
                            text={line}
                            state={syntax}
                            moduleName={server.module}
                            onPick={(v) => {
                                setLine(v);
                                lineRef.current?.focus();
                            }}
                        />
                    )}
                </form>
            )}
            {commands.length > 0 && (
                <input
                    className="search"
                    type="search"
                    value={filter}
                    placeholder={tg('command_modal.search')}
                    aria-label={tg('command_modal.search')}
                    onChange={(e) => setFilter(e.target.value)}
                />
            )}
            {shown.length === 0 ? (
                <Empty>{tg('maintenance.command_none')}</Empty>
            ) : (
                <ul className="command-grid">
                    {shown.map((c) => (
                        <li key={c.name}>
                            <button
                                type="button"
                                className={c.risk === 'danger' ? 'command-card danger' : 'command-card'}
                                disabled={!(c.ready ?? running) || busy}
                                onClick={() => pick(c)}
                            >
                                <span className="command-name">
                                    {c.label}
                                    {c.risk === 'caution' && (
                                        <em className="tag tag-caution">{tg('shell.risk_caution')}</em>
                                    )}
                                    {c.risk === 'danger' && (
                                        <em className="tag tag-danger">{tg('maintenance.command_danger_chip')}</em>
                                    )}
                                </span>
                                <span className="command-inputs">
                                    {[c.name, ...(c.aliases || []), c.group || c.extension].filter(Boolean).join(' · ')}
                                </span>
                                {c.ready === false ? (
                                    <span className="command-desc">{unavailableText(c.reason, tg)}</span>
                                ) : (
                                    c.description && <span className="command-desc">{c.description}</span>
                                )}
                                {(c.inputs?.length ?? 0) > 0 && (
                                    <span className="command-inputs">
                                        {c.inputs?.map((i) => i.label || i.name).join(' · ')}
                                    </span>
                                )}
                            </button>
                        </li>
                    ))}
                </ul>
            )}
            {results.length > 0 && (
                <Section title={t('commands.results')}>
                    <ul className="rows" aria-live="polite" aria-relevant="additions">
                        {results.map((r) => (
                            <li key={r.id} className="row">
                                <div className="row-main">
                                    <div className="row-title">
                                        <Icon
                                            name={r.outcome === 'confirmed' ? 'checkCircle' : 'alertCircle'}
                                            size={16}
                                        />
                                        <span>{r.label}</span> <span className="tag">{r.title}</span>
                                    </div>
                                    {r.output ? (
                                        <CommandOutput output={r.output} />
                                    ) : (
                                        r.text && <pre className="row-sub command-output">{r.text}</pre>
                                    )}
                                </div>
                            </li>
                        ))}
                    </ul>
                </Section>
            )}
            {open && (
                <Sheet title={open.label} onClose={close}>
                    <form
                        className="form"
                        onSubmit={(e) => {
                            e.preventDefault();
                            run(open, values);
                        }}
                    >
                        {open.description && <p className="hint">{open.description}</p>}
                        {(open.inputs ?? []).map((input) => (
                            <CommandInput
                                key={input.name}
                                input={input}
                                secret={sensitiveInput(open, input)}
                                value={values[input.name] ?? ''}
                                onChange={(v) => setValues((prev) => ({ ...prev, [input.name]: v }))}
                            />
                        ))}
                        <Button
                            tone={open.risk === 'danger' ? 'danger' : 'accent'}
                            type="submit"
                            busy={busy}
                            disabled={open.ready === false || missing.length > 0}
                        >
                            {t('commands.run')}
                        </Button>
                    </form>
                </Sheet>
            )}
        </div>
    );
}
