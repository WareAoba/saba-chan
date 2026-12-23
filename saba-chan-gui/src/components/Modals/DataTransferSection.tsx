import { useId, useState } from 'react';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import type { ApiBody } from '../../types/daemon';
import { Icon } from '../Icon';
import { Disclosure } from '../ui/Disclosure';
import { SabaSpinner, SabaToggle } from '../ui/SabaUI';
import { failed } from '../../utils/apiResult';


const KNOWN_ERRORS = ['invalid_path', 'invalid_archive', 'invalid_config', 'write_failed'];
const SKIP_REASONS = ['exists', 'running', 'working_dir_in_use', 'invalid_id', 'save_failed', 'name_taken', 'busy'];

/** 데몬 오류({success:false, error, error_code}) → 한 줄 */
export function dataTransferErrorText(res: ApiBody | null | undefined, t: TFunction) {
    const code = res?.error_code;
    if (code && KNOWN_ERRORS.includes(code)) return t(`data_transfer.err_${code}`);
    return res?.error || t('data_transfer.err_generic');
}

const names = (list?: ApiBody[]) => (list || []).map((i) => i.name || i.id).join(', ');

/**
 * 설정 > 저장 공간: 데이터 내보내기·가져오기 (데몬 POST /api/migration/export·import).
 * 가져오기는 미리보기(dryRun) 뒤에 같은 파일로 한 번 더 부른다.
 */
