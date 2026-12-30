import { act, fireEvent, render, renderHook, screen } from '@testing-library/react';
import type { ComponentType } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApi } from '../api/createApi';
import { createEventHub } from '../api/events';
import { PopoutConsole as PopoutConsoleImpl } from '../components/servers/PopoutConsole';
import { useMultiConsole } from '../hooks/useMultiConsole';
import { useConsoleStore } from '../stores/useConsoleStore';
import { STATUS_TONE } from '../utils/serverView';
import { required } from './assertions';

/** 시험에 필요한 props만 넘기려고 느슨하게 받는다 */
const PopoutConsole = PopoutConsoleImpl as unknown as ComponentType<Record<string, unknown>>;

const server = { id: 'mc-1', name: 'Survival', module: 'minecraft', status: 'running' };
const state = { lines: [{ id: 1, content: 'Done (3.2s)!', source: 'stdout' }], input: '' };

describe('PopoutConsole', () => {
    afterEach(() => {
        delete (window.api as Partial<typeof window.api>).consolePopin;
    });

    it('상세 화면 콘솔을 그대로 쓰고, 입력칸에 커서를 두며, 다시 띄우기 버튼은 없다', () => {
        window.api.consolePopin = vi.fn(async () => ({ ok: true })) as never;
        const setConsoleInput = vi.fn();
        render(
            <PopoutConsole
                popoutParams={{ instanceId: 'mc-1', name: 'Survival' }}
                server={server}
                state={state}
                openConsole={vi.fn()}
                setConsoleInput={setConsoleInput}
                sendConsoleCommand={vi.fn()}
            />,
        );
        expect(screen.getByText('Done (3.2s)!')).toBeInTheDocument();
        const input = screen.getByRole('textbox');
        expect(document.activeElement).toBe(input);
        fireEvent.change(input, { target: { value: 'list' } });
        expect(setConsoleInput).toHaveBeenCalledWith('mc-1', 'list');
        expect(document.querySelector('.term-popout')).toBeNull();

        fireEvent.click(screen.getByRole('button', { name: 'Bring back: Survival' }));
        expect(window.api.consolePopin).toHaveBeenCalledWith('mc-1');
    });

    it('상단 바는 서버 이름 알약을 보이고, 닫기는 다시 띄우지 않도록 기억하며 닫는다', () => {
        const close = vi.fn(async () => ({ ok: true }));
        Object.assign(window.api, { consolePopoutClose: close });
        render(
            <PopoutConsole
                popoutParams={{ instanceId: 'mc-1', name: 'Survival' }}
                server={server}
                state={state}
                openConsole={vi.fn()}
                setConsoleInput={vi.fn()}
                sendConsoleCommand={vi.fn()}
            />,
        );
        expect(document.querySelector('.pip-title .pip-name')?.textContent).toBe('Survival');
        // 상태 점은 앱의 다른 표시등과 같은 표(STATUS_TONE)를 쓴다
        expect(document.querySelector('.pip-title .pip-dot')?.className).toContain(`tone-${STATUS_TONE.running}`);
        // 되돌리기와 고정은 따로 있는 버튼이다
        expect(document.querySelectorAll('.pip-tools .pip-tool')).toHaveLength(2);
        fireEvent.click(screen.getByRole('button', { name: 'Close' }));
        expect(close).toHaveBeenCalledWith('mc-1', false);
        delete (window.api as unknown as Record<string, unknown>).consolePopoutClose;
    });

    it('켜는 중·끄는 중에는 상태 점이 그 상태의 색으로 깜빡인다', () => {
        render(
            <PopoutConsole
                popoutParams={{ instanceId: 'mc-1', name: 'Survival' }}
                server={{ ...server, status: 'stopping' }}
                state={state}
                openConsole={vi.fn()}
                setConsoleInput={vi.fn()}
                sendConsoleCommand={vi.fn()}
            />,
        );
        const dot = document.querySelector('.pip-title .pip-dot') as HTMLElement;
        expect(dot.classList.contains(`tone-${STATUS_TONE.stopping}`)).toBe(true);
        expect(dot.classList.contains('pulse')).toBe(true);
    });
});

describe('useMultiConsole 따로 띄운 창', () => {
    afterEach(() => useConsoleStore.setState({ consoles: {} }));

    it('여러 서버를 동시에 띄워도 각각 기억하고, 닫힌 것만 지운다', () => {
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        const opened = required(vi.mocked(window.api.onConsolePopoutOpened).mock.lastCall)[0];
        const closed = required(vi.mocked(window.api.onConsolePopoutClosed).mock.lastCall)[0];

        act(() => result.current.openConsole('a', 'A'));
        act(() => {
            opened('a');
            opened('b');
        });
        expect(result.current.consolePopoutIds).toEqual(['a', 'b']);
        // 띄운 창이 따로 읽으니 메인 창의 콘솔은 닫힌다
        expect(useConsoleStore.getState().consoles.a).toBeUndefined();

        act(() => closed('a'));
        expect(result.current.consolePopoutIds).toEqual(['b']);
    });

    it('메인 창이 새로고침되면 이미 떠 있는 분리 창 목록을 받아 온다', async () => {
        window.api.consolePopoutList = vi.fn().mockResolvedValue(['c']) as never;
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        await act(async () => {});
        expect(result.current.consolePopoutIds).toEqual(['c']);
        delete (window.api as Partial<typeof window.api>).consolePopoutList;
    });

    it('콘솔 입력과 새 줄은 훅을 쓰는 화면(App)을 다시 그리지 않는다', () => {
        let renders = 0;
        const { result } = renderHook(() => {
            renders++;
            return useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } });
        });
        act(() => result.current.openConsole('d', 'D'));
        const before = renders;

        act(() => result.current.setConsoleInput('d', 'list'));

        expect(useConsoleStore.getState().consoles.d.input).toBe('list');
        expect(renders).toBe(before);
    });
});

