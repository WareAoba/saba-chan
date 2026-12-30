import { Dialog } from 'radix-ui';
import { useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { errorText as maintenanceText } from '@gui/components/servers/maintenanceText';
import { wordmarkFor } from '@gui/utils/wordmark';
import { wordmarks } from '../art';
import { useApp } from '../store';
import { Icon } from './icons';
import type { ApiBody, TFn } from '../types';

/** 결과가 실패인지 (GUI와 같은 판정) */
export { failed } from '@gui/utils/apiResult';

/** 실패 결과 → 사람이 읽을 한 줄. 문지기·중계가 막은 것은 이유를 번역해 보인다 */
export function errorText(t: TFn, res: ApiBody | null | undefined) {
    // 서버가 거절한 명령: 모듈의 실패 모양이 뽑은 까닭 (없으면 기본 문구)
    const rejected = res?.rejected as { reason?: string | null } | undefined;
    if (rejected) return rejected.reason || t('errors.command_rejected');
    if (connectionLost(res)) return t('errors.connection_lost');
    const code = res?.error_code;
    if (typeof code === 'string' && code.startsWith('remote_')) {
        const fields = Array.isArray(res?.fields) ? res.fields.join(', ') : '';
        return t(`errors.${code}`, { fields, defaultValue: t('errors.generic') });
    }
    return res?.error || res?.message || t('errors.generic');
}

/** 백업·예약 오류: 앱 서버 관리 탭과 같은 코드별 문구 (`tg`: gui 이름공간), 표에 없는 코드는 `errorText` */
export const maintenanceError = (t: TFn, tg: TFn, res: ApiBody | null | undefined) =>
    maintenanceText(res, errorText(t, res), tg);

/** 켜기·다시 켜기 거절: 코드에 번역 문구가 있으면 그것을(GUI와 같은 `errors.*`), 없으면 `errorText` */
export function refusalText(t: TFn, res: ApiBody | null | undefined) {
    const code = res?.error_code;
    const fallback = errorText(t, res);
    return typeof code === 'string' ? t(`errors.${code}`, { ns: ['web', 'gui'], defaultValue: fallback }) : fallback;
}

/** 웹소켓이 끊겨 답을 못 받았다 (session.ts: 기다리던 요청은 ECONNRESET, 다시 붙는 동안 보낸 요청은 ECONNREFUSED) */
const connectionLost = (res: ApiBody | null | undefined) =>
    res?.error_code === 'ECONNRESET' || res?.error_code === 'ECONNREFUSED';

/** 상태를 바꾸는 요청의 결과를 모를 때(시간 초과·연결 끊김) 정보로 알릴 문구. PC에는 이미 닿았을 수 있다. 아니면 null */
export function unsureText(t: TFn, res: ApiBody | null | undefined) {
    // 답을 기다리다 끊겼다 (릴레이는 2분에 504를 낸다): PC는 그 작업을 계속하고 있을 수 있다
    if (res?.error_code === 'remote_timeout' || res?.error_code === 'ETIMEDOUT') return t('errors.still_working');
    if (connectionLost(res)) return t('errors.connection_lost');
    return null;
}

/** 기다리는 동안(`busy`)은 `disabled`를 무엇으로 넘겨도 누를 수 없다 (같은 요청을 두 번 보내지 않게) */
interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
    tone?: string;
    busy?: boolean;
}

export function Button({ tone = 'plain', busy = false, disabled = false, children, ...rest }: ButtonProps) {
    return (
        <button type="button" className={`btn btn-${tone}`} {...rest} disabled={busy || disabled}>
            {busy ? <span className="spinner" aria-hidden="true" /> : null}
            <span>{children}</span>
        </button>
    );
}

export function StatusDot({ status }: { status: string }) {
    const { t } = useTranslation();
    return (
        <span className={`status status-${status}`}>
            <span className="status-dot" aria-hidden="true" />
            {t(`status.${status}`)}
        </span>
    );
}

