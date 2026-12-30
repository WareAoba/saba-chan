import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useServerStore } from '../../stores/useServerStore';
import { useUIStore } from '../../stores/useUIStore';
import { localizedDescription, localizedName } from '../../utils/localizedText';
import type { CatalogModule } from '../../utils/moduleSupport';
import { claimOpeningSound } from '../../utils/opening';
import { openScreen } from '../../utils/openScreen';
import { cachedModuleCatalog, loadModuleCatalog } from '../../utils/storeCache';
import { Icon } from '../Icon';
import { OpeningLogo } from '../OpeningLogo';
import { AddonIcon } from '../ui/AddonIcon';
import { SabaSpinner } from '../ui/SabaUI';
import { type AddServerMode, closeGuide, type GuideStep, openAddServer, startAddServer, useGuideStore } from './guides';

const choices = [
    { mode: 'new', icon: 'plus', title: 'guides.new_title', description: 'guides.new_desc', action: 'guides.new_go' },
    { mode: 'migrate', icon: 'folder', title: 'guides.import_title', description: 'guides.import_desc', action: 'guides.import_go' },
] as const;

export function FirstRunGuide({ step }: { step: GuideStep }) {
    const { t } = useTranslation('gui');
    const hasModules = useServerStore((s) => s.modules.length > 0);
    const discordDone = useGuideStore((s) => s.onboarding?.steps.find((x) => x.id === 'discord')?.done);
    const adding = useUIStore((s) => s.showModuleManager);
    const restoreChoice = useRef<AddServerMode | null>(null);
    const buttons = useRef<Partial<Record<AddServerMode, HTMLButtonElement | null>>>({});
    // 가이드가 열릴 때 한 번 가이드 열림음 (셸 `sound_play`, 설정 sounds를 따른다). 단계를 넘길 때는 내지 않는다
    useEffect(() => {
        // 앱을 막 연 참이면 오프닝이 이 소리를 맡아 기동음 대신 화음에 맞춰 낸다 (utils/opening.ts)
        if (!claimOpeningSound('guideOpen')) {
            window.api.playSound('guideOpen');
        }
    }, []);

    // 모듈 받기에서 돌아오거나 서버 추가 창을 닫으면 처음 고른 버튼으로 돌아간다.
    useEffect(() => {
        if (step !== 'welcome' || adding || !restoreChoice.current) return;
        buttons.current[restoreChoice.current]?.focus();
        restoreChoice.current = null;
    }, [step, adding]);

    const close = () => (step === 'modules' ? useGuideStore.getState().setStep(null) : closeGuide('firstRun'));

    return (
        <div className="page page-empty guide-page">
            <section className="guide-card" aria-label={t('guides.first_run')}>
                <button type="button" className="icon-btn guide-close" onClick={close} aria-label={t('guides.close')}>
                    <Icon name="close" size="sm" />
                </button>
                {step === 'welcome' ? (
                    <div className="guide-welcome">
                        <OpeningLogo />
                        <h2>{t('guides.welcome_title')}</h2>
                        <p>{t('guides.welcome_body')}</p>
                        <div className="guide-choices">
                            {choices.map(({ mode, icon, title, description, action }) => (
                                <button
                                    key={mode}
                                    ref={(button) => {
                                        buttons.current[mode] = button;
                                    }}
                                    type="button"
                                    className="guide-choice"
                                    onClick={() => {
                                        restoreChoice.current = mode;
                                        startAddServer(mode, hasModules);
                                    }}
                                >
                                    <span className="guide-choice-title">
                                        <Icon name={icon} size="md" />
                                        <strong>{t(title)}</strong>
                                    </span>
                                    <span>{t(description)}</span>
                                    <span className="guide-choice-go">
                                        {t(action)} <Icon name="chevronRight" size="xs" />
                                    </span>
                                </button>
                            ))}
                        </div>
                        <div className="guide-extra">
                            {discordDone ? (
                                <span className="guide-pill">
                                    <Icon name="check" size="xs" /> {t('guides.discord_linked')}
                                </span>
                            ) : (
                                <>
                                    <p>{t('guides.discord_optional')}</p>
                                    <button type="button" className="btn btn-ghost" onClick={() => openScreen('discord/connection')}>
                                        <Icon name="discord" size="sm" /> {t('guides.connect_discord')}
                                    </button>
                                </>
                            )}
                        </div>
                    </div>
                ) : (
                    <ModuleGuide />
                )}
            </section>
        </div>
    );
}

