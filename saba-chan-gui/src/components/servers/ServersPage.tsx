import clsx from 'clsx';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useShallow } from 'zustand/react/shallow';
import type { useDragReorder } from '../../hooks/useDragReorder';
import { useSwapAnimation } from '../../hooks/useSwapAnimation';
import { useWindowAtLeast } from '../../hooks/useWindowAtLeast';
import { InstanceMaintenance } from '../../hooks/useInstanceMaintenance';
import { type Server, useServerStore } from '../../stores/useServerStore';
import { unsavedServerIds, useServerSettingsStore } from '../../stores/useServerSettingsStore';
import { useSettingsStore } from '../../stores/useSettingsStore';
import { useUIStore } from '../../stores/useUIStore';
import type { ModuleInfo } from '../../types/daemon';
import { failedModuleName, failedModuleReason } from '../../utils/failedModules';
import { branchParentOf } from '../../utils/serverView';
import { Icon } from '../Icon';
import { Disclosure } from '../ui/Disclosure';
import { LinkedText } from '../ui/ScreenLink';
import { SabaArt } from '../ui/SabaArt';
import { FloatingMonitor, MONITOR_SIDE_MIN_WIDTH, monitorPlacement, SystemMonitor } from '../monitor/SystemMonitor';
import { useDaemonTarget } from '../shell/DaemonSwitcher';
import { OtherDaemons } from '../shell/OtherDaemons';
import { BranchServerDialog } from './BranchServerDialog';
import { DaemonDownNotice, DaemonDownState, daemonDown } from './DaemonDown';
import { FirstRunGuide } from '../guides/FirstRunGuide';
import { GuideCard } from '../guides/GuideCard';
import { useGuideStore } from '../guides/guides';
import { OnboardingCard } from './OnboardingCard';
import type { ServerConsoleProps } from './ServerDetail';
import { ServerDetail } from './ServerDetail';
import { ServerRow } from './ServerRow';

/** 이 너비보다 좁으면 목록/상세를 한 열로 (gui-design-reference §3) */
export const SINGLE_COLUMN_MAX_WIDTH = 900;
const SEARCH_MIN_SERVERS = 6;
const COLLAPSED_KEY = 'saba-branches-collapsed';

function readCollapsed(): string[] {
    try {
        const saved = JSON.parse(localStorage.getItem(COLLAPSED_KEY) || '[]');
        return Array.isArray(saved) ? saved.filter((id): id is string => typeof id === 'string') : [];
    } catch {
        return [];
    }
}

interface ServersPageProps {
    servers: Server[];
    modules: ModuleInfo[];
    onAddServer: () => void;
    drag: ReturnType<typeof useDragReorder>;
    consoleProps: ServerConsoleProps;
}

/**
 * 서버 페이지: 왼쪽 목록 + 오른쪽 상세 (master-detail).
 */
