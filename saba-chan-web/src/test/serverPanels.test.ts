import { useUptime } from '@gui/hooks/useUptime';
import { renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { resultText } from '../components/CommandsPanel';
import { commandArgs, mergeCommands } from '../components/commands';
import { sabaPatch, sabaValues } from '../components/SabaSettings';

describe('사바쨩 설정', () => {
    const server = {
        memory_limit_mb: 4096,
        game_chat: 'keyword',
        game_chat_keyword: '!',
        module_settings: { stop_timeout: 30, auto_restart: 'false' },
        effective: { auto_restart: false, restart_on_unknown_exit: true },
    };

    it('저장된 값을 칸 값으로 읽고, 재시작 칸은 데몬이 실제로 쓰는 값(effective)을 따른다', () => {
        expect(sabaValues(server)).toEqual({
            memory_limit_mb: '4096',
            stop_timeout: '30',
            game_chat: 'keyword',
            game_chat_keyword: '!',
            auto_restart: false,
            restart_on_unknown_exit: true,
            controllers_only: false,
        });
    });

    it('effective 를 싣지 않는 예전 데몬이면 재시작 칸을 저장된 값으로 읽는다', () => {
        const old = { module_settings: { auto_restart: 'false', restart_on_unknown_exit: true } };
        expect(sabaValues(old)).toMatchObject({ auto_restart: false, restart_on_unknown_exit: true });
        expect(sabaValues({})).toMatchObject({ auto_restart: true, restart_on_unknown_exit: false });
    });

    it('바꾼 칸만 보내고, 비운 숫자 칸은 null 로 보낸다', () => {
        const values = { ...sabaValues(server), memory_limit_mb: '', auto_restart: true, game_chat_keyword: ' ! ' };
        expect(sabaPatch(sabaValues(server), values)).toEqual({ memory_limit_mb: null, auto_restart: true });
    });

    it('바뀐 것이 없으면 빈 객체', () => {
        expect(sabaPatch(sabaValues(server), sabaValues(server))).toEqual({});
    });

    it('다른 곳에서 바뀐 값은 고친 것으로 보지 않는다 (기준값과만 비교)', () => {
        const opened = sabaValues(server);
        const changedElsewhere = { ...server, memory_limit_mb: 8192 };
        expect(sabaPatch(opened, opened)).toEqual({});
        expect(sabaPatch(sabaValues(changedElsewhere), opened)).toEqual({ memory_limit_mb: '4096' });
    });
});

describe('게임 명령', () => {
    it('데몬이 준 위험도와 실행 조건이 정적 기본값보다 앞선다', () => {
        const catalog = [
            { name: 'kick', risk: 'caution', ready: false, reason: 'unsupported_version' },
            { name: 'wipe', source: 'extension', risk: 'caution' },
            { name: 'nuke', source: 'extension', risk: 'danger' },
        ];
        const own = [{ name: 'kick', risk: 'danger', inputs: [{ name: 'player' }] }];
        expect(mergeCommands(catalog as never, own as never)).toEqual([
            {
                name: 'kick',
                risk: 'caution',
                inputs: [{ name: 'player' }],
                ready: false,
                reason: 'unsupported_version',
            },
            { name: 'wipe', source: 'extension', risk: 'caution' },
            { name: 'nuke', source: 'extension', risk: 'danger' },
        ]);
        expect(mergeCommands(null, own as never)).toBe(own);
    });

    it('빈 칸은 빼고 숫자 칸은 숫자로, 켜고 끄는 칸은 참거짓으로 보낸다', () => {
        const inputs = [
            { name: 'player', type: 'text' },
            { name: 'minutes', type: 'number' },
            { name: 'silent', type: 'boolean' },
            { name: 'reason', type: 'text' },
        ];
        expect(commandArgs(inputs as never, { player: ' Steve ', minutes: '5', silent: true, reason: '' })).toEqual({
            player: 'Steve',
            minutes: 5,
            silent: true,
        });
        expect(
            commandArgs(
                [
                    { name: 'on', type: 'boolean', required: true },
                    { name: 'opt', type: 'boolean' },
                ] as never,
                {},
            ),
        ).toEqual({
            on: false,
        });
    });
});

describe('명령 결과', () => {
    it('전송 안내보다 게임의 실제 응답을 보인다', () => {
        expect(resultText({ message: 'Sent over RCON: list', data: { response: 'There are 2 players online' } })).toBe(
            'There are 2 players online',
        );
        expect(resultText({ message: 'ok', data: { players: 2 } })).toBe('{"players":2}');
        expect(resultText({ message: 'Sent' })).toBe('Sent');
    });
});

describe('켜진 시간', () => {
    it('시작 시각(초) → 시:분:초', () => {
        vi.useFakeTimers();
        try {
            vi.setSystemTime((1000 + 3600 * 2 + 14 * 60 + 5) * 1000);
            const clock = renderHook((time: number | null) => useUptime(time), { initialProps: 1000 as number | null });
            expect(clock.result.current).toBe('2:14:05');
            clock.rerender(null);
            expect(clock.result.current).toBeNull();
        } finally {
            vi.useRealTimers();
        }
    });
});

describe('버튼', () => {
    it('기다리는 동안은 disabled={false} 를 넘겨도 누를 수 없다', async () => {
        const { renderToStaticMarkup } = await import('react-dom/server');
        const { createElement } = await import('react');
        const { Button } = await import('../components/ui');
        expect(renderToStaticMarkup(createElement(Button, { busy: true, disabled: false }, 'x'))).toContain('disabled');
    });
});
