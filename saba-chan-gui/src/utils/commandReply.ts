import type { TFunction } from 'i18next';
import type { ApiBody, CommandField, CommandOutcome, CommandRequest } from '../types/daemon';
import { failed } from './apiResult';
import { commandDisplay, schedulable, sensitiveCommand } from './commandRisk';

/**
 * 명령 결과에서 서버가 돌려준 답을 줄 배열로.
 * 데몬은 명령 뒤 콘솔 줄을 `data.response`(문자열)로 준다. REST 모듈은 객체를 줄 수 있다.
 */
export function commandReplyLines(result?: ApiBody | null) {
    if (result?.sensitive) return [];
    const r = result?.data?.response;
    let text = '';
    if (typeof r === 'string') text = r;
    else if (r && typeof r === 'object') {
        if (typeof r.raw === 'string') text = r.raw;
        else if (Object.keys(r).length) text = JSON.stringify(r);
    } else if (r == null && typeof result?.message === 'string') {
        text = result.message;
    }
    return text
        .split(/\r?\n/)
        .map((l) => l.replace(/\s+$/, ''))
        .filter(Boolean);
}

/** 콘솔이 없는 서버 (사바쨩 밖에서 켰거나 관리 모드가 아님): 데몬 409 no_command_path */
export const isNoCommandPath = (result?: ApiBody | null) =>
    result?.error_code === 'no_command_path' || result?.error === 'no_command_path';

/** RCON으로만 명령을 받는 서버의 실패 (데몬 via_rcon) */
const RCON_ERRORS = new Set(['rcon_unreachable', 'rcon_auth_failed', 'rcon_timeout', 'rcon_failed']);

/** 명령 실패 코드의 사용자 문구. 모르는 코드면 null: 호출한 쪽이 원래 오류를 보인다 */
export function commandErrorText(result: ApiBody | null | undefined, t: TFunction) {
    if (isNoCommandPath(result)) return t('servers.no_command_path');
    const code = result?.error_code;
    if (code === 'command_unavailable') return unavailableText(result?.reason, t);
    if (code === 'unknown_command') return t('command_modal.no_match');
    if (code === 'console_input_full' || RCON_ERRORS.has(code as string)) return t(`errors.${code}`);
    return null;
}

/** 카탈로그의 비활성 사유. 모든 전송 경로에서 같은 안내를 쓴다. */
export function unavailableText(reason: string | null | undefined, t: TFunction) {
    if (reason === 'server_not_running') return t('shell.commands_offline');
    if (reason === 'no_command_path') return t('servers.no_command_path');
    if (reason === 'in_game_only' || reason === 'unsupported_version' || reason === 'unsupported_settings') {
        return t('command_modal.' + reason);
    }
    return t('command_modal.unavailable');
}

export function schedulingBlock(command: CommandField, t: TFunction) {
    if (schedulable(command)) return '';
    return sensitiveCommand(command) ? t('maintenance.err_sensitive_command') : unavailableText(command.reason, t);
}

export function commandOutcome(result?: ApiBody | null): CommandOutcome {
    if (result?.rejected || result?.outcome === 'rejected' || result?.error_code === 'command_failed')
        return 'rejected';
    // 답이 끊긴 명령은 success:false로도 온다. 같은 명령을 다시 보내지 않는다.
    if (result?.outcome === 'sent' || result?.data?.outcome === 'unknown') return 'sent';
    if (failed(result)) return 'failed';
    if (result?.outcome === 'unchanged' || result?.outcome === 'confirmed') return result.outcome;
    return 'sent';
}

export const outcomeText = (outcome: CommandOutcome, t: TFunction) =>
    t(outcome === 'failed' ? 'command_modal.execution_failed' : 'command_modal.' + outcome);

export const outcomeTone = (outcome: CommandOutcome) =>
    outcome === 'confirmed' ? 'ok' : outcome === 'sent' || outcome === 'unchanged' ? 'warn' : 'stop';

/** 명령 탭·팔레트·콘솔·플레이어 관리가 함께 쓰는 표시값. 원문 응답을 기록용 객체에 복사하지 않는다. */
export function commandResult(result: ApiBody | null | undefined, t: TFunction, sensitive = false) {
    const outcome = commandOutcome(result);
    const title = outcomeText(outcome, t);
    const hidden = sensitive || !!result?.sensitive;
    const ok = outcome !== 'failed' && outcome !== 'rejected';
    const output = ok && !hidden && typeof result?.output === 'object' ? result.output : null;
    const reply = ok && !hidden && !output ? commandReplyLines(result).join('\n') : '';
    let message = title;
    if (outcome === 'failed') {
        message = commandErrorText(result, t) || (!hidden && result?.error) || title;
    } else if (outcome === 'rejected' && !hidden && result?.rejected?.reason) {
        message = String(result.rejected.reason);
    } else if (reply) {
        message = reply;
    }
    const notice = outcome === 'rejected' && message !== title ? [title, message].join(' · ') : ok ? title : message;
    return {
        outcome,
        title,
        notice,
        ok,
        hidden,
        status: ok ? 'success' : 'failure',
        message,
        output,
        reply,
        detail: output ? JSON.stringify(output, null, 2) : message,
    };
}

/** 원문 전송 도중 오류가 나면 데몬의 민감도 판정도 받지 못할 수 있다. */
export function commandEntry(
    result: ApiBody,
    t: TFunction,
    cmd: Pick<CommandField, 'name' | 'inputs' | 'sensitive'> | null | undefined,
    request: CommandRequest,
) {
    const unknown = request.mode === 'console' && !result?.outcome && failed(result);
    const summary = commandResult(result, t, sensitiveCommand(cmd) || unknown);
    return {
        id: Date.now(),
        time: new Date().toLocaleTimeString(),
        ...summary,
        command: commandDisplay(cmd, request.command, request.args, summary.hidden),
    };
}
