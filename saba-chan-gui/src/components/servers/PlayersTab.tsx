import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { type Server, useServerStore } from '../../stores/useServerStore';
import { useUIStore } from '../../stores/useUIStore';
import type { CommandInput, ModuleInfo, PlayerList } from '../../types/daemon';
import { useCommandCatalog } from '../../hooks/useInstanceCommands';
import { commandDisplay, sensitiveInput } from '../../utils/commandRisk';
import { commandEntry, unavailableText } from '../../utils/commandReply';
import { commandArgs, commandInputProps, missingInputs } from '../../utils/commandSyntax';
import { safeShowToast } from '../../utils/helpers';
import { commandInputLabel, playerRoster } from '../../utils/serverView';
import { Avatar } from '../discord/Avatar';
import { Icon } from '../Icon';
import { SabaToggle } from '../ui/SabaUI';
import { Segmented } from '../ui/StatusChip';
import { failed } from '../../utils/apiResult';

/** 이 모듈이 플레이어 목록(`[[lists]]`)이나 접속자 조회를 제공하는가 */
export const playerListsAvailable = (moduleData?: ModuleInfo | null) =>
    !!moduleData?.lists?.length || !!moduleData?.functions?.includes('players');

/**
 * 플레이어 탭: 모듈이 선언한 목록(화이트리스트·관리자·밴 등)의 지금 명단.
 * 명단은 데몬이 읽어 주고(GET …/lists), 넣기·빼기는 모듈이 그 목록에 붙인 명령을 그대로 보낸다.
 */