/** 게임 모듈 받기: 사바 스토리지가 받는 목록 그대로, 받으면 원래 하던 곳으로 이어 간다 */
function ModuleGuide() {
    const { t, i18n } = useTranslation('gui');
    const heading = useRef<HTMLHeadingElement>(null);
    const installed = useServerStore((s) => s.modules);
    const after = useGuideStore((s) => s.after);
    const [catalog, setCatalog] = useState<CatalogModule[] | null>(cachedModuleCatalog);
    const [failed, setFailed] = useState(false);
    const [busy, setBusy] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);

    useEffect(() => {
        heading.current?.focus();
        let alive = true;
        (async () => {
            try {
                const res = await loadModuleCatalog();
                if (!alive) return;
                if (res.ok) setCatalog(res.modules);
                else setFailed(true);
            } catch {
                if (alive) setFailed(true);
            }
        })();
        return () => {
            alive = false;
        };
    }, []);

    const install = async (id: string) => {
        setBusy(id);
        setError(null);
        try {
            const res = await window.api.moduleInstallFromManifest(id);
            if (!res?.success) {
                setError(t('guides.module_failed'));
                return;
            }
            await useServerStore.getState().fetchModules();
            // 체크리스트의 "게임 받기"도 바로 끝난 것으로 보이게
            void useGuideStore.getState().refreshOnboarding();
            if (after) openAddServer(after);
        } catch {
            setError(t('guides.module_failed'));
        } finally {
            setBusy(null);
        }
    };

    const shown = (catalog || []).filter((m) => m.platform_supported !== false);
    return (
        <div className="guide-modules">
            <h2 ref={heading} tabIndex={-1}>
                {t('guides.modules_title')}
            </h2>
            <p>{t('guides.modules_body')}</p>
            {!catalog && !failed && (
                <div className="guide-loading">
                    <SabaSpinner size="md" />
                </div>
            )}
            {failed && !catalog && <p className="guide-error">{t('guides.modules_load_failed')}</p>}
            {shown.length > 0 && (
                <ul className="guide-module-list">
                    {shown.map((m) => {
                        const have = installed.some((x) => x.name === m.id);
                        return (
                            <li key={m.id} className="guide-module">
                                <AddonIcon storeKey={`module-${m.id}`} hasIcon={m.has_icon} version={m.version} fallback="gamepad" />
                                <span className="guide-module-text">
                                    <strong>{localizedName(m, i18n.language) || m.id}</strong>
                                    <span>{localizedDescription(m, i18n.language)}</span>
                                </span>
                                {have ? (
                                    <span className="guide-module-done">
                                        <Icon name="check" size="xs" /> {t('guides.module_installed')}
                                    </span>
                                ) : (
                                    <button
                                        type="button"
                                        className="btn btn-primary btn-sm"
                                        disabled={busy !== null}
                                        onClick={() => install(m.id)}
                                    >
                                        {busy === m.id ? <SabaSpinner size="sm" /> : t('guides.module_get')}
                                    </button>
                                )}
                            </li>
                        );
                    })}
                </ul>
            )}
            {error && <p className="guide-error">{error}</p>}
            <p className="guide-note">
                {t('guides.modules_more')}{' '}
                <button type="button" className="btn btn-ghost btn-sm" onClick={() => openScreen('settings/sabaStorage/modules')}>
                    {t('guides.open_storage')}
                </button>
            </p>
        </div>
    );
}