describe('useMultiConsole 닫았다 다시 열기', () => {
    afterEach(() => {
        vi.useRealTimers();
        useConsoleStore.setState({ consoles: {} });
        delete (window.api as Partial<typeof window.api>).managedConsole;
    });

    it('닫기 전에 보낸 읽기 요청이 다시 연 뒤에 돌아와도 줄이 겹치지 않는다', async () => {
        vi.useFakeTimers();
        const pending: ((batch: unknown) => void)[] = [];
        window.api.managedConsole = vi.fn(() => new Promise((resolve) => pending.push(resolve))) as never;
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        const batch = { source: 'managed', lines: [{ id: 1, content: 'hello' }] };

        act(() => result.current.openConsole('e', 'E'));
        await act(async () => vi.advanceTimersByTime(5000));
        expect(pending).toHaveLength(1);

        // 첫 요청이 아직 돌아오지 않은 채 닫았다 다시 연다
        act(() => result.current.closeConsole('e'));
        act(() => result.current.openConsole('e', 'E'));
        await act(async () => vi.advanceTimersByTime(5000));
        expect(pending).toHaveLength(2);

        await act(async () => {
            pending[0](batch);
            pending[1](batch);
        });
        // 옛 루프는 결과를 버리고 멈춘다. 새 루프만 다음 요청을 보낸다
        await act(async () => vi.advanceTimersByTime(5000));
        expect(useConsoleStore.getState().consoles.e.lines.map((l: { content: string; key?: unknown }) => l.content)).toEqual(['hello']);
        expect(pending).toHaveLength(3);
    });
});

describe('useMultiConsole 콘솔 입력', () => {
    afterEach(() => {
        useConsoleStore.setState({ consoles: {} });
        delete (window.api as Partial<typeof window.api>).managedStdin;
        delete (window.api as Partial<typeof window.api>).executeCommand;
    });

    async function send(status: number, code?: string) {
        window.showToast = vi.fn();
        const sent: { path: unknown; command: unknown }[] = [];
        const { api } = createApi({
            hub: createEventHub(),
            invoke: async (name, args) => {
                if (name !== 'daemon_request' || args?.method !== 'POST') return { status: 200, data: { lines: [] } };
                sent.push({ path: args.path, command: (args.body as { command: string }).command });
                if (args.path !== '/api/instance/f/stdin') return { status: 200, data: { success: true } };
                if (!status) return { status, code, error: 'connection lost' };
                return { status, data: { success: false, error: 'stdin error', error_code: code } };
            },
        });
        window.api.managedStdin = api.managedStdin;
        window.api.executeCommand = api.executeCommand;
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        act(() => result.current.openConsole('f', 'F'));
        act(() => result.current.setConsoleInput('f', 'say hi'));
        await act(async () => result.current.sendConsoleCommand('f'));
        act(() => result.current.closeConsole('f'));
        return sent;
    }

    it('민감한 콘솔 입력은 전송 뒤 재호출·대체 출력에 남기지 않는다', async () => {
        window.api.managedStdin = vi.fn().mockResolvedValue({ error_code: 'no_command_path' }) as never;
        window.api.executeCommand = vi
            .fn()
            .mockResolvedValue({ outcome: 'sent', sensitive: true, data: { response: 'private' } }) as never;
        const { result } = renderHook(() =>
            useMultiConsole({ isPopoutMode: false, popoutParams: null, consoleBufferRef: { current: 2000 } }),
        );
        act(() => result.current.openConsole('sec', 'S'));
        act(() => result.current.setConsoleInput('sec', 'account user private'));
        await act(async () => result.current.sendConsoleCommand('sec'));
        expect(JSON.stringify(useConsoleStore.getState().consoles.sec)).not.toContain('private');
        expect(window.api.executeCommand).toHaveBeenCalledWith('sec', expect.objectContaining({ mode: 'console' }));
        act(() => result.current.closeConsole('sec'));
    });

    it.each([
        { status: 0, code: 'ETIMEDOUT' },
        { status: 0, code: 'EOTHER' },
        { status: 504, code: 'remote_timeout' },
        { status: 503, code: 'shutting_down' },
        { status: 502, code: 'rcon_timeout' },
        { status: 502, code: 'rcon_failed' },
        { status: 502, code: undefined },
    ])('$code 응답은 실행 여부를 확인할 수 없어 다시 보내지 않는다', async ({ status, code }) => {
        expect(await send(status, code)).toEqual([{ path: '/api/instance/f/stdin', command: 'say hi' }]);
        expect(vi.mocked(window.showToast)?.mock.calls.map(([message]) => message)).toEqual([
            'Could not confirm the command was sent. Check the console before resending.',
        ]);
    });

    it.each(['stdin_not_supported', 'no_command_path'])('%s일 때만 명령 API를 쓴다', async (code) => {
        expect(await send(409, code)).toEqual([
            { path: '/api/instance/f/stdin', command: 'say hi' },
            { path: '/api/instance/f/command', command: 'say hi' },
        ]);
    });

    it.each([
        [409, 'server_not_running', 'stdin error'],
        [503, 'console_input_full', 'The server is still processing earlier input. Try again shortly.'],
        [502, 'rcon_auth_failed', 'Server rejected the RCON password. Restart the server.'],
    ])('%s %s로 보내지 못한 이유를 한 번 알린다', async (status, code, expected) => {
        expect(await send(status, code)).toHaveLength(1);
        expect(vi.mocked(window.showToast)?.mock.calls.map(([message]) => message)).toEqual([expected]);
    });
});
