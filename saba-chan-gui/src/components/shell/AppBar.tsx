import clsx from 'clsx';
import { type ComponentProps, type CSSProperties, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import BackgroundModal from '../Modals/BackgroundModal';
import NoticeModal from '../Modals/NoticeModal';
import ExtensionSlot from '../ExtensionSlot';
import { Icon } from '../Icon';
import { Popover } from '../ui/Popover';
import { ConnectionRail } from './ConnectionRail';
import { DaemonSwitcher } from './DaemonSwitcher';
import { ExtensionAppBarActions, ExtensionPageTabs } from './ExtensionAppBar';
import { ParentJobNotice } from './ParentJobNotice';
import { RuntimePreflight } from './RuntimePreflight';
import { SwitchToCliButton } from './SwitchToCli';
import { TaskIndicator } from './TaskIndicator';
import { UpdatePill } from './UpdatePill';
import { wordmarkFor } from '../../utils/wordmark';

const WORDMARKS = { ko: './logo-kr.png', ja: './logo-jp.png', en: './logo-en.png' };

/** 상단 탭 = 큰 기능 한 개 = 한 페이지. 새 페이지는 여기에 한 줄 추가한다(익스텐션 화면은 `App.page` slot, ExtensionPageTabs). */
export const APP_PAGES = [
    { id: 'servers', icon: 'server', labelKey: 'shell.nav_servers' },
    { id: 'discord', icon: 'discord', labelKey: 'shell.nav_discord' },
    { id: 'activity', icon: 'clock', labelKey: 'shell.nav_activity' },
    { id: 'settings', icon: 'cog', labelKey: 'shell.nav_settings' },
];

interface AppBarProps {
    page: string;
    onNavigate: (page: string) => void;
    daemonStatus: string;
    daemonInParentJob?: boolean;
    discordStatus: string;
    /** 실행 중이던 봇이 끊겨 다시 붙는 중 */
    discordReconnecting?: boolean;
    unreadCount: number;
    extInitializing?: boolean;
    extInitLabel?: string;
    showNotice: boolean;
    onToggleNotice: () => void;
    noticeProps: Omit<ComponentProps<typeof NoticeModal>, 'isOpen'>;
    showDaemon: boolean;
    onToggleDaemon: () => void;
    daemonProps: ComponentProps<typeof BackgroundModal>;
}

/**
 * 창 맨 위 한 줄: 로고 · 페이지 탭 · 상태 · 알림 · 창 버튼.
 * 예전의 제목 표시줄 + 큰 로고 머리 + 버튼 줄(세 줄)을 하나로 합쳤다.
 */
export function AppBar({
    page,
    onNavigate,
    daemonStatus,
    daemonInParentJob,
    discordStatus,
    discordReconnecting,
    unreadCount,
    extInitializing,
    extInitLabel,
    showNotice,
    onToggleNotice,
    noticeProps,
    showDaemon,
    onToggleDaemon,
    daemonProps,
}: AppBarProps) {
    const { t, i18n } = useTranslation('gui');
    const wordmark = wordmarkFor(i18n.language, WORDMARKS);
    const railRef = useRef<HTMLDivElement>(null);
    const bellRef = useRef<HTMLDivElement>(null);
    const tabsRef = useRef<HTMLElement>(null);

    // 언어·작업 상태에 따라 남는 폭이 달라진다. 브랜드와 창 버튼 자리는 그대로 두고 탭만 접는다.
    useLayoutEffect(() => {
        const tabs = tabsRef.current;
        const space = tabs?.parentElement;
        if (!tabs || !space) return;
        const fitTabs = () => {
            tabs.removeAttribute('data-compact');
            tabs.toggleAttribute('data-compact', tabs.scrollWidth > tabs.clientWidth);
        };
        fitTabs();
        if (typeof ResizeObserver === 'undefined') return;
        const observer = new ResizeObserver(fitTabs);
        observer.observe(space);
        observer.observe(tabs);
        return () => observer.disconnect();
    }, []);

    return (
        <header className="appbar" data-tauri-drag-region>
            <div className="appbar-brand" data-tauri-drag-region>
                <img src="./icon.png" alt="" className="appbar-logo" data-tauri-drag-region />
                {/* 검은 글자 그림을 마스크로 써서 테마 글자색으로 칠한다.
                    커스텀 속성 안 상대 url()은 스타일시트(assets/) 기준으로 풀리므로 절대 주소로 넘긴다 */}
                <span
                    className="appbar-name appbar-wordmark"
                    data-tauri-drag-region
                    style={{ '--wordmark': `url("${new URL(wordmark.src, document.baseURI).href}")`, aspectRatio: String(wordmark.ratio) } as CSSProperties}
                >
                    <span className="sr-only">{t('common:app_name')}</span>
                </span>
            </div>

            <div className="appbar-spacer appbar-nav" data-tauri-drag-region>
                <nav ref={tabsRef} className="appbar-tabs" aria-label={t('shell.nav_label')} data-tauri-drag-region>
                    {APP_PAGES.map((p) => (
                        <button
                            key={p.id}
                            data-spot={`nav.${p.id}`}
                            type="button"
                            className={clsx('appbar-tab', { active: page === p.id })}
                            data-tooltip={t(p.labelKey)}
                            aria-current={page === p.id ? 'page' : undefined}
                            onClick={() => onNavigate(p.id)}
                        >
                            <Icon name={p.icon} size="sm" />
                            <span>{t(p.labelKey)}</span>
                        </button>
                    ))}
                    <ExtensionPageTabs page={page} onNavigate={onNavigate} />
                </nav>
            </div>

            <div className="appbar-status" data-tauri-drag-region>
                <ExtensionSlot slotId="AppBar.status" />
                <TaskIndicator />
                <RuntimePreflight daemonStatus={daemonStatus} />
                {/* 작업 알약과 겹치면 작업 알약을 먼저, 업데이트 알약은 그 옆에 (시안 v8) */}
                <UpdatePill />
                {daemonInParentJob && <ParentJobNotice />}
                {extInitializing && (
                    <span className="appbar-ext-init" data-tooltip={extInitLabel}>
                        <span className="spinner" aria-hidden="true" />
                    </span>
                )}
                <DaemonSwitcher />
                <div className="popover-anchor" ref={railRef}>
                    <ConnectionRail
                        daemonStatus={daemonStatus}
                        botStatus={discordStatus}
                        botReconnecting={discordReconnecting}
                        onDaemonClick={onToggleDaemon}
                        daemonExpanded={showDaemon}
                        onBotClick={() => onNavigate('discord')}
                    />
                    <Popover
                        open={showDaemon}
                        onOpenChange={(o) => !o && daemonProps.onClose()}
                        anchorRef={railRef}
                        label={t('background_modal.title')}
                        className="bare"
                    >
                        <BackgroundModal {...daemonProps} />
                    </Popover>
                </div>
                <div className="popover-anchor" ref={bellRef}>
                    <button
                        type="button"
                        className="icon-btn"
                        onClick={onToggleNotice}
                        data-tooltip={t('notice_modal.tooltip')}
                        aria-label={t('notice_modal.tooltip')}
                        aria-expanded={showNotice}
                    >
                        <Icon name="bell" size="sm" />
                        {unreadCount > 0 && <span className="badge-count">{unreadCount > 9 ? '9+' : unreadCount}</span>}
                    </button>
                    <Popover
                        open={showNotice}
                        onOpenChange={(o) => !o && noticeProps.onClose()}
                        anchorRef={bellRef}
                        label={t('notice_modal.tooltip')}
                        className="bare"
                    >
                        <NoticeModal {...noticeProps} isOpen />
                    </Popover>
                </div>
                <ExtensionAppBarActions />
                <SwitchToCliButton />
            </div>

            <WindowControls />
        </header>
    );
}

/**
 * 창 최소화·최대화(복원)·닫기 (프레임 없는 창). 메인 창·PIP 창·로딩 화면이 함께 쓴다. 맥은 신호등을 쓰므로 CSS가 숨긴다.
 * 최대화된 창이면 가운데 버튼이 복원 아이콘이 된다 (창 크기가 바뀔 때마다 셸에 묻는다)
 */
export function WindowControls({ onClose }: { onClose?: () => void } = {}) {
    const { t } = useTranslation('gui');
    const [maximized, setMaximized] = useState(false);
    useEffect(() => {
        let alive = true;
        const sync = () => {
            Promise.resolve(window.api.windowIsMaximized())
                .then((v) => alive && setMaximized(v === true))
                .catch(() => {});
        };
        sync();
        window.addEventListener('resize', sync);
        return () => {
            alive = false;
            window.removeEventListener('resize', sync);
        };
    }, []);
    const middle = maximized ? 'restore' : 'maximize';
    return (
        <div className="appbar-window">
            <button
                type="button"
                className="win-btn"
                onClick={() => window.api.minimizeWindow()}
                data-tooltip={t('title_bar.minimize')}
                aria-label={t('title_bar.minimize')}
            >
                <Icon name="minimize" size={12} />
            </button>
            <button
                type="button"
                className="win-btn"
                onClick={() => window.api.maximizeWindow()}
                data-tooltip={t(`title_bar.${middle}`)}
                aria-label={t(`title_bar.${middle}`)}
            >
                <Icon name={middle} size={12} />
            </button>
            <button
                type="button"
                className="win-btn win-close"
                onClick={() => (onClose ? onClose() : window.api.closeWindow())}
                data-tooltip={t('title_bar.close')}
                aria-label={t('title_bar.close')}
            >
                <Icon name="windowClose" size={12} />
            </button>
        </div>
    );
}