export function ServersPage({
    servers,
    modules,
    onAddServer,
    drag,
    consoleProps,
}: ServersPageProps) {
    const { t, i18n } = useTranslation('gui');
    const failedModules = useServerStore((st) => st.failedModules) || [];
    const onStart = useServerStore((st) => st.startServer);
    const onStop = useServerStore((st) => st.stopServer);
    const onRestart = useServerStore((st) => st.restartServer);
    const onDelete = useServerStore((st) => st.deleteServer);
    // 브랜치 서버 만들기: 만들기 요청을 그대로 데몬에 보낸다 (성공하면 true)
    const onCreateBranch = useServerStore((st) => st.addServer);
    // 저장하지 않은 설정이 남은 서버 (줄의 경고 표시)
    const unsavedIds = useServerSettingsStore(useShallow((st) => unsavedServerIds(st, modules)));
    const singleColumn = !useWindowAtLeast(SINGLE_COLUMN_MAX_WIDTH);
    const monitorWide = useWindowAtLeast(MONITOR_SIDE_MIN_WIDTH);
    const monitorOpen = useSettingsStore((s) => s.systemMonitorExpanded);
    const monitorMode = useSettingsStore((s) => s.systemMonitorMode);
    const monitorAt = monitorPlacement(monitorMode, monitorOpen, monitorWide);
    // 합쳐 보기 (G1c): 다른 데몬의 서버를 목록 아래에 데몬별로
    const unified = useSettingsStore((s) => s.daemonView) === 'unified';
    const daemonTarget = useDaemonTarget();
    const selectedId = useUIStore((s) => s.activeServerId);
    const setSelectedId = useUIStore((s) => s.setActiveServerId);
    const isDaemonDown = useUIStore((s) => daemonDown(s.backgroundDaemonStatus));
    const [query, setQuery] = useState('');
    const [showDetailNarrow, setShowDetailNarrow] = useState(false);
    // 브랜치 서버: 만들기 창을 연 상위 서버, 브랜치를 접어 둔 상위 서버 (이 PC에서 본 대로 기억한다)
    const [branchFrom, setBranchFrom] = useState<Server | null>(null);
    const [collapsed, setCollapsed] = useState<string[]>(readCollapsed);
    const toggleBranches = (id: string) =>
        setCollapsed((prev) => {
            const next = prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id];
            try {
                localStorage.setItem(COLLAPSED_KEY, JSON.stringify(next));
            } catch {
                // 기억하지 못해도 접기는 된다
            }
            return next;
        });
    // 바깥에서 연 서버는 좁은 창에서도 상세로
    const revealServerCount = useUIStore((s) => s.revealServerCount);
    useEffect(() => {
        if (revealServerCount > 0) setShowDetailNarrow(true);
    }, [revealServerCount]);

    // 처음 시작하기: 서버 수·켜진 서버 수가 바뀌면 다음 할 일을 다시 묻는다 (첫 시작·디스코드 연결을 반영)
    const runningCount = servers.filter((s) => s.status === 'running').length;
    const activeTab = useUIStore((s) => s.activeTab);
    // biome-ignore lint/correctness/useExhaustiveDependencies: 서버 수·켜진 수가 바뀔 때 다시 묻는 것이 목적이다
    useEffect(() => {
        if (activeTab === 'servers') useGuideStore.getState().refreshOnboarding();
    }, [servers.length, runningCount, activeTab]);
    // 가이드 카드: 완료(서버·모듈·켜짐)와 언어가 바뀌면 다시 묻는다
    // biome-ignore lint/correctness/useExhaustiveDependencies: 바뀔 때 다시 묻는 것이 목적이다
    useEffect(() => {
        if (activeTab === 'servers') useGuideStore.getState().refreshGuides();
    }, [servers.length, runningCount, modules.length, activeTab, i18n.language]);
    const guideStep = useGuideStore((s) => s.step);
    // 가이드를 연 채(갈림길 등) 다른 곳에서 서버가 생기면 가이드를 접는다 (모듈 받기는 원래 하던 곳으로 이어 가므로 둔다)
    const serverCount = useRef(servers.length);
    useEffect(() => {
        const grew = servers.length > serverCount.current;
        serverCount.current = servers.length;
        const step = useGuideStore.getState().step;
        if (grew && step && step !== 'modules') useGuideStore.getState().setStep(null);
    }, [servers.length]);
    const firstRunClosed = useSettingsStore((s) => s.closedGuides.includes('firstRun'));
    const settingsReady = useSettingsStore((s) => s.settingsReady);
    const discordDone = useGuideStore((s) => s.onboarding?.steps.find((x) => x.id === 'discord')?.done);

    // 선택이 비었거나 사라졌으면 첫 서버를 고른다 (가이드가 서버를 고르게 하는 동안은 비워 둔다)
    const guidePick = useGuideStore((s) => s.active?.pick === 'server');
    useEffect(() => {
        if (servers.length === 0 || guidePick) return;
        if (!servers.some((s) => s.id === selectedId)) setSelectedId(servers[0].id);
    }, [servers, selectedId, setSelectedId, guidePick]);
    // 고르는 동안은 검색어를 비운다 (검색창은 짚은 자리 밖이라 고칠 수 없다)
    useEffect(() => {
        if (guidePick) setQuery('');
    }, [guidePick]);

    const moduleOf = useMemo(() => {
        const map = Object.fromEntries(modules.map((m) => [m.name, m]));
        return (name: string): ModuleInfo | undefined => map[name];
    }, [modules]);

    // 접어 둔 상위 서버의 브랜치는 감춘다 (찾는 중에는 맞는 서버를 모두 보인다)
    const visible = query.trim()
        ? servers.filter((s) => `${s.name} ${s.module}`.toLowerCase().includes(query.trim().toLowerCase()))
        : servers.filter((s) => !collapsed.includes(branchParentOf(s, servers)?.id ?? ''));
    const branchesOf = (id: string) => servers.filter((s) => branchParentOf(s, servers)?.id === id);
    const selected = servers.find((s) => s.id === selectedId) || null;
    // 다른 서버를 고르면 상세가 살짝 떠오르며 바뀐다
    const detailRef = useSwapAnimation(selectedId);

    // 데몬이 꺼져 있으면 목록이 비어 보여도 서버가 없는 게 아니다
    if (servers.length === 0 && isDaemonDown) return <DaemonDownState />;

    // 가이드를 열었거나, 서버가 없고 처음 시작하기를 닫지 않았으면 가이드 화면
    if (guideStep) return <FirstRunGuide step={guideStep} />;
    if (servers.length === 0 && settingsReady && !firstRunClosed) {
        return <FirstRunGuide step={discordDone ? 'fork' : 'welcome'} />;
    }

    if (servers.length === 0) {
        return (
            <div className={clsx('page page-empty', { 'with-other-daemons': unified })}>
                <div className="empty-state">
                    <SabaArt kind="cleaning" size={280} />
                    <h2>{t('shell.empty_title')}</h2>
                    <p>{t('shell.empty_body')}</p>
                    {modules.length === 0 && (
                        // 모듈이 하나도 없으면 서버를 만들 수 없다: 모듈을 받는 사바 스토리지로 안내한다
                        <p className="empty-no-modules">
                            <LinkedText i18nKey="shell.empty_no_modules" to="settings/sabaStorage/modules" />
                        </p>
                    )}
                    <button type="button" data-spot="server.add" className="btn btn-primary btn-lg" onClick={onAddServer}>
                        <Icon name="plus" size="sm" /> {t('shell.add_server')}
                    </button>
                </div>
                <OnboardingCard />
                <GuideCard />
                {/* 고른 데몬에 서버가 없어도 다른 데몬의 서버는 보인다 */}
                {unified && daemonTarget !== undefined && <OtherDaemons currentTarget={daemonTarget} />}
            </div>
        );
    }

    const listHidden = singleColumn && showDetailNarrow && selected;
    const detailHidden = singleColumn && !showDetailNarrow;

    return (
        <div className={clsx('page servers-page', { 'single-column': singleColumn })}>
            {servers.map((server) => (
                <InstanceMaintenance key={server.id || server.name} server={server} />
            ))}
            {!listHidden && (
                <aside className="server-list-pane" aria-label={t('shell.nav_servers')}>
                    <div className="server-list-head">
                        <button type="button" data-spot="server.add" className="btn btn-primary btn-block" onClick={onAddServer}>
                            <Icon name="plus" size="sm" /> {t('shell.add_server')}
                        </button>
                        {servers.length >= SEARCH_MIN_SERVERS && (
                            <input
                                type="search"
                                className="input"
                                value={query}
                                onChange={(e) => setQuery(e.target.value)}
                                placeholder={t('shell.search_placeholder')}
                                aria-label={t('shell.search_placeholder')}
                            />
                        )}
                    </div>
                    {isDaemonDown && <DaemonDownNotice />}
                    {failedModules.length > 0 && (
                        // 모듈이 목록에서 사라진 이유를 알려준다 (module.toml 오류 등)
                        <div className="notice tone-warn module-failures">
                            <Disclosure
                                summary={
                                    <>
                                        <Icon name="alertTriangle" size="sm" />
                                        {t('shell.modules_failed', { count: failedModules.length })}
                                    </>
                                }
                            >
                            <ul>
                                {failedModules.map((f) => (
                                    <li key={f.path}>
                                        <strong>{failedModuleName(f)}</strong>
                                        <span className="notice-detail">{failedModuleReason(f, t)}</span>
                                    </li>
                                ))}
                            </ul>
                            </Disclosure>
                        </div>
                    )}
                    <div
                        data-spot="servers.list"
                        className={clsx('server-list', { 'has-branches': servers.some((s) => branchParentOf(s, servers)) })}
                        role="listbox"
                        aria-label={t('shell.nav_servers')}
                    >
                        {visible.length === 0 && <p className="muted pad">{t('shell.no_match')}</p>}
                        {visible.map((server) => {
                            const parent = branchParentOf(server, servers);
                            return (
                            <ServerRow
                                key={server.id || server.name}
                                server={server}
                                index={servers.indexOf(server)}
                                moduleData={moduleOf(server.module)}
                                selected={server.id === selectedId}
                                branch={!!parent}
                                branches={parent ? 0 : branchesOf(server.id).length}
                                branchesCollapsed={collapsed.includes(server.id)}
                                onToggleBranches={toggleBranches}
                                onBranch={!parent ? setBranchFrom : undefined}
                                unsaved={unsavedIds.includes(server.id)}
                                onSelect={(id) => {
                                    setSelectedId(id);
                                    setShowDetailNarrow(true);
                                }}
                                onStart={onStart}
                                onStop={onStop}
                                rowRef={(el) => {
                                    drag.cardRefs.current[server.id] = el;
                                }}
                                dragging={drag.draggedId === server.id}
                                onPointerDown={query ? () => {} : drag.handleCardPointerDown}
                                skipNextClick={drag.skipNextClick}
                                onRestart={onRestart}
                                onDelete={onDelete}
                            />
                            );
                        })}
                    </div>
                    {unified && daemonTarget !== undefined && <OtherDaemons currentTarget={daemonTarget} />}
                    <GuideCard />
                </aside>
            )}
            {!detailHidden && selected && (
                <main className="server-detail-pane server-detail-flex">
                    {isDaemonDown && listHidden && <DaemonDownNotice />}
                    {monitorAt === 'top' && (
                        <div className="monitor-top-slot">
                            <SystemMonitor layout="top" servers={servers} />
                        </div>
                    )}
                    <div ref={detailRef} className="server-detail-host">
                        {/* 서버마다 새로 만든다: 앞 서버의 탭·주소 확인 결과·늦은 응답이 새 서버에 이어지지 않게 */}
                        <ServerDetail
                            key={selected.id}
                            server={selected}
                            moduleData={moduleOf(selected.module)}
                            modules={modules}
                            servers={servers}
                            onBack={singleColumn ? () => setShowDetailNarrow(false) : null}
                            consoleProps={consoleProps}
                        />
                    </div>
                </main>
            )}
            {!detailHidden && selected && monitorAt === 'side' && (
                <aside className="monitor-pane">
                    <SystemMonitor layout="side" servers={servers} />
                </aside>
            )}
            {selected && monitorAt === 'float' && <FloatingMonitor servers={servers} />}
            {branchFrom && (
                <BranchServerDialog parent={branchFrom} onClose={() => setBranchFrom(null)} onCreate={onCreateBranch} />
            )}
        </div>
    );
}
