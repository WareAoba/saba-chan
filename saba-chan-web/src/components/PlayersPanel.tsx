import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { playerRoster } from '@gui/utils/serverView';
import { Icon } from './icons';
import { Button, Empty, errorText, failed, Loading, Section } from './ui';
import type { Server, WebApi } from '../types';

/** 접속한 사람 한 명 (모듈 players 함수의 답) */
interface Player {
    name?: string;
}

/** 화면 상태: 정지·미지원·오류 중 하나이거나 접속자 목록 */
interface PlayersState {
    stopped?: boolean;
    unsupported?: boolean;
    error?: string;
    online?: number;
    incomplete?: boolean;
    max?: number;
    players?: Player[];
}

/**
 * 지금 접속한 사람. 열 때와 새로고침을 누를 때만 묻는다
 * (게임에 사람 수를 주기적으로 묻지 않는다: 들어옴·나감은 콘솔 줄로 센다)
 */
export function PlayersPanel({ api, server, running }: { api: WebApi; server: Pick<Server, 'id'>; running: boolean }) {
    const { t } = useTranslation();
    const { t: tg } = useTranslation('gui');
    const [state, setState] = useState<PlayersState | null>(null);
    const [busy, setBusy] = useState(false);
    const seq = useRef(0);

    const load = useCallback(async () => {
        const mine = ++seq.current;
        if (!running) {
            setBusy(false);
            return setState({ stopped: true });
        }
        setBusy(true);
        const res = await api.instancePlayers(server.id);
        if (mine !== seq.current) return;
        setBusy(false);
        if (res?.error_code === 'not_supported') return setState({ unsupported: true });
        if (res?.error_code === 'server_not_running') return setState({ stopped: true });
        if (failed(res) || (!Array.isArray(res?.players) && !Number.isInteger(res?.online))) {
            return setState({ error: errorText(t, res) });
        }
        setState(playerRoster(res));
    }, [api, server.id, running, t]);

    useEffect(() => {
        // 서버를 바꿀 때는 이전 목록을 지우고, 같은 서버의 수동 새로고침 때는 유지한다.
        setState(null);
        load();
        return () => {
            seq.current++;
        };
    }, [load]);

    const count = state?.players ? (state.max ? `${state.online} / ${state.max}` : String(state.online)) : null;

    return (
        <Section
            title={count ? t('players.title_count', { count: count as unknown as number }) : t('detail.players')}
            action={
                running && (
                    <Button busy={busy} onClick={load}>
                        <Icon name="refresh" size={16} /> {t('players.refresh')}
                    </Button>
                )
            }
        >
            {state?.incomplete && (
                <p className="banner banner-info" role="status">
                    {tg('players.names_unavailable', { count: state.online })}
                </p>
            )}
            {state === null ? (
                <Loading />
            ) : state.stopped ? (
                <Empty>{t('players.stopped')}</Empty>
            ) : state.unsupported ? (
                <Empty>{t('players.unsupported')}</Empty>
            ) : state.error ? (
                <p className="banner banner-error">{state.error}</p>
            ) : (state.players ?? []).length === 0 ? (
                state.online === 0 ? <Empty>{t('players.none')}</Empty> : null
            ) : (
                <ul className="player-list">
                    {(state.players ?? []).map((p, i) => (
                        // biome-ignore lint/suspicious/noArrayIndexKey: 플레이어 이름이 겹칠 수 있어 순번을 붙인다
                        <li key={`${p.name}-${i}`} className="player">
                            <span className="player-avatar" aria-hidden="true">
                                {Array.from(String(p.name || '?'))[0].toUpperCase()}
                            </span>
                            {p.name}
                        </li>
                    ))}
                </ul>
            )}
        </Section>
    );
}