export function PlayersTab({ server, moduleData }: { server: Server; moduleData?: ModuleInfo | null }) {
    const { t, i18n } = useTranslation('gui');
    const [lists, setLists] = useState<PlayerList[] | null>(null);
    const [error, setError] = useState('');
    const [activeId, setActiveId] = useState('');
    const [values, setValues] = useState<Record<string, string>>({});
    const [busy, setBusy] = useState(false);
    const hasLists = !!moduleData?.lists?.length;
    const catalog = useCommandCatalog(window.api, hasLists ? server : null, moduleData?.commands?.fields || []);
    const [roster, setRoster] = useState<ReturnType<typeof playerRoster> | null>(null);
    const [asked, setAsked] = useState(0);
    const [pending, setPending] = useState<{ name: string; args: Record<string, unknown> } | null>(null);
    const online = new Set(roster?.players.map((p) => p.name?.toLowerCase()));
    const alert = roster?.incomplete && (
        <p className="dc-card-desc" role="status">
            {t('players.names_unavailable', { count: roster.online })}
        </p>
    );
    const alive = useRef(true);
    useEffect(() => {
        alive.current = true;
        return () => {
            alive.current = false;
        };
    }, []);

    const load = useCallback(async () => {
        if (!hasLists) return setLists([]);
        const res = await window.api.instanceLists(server.id);
        if (!alive.current) return;
        if (Array.isArray(res?.lists)) {
            setLists(res.lists);
            setError('');
        } else {
            setError(res?.error || res?.message || res?.error_code || '-');
        }
    }, [server.id, hasLists]);
    // biome-ignore lint/correctness/useExhaustiveDependencies: 서버가 켜지고 꺼지면 넣기·빼기 가능 여부가 달라진다
    useEffect(() => {
        load();
    }, [load, server.status]);
    // 탭을 열거나 사용자가 새로 고침을 요청할 때 한 번만 게임에 묻는다.
    // biome-ignore lint/correctness/useExhaustiveDependencies: asked는 사용자가 누른 새로 고침 요청이다.
    useEffect(() => {
        setRoster(null);
        if (server.status !== 'running' || !window.api.instancePlayers) return;
        let current = true;
        window.api.instancePlayers(server.id).then((res) => {
            if (current && !failed(res) && (Array.isArray(res?.players) || Number.isInteger(res?.online))) {
                setRoster(playerRoster(res));
            }
        });
        return () => {
            current = false;
        };
    }, [server.id, server.status, asked]);

    if (!lists) {
        return (
            <section className="dc-card" aria-label={t('players.title')}>
                <div className="dc-card-head">
                    <h2>{t('players.title')}</h2>
                </div>
                {error && (
                    <div className="notice tone-warn" role="alert">
                        {t('players.load_failed', { error })}
                    </div>
                )}
            </section>
        );
    }
    const active = lists.find((l) => l.id === activeId) || lists[0];
    const refresh = server.status === 'running' && (
        <button
            type="button"
            className="icon-btn"
            aria-label={t('players.refresh')}
            onClick={() => setAsked((n) => n + 1)}
        >
            <Icon name="refresh" size="sm" />
        </button>
    );
    if (!active) {
        return (
            <section className="dc-card players-card" aria-label={t('players.title')}>
                <div className="dc-card-head">
                    <h2>
                        {t('players.title')} {roster?.online}
                    </h2>
                    {refresh}
                </div>
                {alert}
                {roster?.players.length ? (
                    <ul className="dc-list">
                        {roster.players.map((p, i) => (
                            // biome-ignore lint/suspicious/noArrayIndexKey: 같은 이름으로 여러 명이 접속할 수 있다.
                            <li key={i} className="dc-list-row">
                                {p.name}
                            </li>
                        ))}
                    </ul>
                ) : (
                    !roster && (
                        <p className="muted">
                            {t(server.status === 'running' ? 'command_modal.unavailable' : 'players.stopped')}
                        </p>
                    )
                )}
            </section>
        );
    }

    const { commands } = catalog;
    const addCommand = commands.find((c) => c.name === active.add);
    const removeCommand = commands.find((c) => c.name === active.remove);
    const canAdd = active.editable && !busy && !!addCommand && addCommand.ready !== false;
    const canRemove = active.editable && !busy && !!removeCommand && removeCommand.ready !== false;
    const inputsOf = (name: string): CommandInput[] => commands.find((c) => c.name === name)?.inputs || [];
    const addInputs = inputsOf(active.add);
    const [nameInput, ...extraInputs] = addInputs;
    const setting = active.setting ? moduleData?.settings?.fields.find((f) => f.name === active.setting) : undefined;
    const enabled = setting ? (server.module_settings?.[setting.name] ?? setting.default) === true : false;

    const send = async (command: string, args: Record<string, unknown>, confirmed = false) => {
        const cmd = commands.find((c) => c.name === command);
        if (busy || !active.editable || !cmd || cmd.ready === false) return;
        if (cmd.risk === 'danger' && !confirmed) {
            setPending({ name: command, args });
            return;
        }
        setPending(null);
        setBusy(true);
        try {
            const body = { mode: 'form', command, args } as const;
            const res = await window.api
                .executeCommand(server.id, body)
                .catch(() => ({ success: false, sensitive: true }));
            const result = commandEntry(res, t, cmd, body);
            useUIStore.getState().pushCommandHistory(server.id, { ...result, via: t('players.title') });
            safeShowToast(
                result.notice,
                !result.ok ? 'error' : result.outcome === 'confirmed' ? 'success' : 'info',
                5000,
            );
            if (command === active.add && (result.ok || result.hidden)) setValues({});
            if (!result.ok || result.outcome === 'unchanged') return;
            await load();
            // 서버가 답한 뒤에 파일을 고치는 게임도 있어 명단 파일을 한 번 더 읽는다.
            setTimeout(() => alive.current && load(), 1500);
        } finally {
            if (alive.current) setBusy(false);
        }
    };
    const add = () => {
        if (!nameInput || !String(values[nameInput.name] || '').trim() || missingInputs(addInputs, values).length)
            return;
        send(active.add, commandArgs(addInputs, values));
    };
    const remove = (name: string) => {
        const first = inputsOf(active.remove)[0];
        if (first) send(active.remove, { [first.name]: name });
    };
    const toggle = async (next: boolean) => {
        if (!setting) return;
        setBusy(true);
        try {
            const res = await window.api.instanceUpdateSettings(server.id, { [setting.name]: next });
            if (failed(res)) {
                safeShowToast(t('players.setting_failed', { error: res?.error || '-' }), 'error', 5000);
                return;
            }
            useServerStore
                .getState()
                .setServers((prev) =>
                    prev.map((s) => (s.id === server.id ? { ...s, module_settings: { ...s.module_settings, [setting.name]: next } } : s)),
                );
            if (server.status === 'running' && setting.restart_required) safeShowToast(t('players.restart_to_apply'), 'info', 4000);
        } finally {
            if (alive.current) setBusy(false);
        }
    };

    const day = (iso?: string) => {
        const at = iso ? new Date(iso) : null;
        if (!at || Number.isNaN(at.getTime())) return '';
        return new Intl.DateTimeFormat(i18n.language, { month: 'long', day: 'numeric' }).format(at);
    };
    const subOf = (entry: PlayerList['entries'][number]) => {
        const date = day(entry.added);
        if (entry.note || active.danger) return [entry.note || t('players.no_reason'), date].filter(Boolean).join(' · ');
        return date ? t('players.added_on', { date }) : '';
    };
    const useLabel = t('players.use_list', { list: active.label });

    return (
        <section className="dc-card players-card" aria-label={t('players.title')}>
            <div className="dc-card-head">
                <h2>{t('players.title')}</h2>
                {refresh}
                {setting && (
                    <span className="players-use">
                        <SabaToggle checked={enabled} disabled={busy} aria-label={useLabel} onChange={toggle} />
                        <span className="muted">{useLabel}</span>
                    </span>
                )}
            </div>
            {alert}
            <p className="dc-card-desc">{t(active.editable ? 'players.desc' : 'players.desc_offline')}</p>
            <Segmented
                items={lists.map((l) => ({ id: l.id, label: `${l.label} ${l.entries.length}` }))}
                value={active.id}
                onChange={(id) => {
                    setActiveId(id);
                    setPending(null);
                    setValues({});
                }}
                ariaLabel={t('players.kinds')}
            />
            {active.editable &&
                [addCommand, removeCommand].map(
                    (cmd) =>
                        cmd?.ready === false && (
                            <p key={cmd.name} className="dc-card-desc">
                                {cmd.label || cmd.name} · {unavailableText(cmd.reason, t)}
                            </p>
                        ),
                )}
            {pending && (
                <div className="notice tone-stop risk-confirm" role="alert">
                    <span>
                        {t('shell.risk_confirm', {
                            command: commandDisplay(
                                commands.find((cmd) => cmd.name === pending.name),
                                pending.name,
                                pending.args,
                            ),
                        })}
                    </span>
                    <button
                        type="button"
                        className="btn btn-danger btn-sm"
                        onClick={() => send(pending.name, pending.args, true)}
                    >
                        {t('shell.risk_run')}
                    </button>
                    <button type="button" className="btn btn-ghost btn-sm" onClick={() => setPending(null)}>
                        {t('common:cancel')}
                    </button>
                </div>
            )}
            {nameInput && (
                <form
                    className="controllers-add players-add"
                    onChange={() => setPending(null)}
                    onSubmit={(e) => {
                        e.preventDefault();
                        add();
                    }}
                >
                    <input
                        {...commandInputProps(nameInput, addCommand && sensitiveInput(addCommand, nameInput))}
                        className="input"
                        value={values[nameInput.name] || ''}
                        maxLength={64}
                        disabled={!canAdd}
                        placeholder={t('players.name_placeholder')}
                        aria-label={t('players.name_placeholder')}
                        onChange={(e) => setValues((v) => ({ ...v, [nameInput.name]: e.target.value }))}
                    />
                    {extraInputs.map((input) => {
                        const label = commandInputLabel(t, server.module, active.add, input);
                        const shown = input.required ? label : t('players.optional', { label });
                        return (
                            <input
                                key={input.name}
                                {...commandInputProps(input, addCommand && sensitiveInput(addCommand, input))}
                                className="input players-extra"
                                value={values[input.name] || ''}
                                maxLength={200}
                                disabled={!canAdd}
                                placeholder={shown}
                                aria-label={shown}
                                onChange={(e) => setValues((v) => ({ ...v, [input.name]: e.target.value }))}
                            />
                        );
                    })}
                    <button
                        type="submit"
                        className={active.danger ? 'btn btn-danger btn-sm' : 'btn btn-primary btn-sm'}
                        disabled={!canAdd}
                    >
                        {active.danger ? (
                            active.label
                        ) : (
                            <>
                                <Icon name="plus" size="sm" />
                                {t('players.add')}
                            </>
                        )}
                    </button>
                </form>
            )}
            {active.entries.length === 0 ? (
                <p className="muted">{t('players.empty')}</p>
            ) : (
                <ul className="dc-list">
                    {active.entries.map((entry) => {
                        const sub = subOf(entry);
                        return (
                            <li key={entry.name} className="dc-list-row">
                                <Avatar name={entry.name} size={28} />
                                <span className="dc-list-text">
                                    <span className="dc-list-name">
                                        {entry.name}
                                        {online.has(entry.name.toLowerCase()) && (
                                            <span className="players-online" role="img" aria-label={t('players.online')} data-tooltip={t('players.online')} />
                                        )}
                                    </span>
                                    {sub && <span className="dc-list-sub">{sub}</span>}
                                </span>
                                <button
                                    type="button"
                                    className="icon-btn"
                                    disabled={!canRemove}
                                    aria-label={t('players.remove_named', { name: entry.name })}
                                    data-tooltip={t('players.remove_named', { name: entry.name })}
                                    onClick={() => remove(entry.name)}
                                >
                                    <Icon name="close" size="sm" />
                                </button>
                            </li>
                        );
                    })}
                </ul>
            )}
        </section>
    );
}