/** 공식 글자 로고. 색은 글자색을 따른다 (그림을 가림막으로 쓴다) */
export function Wordmark({ className = '' }) {
    const { t, i18n } = useTranslation();
    const mark = wordmarkFor(i18n.language, wordmarks);
    return (
        <span
            className={`wordmark ${className}`}
            style={{
                '--wordmark': `url("${new URL(mark.src, document.baseURI).href}")`,
                aspectRatio: String(mark.ratio),
            } as React.CSSProperties}
        >
            <span className="sr-only">{t('app_name')}</span>
        </span>
    );
}

export function Empty({ art, children }: { art?: string; children?: React.ReactNode }) {
    return (
        <div className="empty">
            {art && <img className="empty-art" src={art} alt="" />}
            <p>{children}</p>
        </div>
    );
}

export function Loading() {
    const { t } = useTranslation();
    return (
        <p className="empty">
            <span className="spinner" aria-hidden="true" /> {t('common_loading')}
        </p>
    );
}

interface SectionProps {
    title?: React.ReactNode;
    action?: React.ReactNode;
    children?: React.ReactNode;
}

export function Section({ title, action, children }: SectionProps) {
    return (
        <section className="section">
            {(title || action) && (
                <header className="section-head">
                    <h2>{title}</h2>
                    {action}
                </header>
            )}
            {children}
        </section>
    );
}

/**
 * 디스코드 프로필 사진·서버 사진 (cdn.discordapp.com, 데몬·릴레이가 준 주소). 없거나 못 읽으면 이름 첫 글자.
 * 크기는 className 으로 정한다 (멤버 줄 `avatar`, 서버 칩 `guild-initial`)
 */
export function Avatar({ url, name, className = 'avatar' }: { url?: unknown; name?: string; className?: string }) {
    const [broken, setBroken] = useState<string | null>(null);
    const ok = typeof url === 'string' && url.startsWith('https://') && broken !== url;
    return (
        <span className={className} aria-hidden="true">
            {ok ? (
                <img
                    src={url}
                    alt=""
                    loading="lazy"
                    referrerPolicy="no-referrer"
                    draggable={false}
                    onError={() => setBroken(url)}
                />
            ) : (
                String(name ?? '')
                    .trim()
                    .charAt(0)
                    .toUpperCase() || '?'
            )}
        </span>
    );
}

interface CardProps {
    icon: string;
    /** 아이콘 바탕색 (styles.css .set-card-icon[data-tone]) */
    tone: string;
    title: React.ReactNode;
    desc?: React.ReactNode;
    action?: React.ReactNode;
    children?: React.ReactNode;
}

/** 설정 한 묶음 (앱 설정 화면의 카드와 같은 짜임): 색 아이콘·제목·한 줄 설명, 아래 칸들은 선으로 나눈다 */
export function Card({ icon, tone, title, desc, action, children }: CardProps) {
    const id = useId();
    return (
        <section className="set-card" aria-labelledby={id}>
            <header className="set-card-head">
                <span className="set-card-icon" data-tone={tone}>
                    <Icon name={icon} size={16} />
                </span>
                <h3 id={id}>{title}</h3>
                {action}
            </header>
            {desc && <p className="set-card-desc">{desc}</p>}
            <div className="set-card-body">{children}</div>
        </section>
    );
}

/** 고르기 줄. `scroll`이면 칸이 많아도 줄이지 않고 옆으로 민다 (서버 상세 탭) */
interface SegmentsProps {
    value: string;
    options: { value: string; label: React.ReactNode }[];
    onChange: (value: string) => void;
    scroll?: boolean;
    ariaLabel?: string;
}

