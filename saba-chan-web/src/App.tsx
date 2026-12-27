import { SERVER_CHANGING } from '@gui/api/events';
import { startPoll } from '@gui/utils/poll';
import clsx from 'clsx';
import { useEffect, useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import { art } from './art';
import { DiscordTab } from './components/DiscordTab';
import { Icon } from './components/icons';
import { LanguageMenu } from './components/LanguageMenu';
import { ModulesTab } from './components/ModulesTab';
import { MoreTab } from './components/MoreTab';
import { NeedsPc } from './components/NoPc';
import { ServersTab } from './components/ServersTab';
import { SessionBar } from './components/SessionBar';
import { ConfirmHost, failed, ToastHost, Wordmark } from './components/ui';
import { registerModuleLocales } from './i18n';
import { createRelay } from './relay';
import { useApp, useData } from './store';
import type { PcEvent, SessionState, WebApi, WebSession } from './types';

// 휴대폰은 아래 탭, 넓은 화면은 맨 위 줄 탭 (앱 상단바와 같다. styles.css .tabs)
// PC 없는 세션(hostId null)은 디스코드 탭만 열린다 — 나머지는 자물쇠를 달고 앱 설치를 안내한다
const TABS = [
    { id: 'servers', icon: 'servers' },
    { id: 'discord', icon: 'discord' },
    { id: 'modules', icon: 'modules' },
    { id: 'pc', icon: 'monitor' },
];

const SERVER_REFRESH_MS = 4000;

/** 세션이 열린 동안 서버·모듈 목록을 맞춘다. 서버 상태 변경은 바로 반영한다. */
export function useLiveData(api: WebApi | undefined, ready: boolean) {
    const hostId = useApp((s) => s.session.hostId);
    useEffect(() => {
        if (!api || !ready) return;
        const { setServers, setModules } = useData.getState();
        let alive = true;
        const current = () => alive && !document.hidden && useApp.getState().session.hostId === hostId;
        let revision = 0;
        let nextPlayerRefresh = 0;
        let needModules = true;
        let loadingModules = false;
        // 모듈과 번역을 기다리는 동안에도 서버 상태는 갱신한다. 변경 신호가 겹치면 마지막에 한 번 더 읽는다.
        const loadModules = async () => {
            if (!current() || loadingModules) return;
            loadingModules = true;
            try {
                do {
                    needModules = false;
                    const res = await api.moduleList().catch(() => null);
                    if (needModules || !current() || !Array.isArray(res?.modules)) continue;
                    setModules(res.modules);
                    await registerModuleLocales(
                        {
                            moduleGetLocales: async (name) => {
                                const locales = await api.moduleGetLocales(name);
                                return current() && !needModules ? locales : {};
                            },
                        },
                        res.modules,
                    ).catch(() => {});
                } while (needModules && current());
            } finally {
                loadingModules = false;
            }
        };
        let loadingServers = false;
        const stopPoll = startPoll(async () => {
            // 재연결 직후 resync가 이전 PC의 이벤트 구독 해제보다 먼저 올 수 있다.
            if (!current()) return;
            if (needModules || !useData.getState().modulesLoaded) void loadModules();
            const sent = revision;
            loadingServers = true;
            const res = await api.serverList().catch(() => null);
            loadingServers = false;
            if (!current() || sent !== revision) return;
            if (!failed(res) && Array.isArray(res?.servers)) setServers(res.servers);
            else useData.setState({ serversError: true, retryingServers: false });
        }, SERVER_REFRESH_MS);
        useData.setState({
            retryServers: () => {
                const { serversError, retryingServers } = useData.getState();
                if (!current() || !serversError || retryingServers) return;
                useData.setState({ retryingServers: true });
                // 자동 갱신이 진행 중이면 그 응답을 기다린다. 새 요청을 예약하지 않는다.
                if (!loadingServers) stopPoll.refresh();
            },
        });
        const onHidden = () => {
            if (!document.hidden) return;
            revision++;
            if (loadingModules) needModules = true;
        };
        document.addEventListener('visibilitychange', onHidden);
        const off = api.onDaemonEvent((e: PcEvent) => {
            const type = String(e?.type);
            if (type === 'resync' || type.startsWith('module.')) {
                needModules = true;
                void loadModules();
            }
            if (SERVER_CHANGING.includes(type)) {
                if (type === 'instance.player') {
                    // 입퇴장이 몰려도 진행 중인 목록은 유효하다. 주기마다 첫 입퇴장만 추가 조회한다.
                    const now = performance.now();
                    if (!current() || now < nextPlayerRefresh) return;
                    nextPlayerRefresh = now + SERVER_REFRESH_MS;
                } else {
                    revision++;
                }
                stopPoll.refresh();
            }
        });
        return () => {
            alive = false;
            stopPoll();
            document.removeEventListener('visibilitychange', onHidden);
            off?.();
            useData.setState(useData.getInitialState());
        };
    }, [api, ready, hostId]);
}

function Gate({ phase, reason }: Pick<SessionState, 'phase' | 'reason'>) {
    const { t } = useTranslation();
    const closed = phase === 'closed';
    return (
        // 사이트의 "잘못된 접근" 화면(server-chan website/public/blocked.html)과 같은 모양.
        // Oops! 는 그 화면 몫이고, 여기서는 끝난 까닭을 한 단어로 크게 보인다
        <main className="gate">
            <LanguageMenu className="gate-lang" />
            <ToastHost />
            <div className="gate-body">
                <img
                    className={closed ? 'gate-art' : 'gate-art gate-art-float'}
                    src={closed ? art.denied : art.relay}
                    alt=""
                />
                <h1 className="gate-title">
                    {closed ? (
                        <span className="gate-word">
                            {t(`gate_word.${reason}`, { defaultValue: t('gate_word.closed') })}
                        </span>
                    ) : (
                        <Wordmark className="gate-wordmark" />
                    )}
                </h1>
                {closed ? (
                    <>
                        <p className="gate-text">{t(`gate.${reason}`, { defaultValue: t('gate.closed') })}</p>
                        <p className="gate-hint">{t('gate.again')}</p>
                    </>
                ) : (
                    <p className="gate-text">
                        <span className="spinner" aria-hidden="true" /> {t('gate.connecting')}
                    </p>
                )}
            </div>
        </main>
    );
}

interface AppProps {
    api?: WebApi;
    session: WebSession | null;
}

export function App({ api, session }: AppProps) {
    const { t } = useTranslation();
    const { phase, reason } = useApp((s) => s.session);
    const tab = useApp((s) => s.tab);
    const setTab = useApp((s) => s.setTab);
    const hostId = useApp((s) => s.session.hostId);
    const live = phase === 'ready' || phase === 'reconnecting';
    const noPc = live && !hostId;
    const relay = useMemo(() => (session ? createRelay(session) : null), [session]);
    useLiveData(api, live && !noPc);
    useEffect(() => {
        if (noPc) setTab('discord');
    }, [noPc, setTab]);

    if (!live) return <Gate phase={phase} reason={reason} />;
    return (
        <div className="shell">
            <SessionBar session={session} api={api}>
                <nav className="tabs" aria-label={t('tabs.label')}>
                    {TABS.map((x) => {
                        const locked = noPc && x.id !== 'discord';
                        return (
                            <button
                                key={x.id}
                                type="button"
                                className={clsx(tab === x.id && 'on', locked && 'tab-locked')}
                                aria-current={tab === x.id ? 'page' : undefined}
                                aria-label={locked ? t('tabs.locked', { name: t(`tabs.${x.id}`) }) : undefined}
                                onClick={() => setTab(x.id)}
                            >
                                <span className="tab-icon">
                                    <Icon name={x.icon} />
                                    {locked && (
                                        <span className="tab-lock">
                                            <Icon name="lock" size={10} />
                                        </span>
                                    )}
                                </span>
                                <span>{t(`tabs.${x.id}`)}</span>
                            </button>
                        );
                    })}
                </nav>
            </SessionBar>
            <main className="content">
                {/* key: 탭을 바꿀 때마다 새로 그려서 들어오는 움직임을 다시 낸다 */}
                <div className="view" key={tab}>
                    {noPc && tab !== 'discord' && <NeedsPc />}
                    {!noPc && tab === 'servers' && <ServersTab api={api as WebApi} />}
                    {tab === 'discord' && <DiscordTab api={api as WebApi} relay={relay} />}
                    {!noPc && tab === 'modules' && <ModulesTab api={api as WebApi} />}
                    {!noPc && tab === 'pc' && <MoreTab api={api as WebApi} />}
                </div>
            </main>
            <ConfirmHost />
            <ToastHost />
        </div>
    );
}
