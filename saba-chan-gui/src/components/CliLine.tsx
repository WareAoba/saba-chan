import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { CommandField } from '../types/daemon';
import { commandHint, sensitiveCommand } from '../utils/commandRisk';
import { Icon } from './Icon';
import { Disclosure } from './ui/Disclosure';

/**
 * "CLI로 보기" (I4-c): 이 화면과 같은 일을 하는 CLI 한 줄. 데몬 카탈로그(GET /api/actions)의
 * `cli` 템플릿을 화면 값으로 채운다. 채널이나 템플릿이 없으면 그리지 않는다.
 */
let catalog: Promise<Record<string, string>> | null = null; // 액션 id → cli 템플릿 (앱 실행 동안 한 번만 묻는다)

export function resetCliCache() {
    catalog = null;
}

function loadCatalog() {
    if (!catalog) {
        catalog = Promise.resolve(window.api.actionsList({ surface: 'gui' }))
            .then((res) => {
                const list = Array.isArray(res) ? res : res?.actions;
                // 브리지는 실패를 던지지 않고 `{ error }`로 답한다: 실패는 기억하지 않고 다음에 다시 묻는다
                if (!Array.isArray(list)) throw new Error(res?.error || 'no action catalog');
                return Object.fromEntries(list.filter((a: { cli?: string }) => a.cli).map((a: { id: string; cli: string }) => [a.id, a.cli]));
            })
            .catch(() => {
                catalog = null;
                return {};
            });
    }
    return catalog;
}

/** `<이름>` 자리 표시는 그대로 둔다 (비밀 값 대신, 사용자가 채운다) */
const PLACEHOLDER = /^<[A-Za-z0-9_.-]+>$/;

/** 셸 한 칸: 안전한 글자만 있으면 그대로, 아니면 작은따옴표로 (POSIX: 안의 '는 '\''). 객체·배열은 JSON */
function arg(value: unknown) {
    const s = value !== null && typeof value === 'object' ? JSON.stringify(value) : String(value ?? '');
    if (PLACEHOLDER.test(s) || /^[A-Za-z0-9_./:@%+=,-]+$/.test(s)) return s;
    return `'${s.replace(/'/g, `'\\''`)}'`;
}

interface FillCliContext {
    server?: unknown;
    values?: Record<string, unknown>;
    extra?: Record<string, unknown>;
}

export function fillCli(template: string, { server, values = {}, extra = {} }: FillCliContext) {
    let line = template.replace('<server>', arg(server));
    line = line.replace(/<([A-Za-z0-9_.-]+)>/g, (m: string, name: string) => (name in values ? arg(values[name]) : m));
    const rest = Object.entries(extra).map(([k, v]) => `${k}=${arg(v)}`);
    return rest.length ? `${line} ${rest.join(' ')}` : line;
}

/**
 * 데몬 split_quoted(src/chat/mod.rs)와 같은 규칙으로 나눈다: 공백으로 나누되, `"`로 시작한 낱말은
 * 뒤에 공백(또는 끝)이 오는 닫는 `"`까지를 한 칸으로 (따옴표는 뗀다)
 */
export function splitQuoted(text: string) {
    const out: string[] = [];
    let rest = text.trimStart();
    while (rest) {
        const ws = rest.search(/\s/);
        const end = ws < 0 ? rest.length : ws;
        const word = rest.slice(0, end);
        if (word.length > 1 && word.startsWith('"') && word.endsWith('"')) {
            out.push(word.slice(1, -1));
            rest = rest.slice(end).trimStart();
            continue;
        }
        if (word.startsWith('"')) {
            const body = rest.slice(1);
            const close = [...body.matchAll(/"(?=\s|$)/g)][0];
            if (close) {
                out.push(body.slice(0, close.index));
                rest = body.slice(close.index + 1).trimStart();
                continue;
            }
        }
        out.push(word);
        rest = rest.slice(end).trimStart();
    }
    return out;
}

/**
 * 명령 화면 입력 한 줄의 CLI 등가. 셸이 먼저 읽으므로 모든 칸을 따옴표로 지킨다.
 * 아는 명령이면 `server run`: 데몬과 같은 규칙으로 나눈 칸마다 한 인자.
 * 아니면 콘솔에 그대로 보내는 `server send`: 줄 전체를 한 인자 (CLI가 공백으로 다시 잇는다).
 */
export function commandCli(
    serverName: string,
    line: string,
    commands: (Pick<CommandField, 'name' | 'aliases' | 'sensitive'> &
        Partial<Pick<CommandField, 'inputs' | 'console_template'>>)[] = [],
) {
    const text = line.trim();
    if (!text) return null;
    const words = splitQuoted(text);
    const { command: known, literals } = commandHint(commands, words);
    if (sensitiveCommand(known)) return null;
    // CLI run은 명령 이름과 인자만 받는다. 하위 문법의 고정 낱말은 양식 이름으로 바꾼다.
    const parts = known && literals.size > 1 ? [known.name, ...words.filter((_, i) => !literals.has(i))] : words;
    const prefix = `saba-chan-cli server ${known ? 'run' : 'send'} ${arg(serverName)}`;
    return known ? `${prefix} ${parts.map(arg).join(' ')}` : `${prefix} ${arg(text)}`;
}

/** 명령 한 줄과 복사 버튼. 내부 키가 보이므로 '명령줄로 하기'를 펼쳐야 보인다 */
export function CliText({ line }: { line: string }) {
    const { t } = useTranslation('gui');
    const [copied, setCopied] = useState(false);
    return (
        <Disclosure
            spot="cli.line"
            className="cli-line"
            summary={
                <>
                    <Icon name="terminal" size="sm" />
                    {t('cli_line.summary')}
                </>
            }
        >
            <code data-tooltip={line}>{line}</code>
            <button
                type="button"
                className="btn btn-ghost btn-sm"
                onClick={async () => {
                    await navigator.clipboard?.writeText(line);
                    setCopied(true);
                    setTimeout(() => setCopied(false), 1500);
                }}
                aria-label={t('cli_line.copy')}
                data-tooltip={copied ? t('cli_line.copied') : t('cli_line.copy')}
            >
                <Icon name={copied ? 'check' : 'copy'} size="sm" />
            </button>
        </Disclosure>
    );
}

interface CliLineProps extends FillCliContext {
    actionId: string;
}

export function CliLine({ actionId, server, values, extra }: CliLineProps) {
    const [template, setTemplate] = useState<string | null>(null);

    useEffect(() => {
        let alive = true;
        loadCatalog().then((map) => alive && setTemplate(map[actionId] || null));
        return () => {
            alive = false;
        };
    }, [actionId]);

    if (!template) return null;
    return <CliText line={fillCli(template, { server, values, extra })} />;
}