export function Segments({ value, options, onChange, scroll = false, ariaLabel }: SegmentsProps) {
    return (
        <div className={scroll ? 'segments segments-scroll' : 'segments'} role="tablist" aria-label={ariaLabel}>
            {options.map((o) => (
                <button
                    key={o.value}
                    type="button"
                    role="tab"
                    aria-selected={value === o.value}
                    className={value === o.value ? 'on' : ''}
                    onClick={() => onChange(o.value)}
                >
                    {o.label}
                </button>
            ))}
        </div>
    );
}

/** 시트 안에서 확인창을 열면 시트도 배경이 된다. 마지막에 연 창만 조작할 수 있다. */
function syncModalBackground() {
    const layers = document.querySelectorAll<HTMLElement>('.scrim');
    const root = document.getElementById('root');
    if (root) root.inert = layers.length > 0;
    layers.forEach((layer, i) => {
        layer.inert = i < layers.length - 1;
    });
}

interface ModalProps {
    kind: 'dialog' | 'sheet';
    onClose: () => void;
    children: React.ReactNode;
}

/** 창을 여는 버튼은 별도 화면에 있고, 확인 도중 잠시 비활성화되기도 한다. */
function Modal({ kind, onClose, children }: ModalProps) {
    const [opener] = useState(() => (document.activeElement instanceof HTMLElement ? document.activeElement : null));
    return (
        <Dialog.Root open onOpenChange={(open) => !open && onClose()}>
            <Dialog.Portal>
                <Dialog.Overlay className="scrim">
                    <Dialog.Content
                        className={kind}
                        aria-modal="true"
                        onOpenAutoFocus={syncModalBackground}
                        onCloseAutoFocus={(event) => {
                            event.preventDefault();
                            syncModalBackground();
                            // 목록이 갱신되어 추가 버튼 등 같은 동작이 다른 곳에 다시 생길 수 있다.
                            const target = opener?.id && !opener.isConnected ? document.getElementById(opener.id) : opener;
                            target?.focus({ preventScroll: true });
                        }}
                    >
                        {children}
                    </Dialog.Content>
                </Dialog.Overlay>
            </Dialog.Portal>
        </Dialog.Root>
    );
}

export function ConfirmHost() {
    const { t } = useTranslation();
    const confirm = useApp((s) => s.confirm);
    if (!confirm) return null;
    return (
        <Modal kind="dialog" onClose={() => confirm.done(false)}>
            {confirm.icon && (
                <div className="dialog-context" aria-hidden="true">
                    <Icon name={confirm.icon} size={16} /> {confirm.confirmLabel}
                </div>
            )}
            <Dialog.Title asChild>
                <h3>{confirm.title}</h3>
            </Dialog.Title>
            {confirm.message && <Dialog.Description className="dialog-text">{confirm.message}</Dialog.Description>}
            <div className="dialog-actions">
                <Button onClick={() => confirm.done(false)}>{t('cancel')}</Button>
                <Button tone={confirm.danger ? 'danger' : 'accent'} onClick={() => confirm.done(true)}>
                    {confirm.confirmLabel || t('confirm')}
                </Button>
            </div>
        </Modal>
    );
}

export function ToastHost() {
    const toasts = useApp((s) => s.toasts);
    return (
        <div className="toasts" aria-live="polite">
            {toasts.map((t) => (
                <div key={t.id} className={`toast toast-${t.tone}`}>
                    {t.message}
                </div>
            ))}
        </div>
    );
}

interface SheetProps {
    title: React.ReactNode;
    onClose: () => void;
    children?: React.ReactNode;
}

export function Sheet({ title, onClose, children }: SheetProps) {
    const { t } = useTranslation();
    return (
        <Modal kind="sheet" onClose={onClose}>
            <header className="sheet-head">
                <Dialog.Title asChild>
                    <h3>{title}</h3>
                </Dialog.Title>
                <button type="button" className="icon-btn" onClick={onClose} aria-label={t('close')}>
                    <Icon name="close" />
                </button>
            </header>
            <div className="sheet-body">{children}</div>
        </Modal>
    );
}