export function DataTransferSection({ defaultOpen = true }: { defaultOpen?: boolean }) {
    const { t } = useTranslation('gui');
    const secretsId = useId();
    const overwriteId = useId();
    const [secrets, setSecrets] = useState(false);
    const [overwrite, setOverwrite] = useState(false);
    const [busy, setBusy] = useState<'export' | 'preview' | 'import' | null>(null); // 'export' | 'preview' | 'import'
    const [exported, setExported] = useState<ApiBody | null>(null);
    const [preview, setPreview] = useState<ApiBody | null>(null);
    const [imported, setImported] = useState<ApiBody | null>(null);
    const [error, setError] = useState<string | null>(null);

    const run = async (kind: 'export' | 'preview' | 'import', call: () => Promise<ApiBody>) => {
        setBusy(kind);
        setError(null);
        try {
            const res = await call();
            if (res?.canceled) return null;
            if (failed(res)) {
                setError(dataTransferErrorText(res, t));
                return null;
            }
            return res;
        } catch (e) {
            setError((e as Error).message);
            return null;
        } finally {
            setBusy(null);
        }
    };

    const doExport = async () => {
        setImported(null);
        const res = await run('export', () => window.api.dataExport({ secrets }));
        if (res) setExported(res);
    };

    const loadPreview = async (path: string | undefined, ow: boolean) => {
        const res = await run('preview', () => window.api.dataImport({ path, dryRun: true, overwrite: ow }));
        if (res) setPreview(res);
        return res;
    };

    const pickFile = async () => {
        setExported(null);
        setImported(null);
        await loadPreview(undefined, overwrite);
    };

    // 덮어쓰기를 바꾸면 추가·교체·건너뜀이 달라진다: 같은 파일로 미리보기를 다시 받는다
    const changeOverwrite = async (ow: boolean) => {
        setOverwrite(ow);
        // 다시 받지 못하면 보이는 미리보기와 토글이 어긋나지 않게 되돌린다
        if (preview && !(await loadPreview(preview.path, ow))) setOverwrite(!ow);
    };

    const doImport = async () => {
        if (!preview) return;
        const res = await run('import', () => window.api.dataImport({ path: preview.path, dryRun: false, overwrite }));
        if (res) {
            setPreview(null);
            setImported(res);
        }
    };

    const summary = preview || imported;
    const inst: ApiBody = summary?.instances || {};

    return (
        <section className="saba-card">
            <Disclosure
                defaultOpen={defaultOpen}
                summary={
                    <span className="saba-card-title">
                        <Icon name="download" size="sm" /> {t('data_transfer.title')}
                    </span>
                }
            >
                <p className="setting-description">{t('data_transfer.description')}</p>

                <div className="setting-item">
                    <label className="setting-label" htmlFor={secretsId}>
                        <span className="setting-title">{t('data_transfer.secrets_label')}</span>
                        <span className="setting-description" id={`${secretsId}-description`}>{t('data_transfer.secrets_description')}</span>
                    </label>
                    <SabaToggle
                        id={secretsId}
                        checked={secrets}
                        onChange={setSecrets}
                        aria-label={t('data_transfer.secrets_label')}
                        aria-describedby={`${secretsId}-description`}
                    />
                </div>

                {/* 미리보기 중에는 그 아래 가져오기·취소만 (같은 이름의 단추가 둘 보이지 않게) */}
                {!preview && (
                    <div className="saba-card-actions">
                        <button type="button" className="btn btn-primary" onClick={doExport} disabled={busy !== null}>
                            {busy === 'export' ? <SabaSpinner size="xs" /> : <Icon name="download" size="sm" />}{' '}
                            {t('data_transfer.export')}
                        </button>
                        <button type="button" className="btn btn-ghost" onClick={pickFile} disabled={busy !== null}>
                            {busy === 'preview' && !preview ? <SabaSpinner size="xs" /> : <Icon name="folder" size="sm" />}{' '}
                            {t('data_transfer.import_pick')}
                        </button>
                    </div>
                )}

                {exported && (
                    <div className="notice tone-ok" role="status">
                        <Icon name="checkCircle" size="sm" />
                        <span>
                            {t('data_transfer.exported', { count: exported.instances?.length || 0, path: exported.path })}
                            {exported.secrets && <> {t('data_transfer.exported_secrets')}</>}
                        </span>
                    </div>
                )}

                {summary && (
                    <div className="data-transfer-summary">
                        <div className="data-transfer-head">
                            {preview ? t('data_transfer.preview_title') : t('data_transfer.imported_title')}
                            {summary.appVersion && (
                                <span className="muted">
                                    {' '}
                                    · {t('data_transfer.from_version', { version: summary.appVersion })}
                                </span>
                            )}
                        </div>
                        <ul>
                            {inst.added?.length > 0 && (
                                <li>{t('data_transfer.added', { count: inst.added.length, names: names(inst.added) })}</li>
                            )}
                            {inst.replaced?.length > 0 && (
                                <li>
                                    {t('data_transfer.replaced', {
                                        count: inst.replaced.length,
                                        names: names(inst.replaced),
                                    })}
                                </li>
                            )}
                            {(inst.skipped || []).map((s: ApiBody) => (
                                <li key={s.id} className="data-transfer-skip">
                                    {t('data_transfer.skipped', {
                                        name: s.name || s.id,
                                        reason: t(
                                            `data_transfer.reason_${SKIP_REASONS.includes(s.reason) ? s.reason : 'other'}`,
                                        ),
                                    })}
                                </li>
                            ))}
                            {!inst.added?.length && !inst.replaced?.length && !inst.skipped?.length && (
                                <li>{t('data_transfer.no_servers')}</li>
                            )}
                            {summary.config?.length > 0 && (
                                <li>{t('data_transfer.config', { sections: summary.config.join(', ') })}</li>
                            )}
                            {['imported', 'kept'].includes(summary.nodeToken) && (
                                <li>{t(`data_transfer.node_token_${summary.nodeToken}`)}</li>
                            )}
                            {summary.secrets && <li>{t('data_transfer.includes_secrets')}</li>}
                        </ul>
                        {imported?.config?.includes('gui') && (
                            <p className="setting-description">{t('data_transfer.restart_hint')}</p>
                        )}
                        {summary.missingModules?.length > 0 && (
                            <div className="notice tone-warn" role="status">
                                <Icon name="alertTriangle" size="sm" />
                                <span>
                                    {t('data_transfer.missing_modules', { modules: summary.missingModules.join(', ') })}
                                </span>
                            </div>
                        )}
                        {preview && (
                            <>
                                <div className="setting-item">
                                    <label className="setting-label" htmlFor={overwriteId}>
                                        <span className="setting-title">{t('data_transfer.overwrite_label')}</span>
                                        <span className="setting-description" id={`${overwriteId}-description`}>
                                            {t('data_transfer.overwrite_description')}
                                        </span>
                                    </label>
                                    <SabaToggle
                                        id={overwriteId}
                                        aria-describedby={`${overwriteId}-description`}
                                        checked={overwrite}
                                        onChange={changeOverwrite}
                                        disabled={busy !== null}
                                        aria-label={t('data_transfer.overwrite_label')}
                                    />
                                </div>
                                <div className="saba-card-actions">
                                    <button
                                        type="button"
                                        className="btn btn-ghost"
                                        onClick={() => setPreview(null)}
                                        disabled={busy !== null}
                                    >
                                        {t('data_transfer.cancel')}
                                    </button>
                                    <button
                                        type="button"
                                        className="btn btn-primary"
                                        onClick={doImport}
                                        disabled={busy !== null}
                                    >
                                        {busy === 'import' ? <SabaSpinner size="xs" /> : <Icon name="check" size="sm" />}{' '}
                                        {t('data_transfer.import_confirm')}
                                    </button>
                                </div>
                            </>
                        )}
                    </div>
                )}

                {error && (
                    <div className="setting-validation-error" role="alert">
                        <Icon name="alertCircle" size="sm" /> {error}
                    </div>
                )}
            </Disclosure>
        </section>
    );
}
