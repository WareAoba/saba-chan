import type { CommandAliasInfo, CommandField, CommandInput } from '../types/daemon';

export type { CommandField };
export const HIDDEN = '••••';

type Fields = { sensitive?: boolean; inputs?: CommandInput[] };
export const sensitiveCommand = (command?: Fields | null) =>
    !!(command?.sensitive || command?.inputs?.some((i) => i.type === 'password'));
export const sensitiveInput = (command: Fields, input: CommandInput) =>
    input.type === 'password' || !!(command.sensitive && !command.inputs?.some((i) => i.type === 'password'));

export const pluginCommand = (c: CommandField) => !!c.group || c.source === 'extension';
export const matchesCommand = (c: CommandField, q: string) =>
    !q || [c.name, c.label, c.group, c.extension, ...(c.aliases || [])].some((s) => s?.toLowerCase().includes(q));

/** 미리보기용 낱말 경계다. 실제 인자 해석과 전송 문장은 데몬이 정한다. */
export const lineParts = (text: string) => text.match(/"[^"]*"(?=\s|$)|\S+|\s+/g) || [];

type HintSource = Pick<CommandField, 'name' | 'aliases'> & { console_template?: string | null };

export function commandHint<T extends HintSource>(commands: T[], words: string[]) {
    const head = words[0]?.toLowerCase();
    const lower = words.map((s) => s.toLowerCase());
    let command =
        commands.find((c) => c.name?.toLowerCase() === head) ??
        commands.find((c) => c.aliases?.some((alias) => alias.toLowerCase() === head));
    let literals = new Set([0]);
    // 입력한 하위 문법의 고정 낱말만 대조한다. 인자 위치에 쓴 값은 후보를 고르는 데 쓰지 않는다.
    if (words.length > 1) {
        for (const field of commands) {
            const template = field.console_template?.trim().toLowerCase().split(/\s+/);
            if (!template || template[0] !== head) continue;
            const fixed = new Set<number>();
            const match = template.every((s, index) => {
                if (s.includes('{')) return true;
                fixed.add(index);
                return lower[index] === s;
            });
            if (match && fixed.size > literals.size) {
                command = field;
                literals = fixed;
            }
        }
    }
    return { command, literals };
}

export function commandOf(commands: CommandField[] | null | undefined, text?: string | null) {
    return commandHint(
        commands || [],
        lineParts(text || '').filter((s) => s.trim()),
    ).command;
}

/** 콘솔은 모듈의 양식 이름과 실제 첫 낱말이 다를 수 있다. */
export function consoleCommand(commands: CommandField[], text: string) {
    if (!text.trim()) return;
    const words = lineParts(text).filter((s) => s.trim());
    const head = words[0].toLowerCase();
    const { command, literals } = commandHint(commands, words);
    if (literals.size > 1) return command;
    const candidates = commands.filter((c) => {
        if (c === command || c.console_heads?.some((h) => h.toLowerCase() === head)) return true;
        const template = c.console_template?.trim().toLowerCase().split(/\s+/);
        return (
            template?.[0] === head &&
            template.every((part, i) => part.includes('{') || !words[i] || words[i].toLowerCase() === part)
        );
    });
    const selected = command ?? candidates[0];
    if (!selected) return;
    // 첫 낱말만으로 구분할 수 없는 경우, 확인과 가림 중 어느 쪽도 빠뜨리지 않는다.
    return {
        ...selected,
        sensitive: candidates.some(sensitiveCommand),
        risk: candidates.some((c) => c.risk === 'danger') ? 'danger' : selected.risk,
    };
}

export function riskOf(commands: CommandField[] | null | undefined, text?: string | null) {
    return commandOf(commands, text)?.risk || 'safe';
}

export const needsConfirm = (commands: CommandField[] | null | undefined, text?: string | null) =>
    riskOf(commands, text) === 'danger';

/** 모듈 목록의 명령(fields)에 command_aliases의 별명을 붙인다. */
export function withCommandAliases(fields: CommandField[] | null | undefined, commandAliases?: Record<string, CommandAliasInfo> | null) {
    return (fields || []).map((c) =>
        c.aliases || !commandAliases?.[c.name]?.aliases ? c : { ...c, aliases: commandAliases[c.name].aliases },
    );
}

/** 양식은 비밀번호 칸만 가린다. 민감한 원문이나 칸 종류를 모르는 요청은 인자 전체를 가린다. */
export function commandDisplay(
    command: ({ name: string } & Fields) | null | undefined,
    line: string,
    args?: Record<string, unknown> | null,
    hidden = false,
) {
    const secret = hidden || sensitiveCommand(command);
    if (!args || !command) return secret ? (command ? [command.name, HIDDEN].join(' ') : HIDDEN) : line;
    if (secret && !command.inputs?.some((i) => i.type === 'password')) return [command.name, HIDDEN].join(' ');
    const fields = (command.inputs ?? []).flatMap((i) => {
        const value = args[i.name];
        if (value == null || value === '') return [];
        return [i.type === 'password' ? HIDDEN : String(value)];
    });
    return [command.name, ...fields].join(' ');
}

export const schedulable = (cmd: CommandField) =>
    !sensitiveCommand(cmd) &&
    (cmd.ready !== false || cmd.reason === 'server_not_running' || cmd.reason === 'no_command_path');
