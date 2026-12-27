/**
 * #4: 직접 치는 게임(콘솔로 가는 명령)은 입력 줄을 색으로 나누고 무엇이 맞고 틀렸는지 아래에 알린다.
 * API로 요청하는 명령(rest·module)은 누르면 칸이 있는 입력 창이 뜬다. 칸 정보가 없는 모듈은 평범한 입력 줄이다.
 */
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import type { ComponentType } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import CommandModalImpl from '../components/Modals/CommandModal';
import '../i18n';
import { useUIStore } from '../stores/useUIStore';

const CommandModal = CommandModalImpl as unknown as ComponentType<Record<string, unknown>>;

const input = (name: string, extra: object = {}) => ({ name, label: name, type: 'text', required: true, ...extra });
const modules = [
    {
        name: 'mc',
        commands: {
            fields: [
                {
                    name: 'give',
                    label: 'Give Item',
                    method: 'console',
                    inputs: [input('player'), input('item'), input('amount', { type: 'number', min: 1, max: 64 })],
                },
                { name: 'list', label: 'Players', method: 'console', inputs: [] },
            ],
        },
    },
    {
        name: 'pal',
        commands: {
            fields: [
                {
                    name: 'announce',
                    label: 'Announce',
                    method: 'rest',
                    inputs: [input('message', { label: 'Message' })],
                },
            ],
        },
    },
    { name: 'bare', commands: { fields: [] } },
];

const open = (module: string) =>
    render(<CommandModal server={{ id: 's1', name: 'S', module, status: 'running' }} modules={modules} />);

afterEach(() => {
    cleanup();
    useUIStore.setState({ commandHistoryMap: {} });
    delete (window.api as Partial<typeof window.api>).executeCommand;
    delete (window.api as Partial<typeof window.api>).instanceCommands;
});

describe('명령 입력 안내', () => {
    it('원문 위험 명령은 확인 전에도 원문을 노출하지 않고 양식과 구별한다', async () => {
        window.api.instanceCommands = vi.fn().mockResolvedValue({
            console: true,
            commands: [
                {
                    name: 'assign',
                    method: 'module',
                    risk: 'danger',
                    ready: true,
                    console_heads: ['different'],
                    sensitive: true,
                },
            ],
        }) as never;
        window.api.executeCommand = vi.fn().mockResolvedValue({ sensitive: true, outcome: 'confirmed' }) as never;
        await act(async () => open('mc'));
        fireEvent.keyDown(screen.getByRole('combobox', { name: 'Input mode' }), { key: 'ArrowDown' });
        fireEvent.click(await screen.findByRole('option', { name: 'Raw console' }));
        const line = screen.getByRole('textbox', { name: 'Command' });
        fireEvent.change(line, { target: { value: 'different private-value' } });
        fireEvent.keyDown(line, { key: 'Enter' });
        expect(document.body.textContent).not.toContain('private-value');
        expect(window.api.executeCommand).not.toHaveBeenCalled();
        await act(async () => fireEvent.keyDown(line, { key: 'Enter' }));
        expect(window.api.executeCommand).toHaveBeenCalledWith('s1', {
            mode: 'console',
            command: 'different private-value',
        });
        expect(JSON.stringify(useUIStore.getState().commandHistoryMap)).not.toContain('private-value');
    });

    it('플러그인이 비활성화된 경우 명령과 구분해 상태를 알린다', async () => {
        window.api.instanceCommands = vi.fn().mockResolvedValue({
            commands: [],
            components: [{ name: 'Extra tools', status: 'disabled', enabled: false }],
        }) as never;
        await act(async () => open('mc'));
        fireEvent.click(screen.getByRole('tab', { name: 'Plugins' }));
        expect(screen.getByText(/Extra tools.*Disabled/)).toBeTruthy();
    });
    it('비밀번호를 양식으로 전송하고 결과와 기록, 미리보기에는 남기지 않는다', async () => {
        const account = {
            name: 'account',
            method: 'console',
            ready: true,
            label: 'Add account',
            sensitive: true,
            aliases: ['invite'],
            inputs: [input('user'), input('pass', { type: 'password' })],
        };
        window.api.instanceCommands = vi.fn().mockResolvedValue({ commands: [account], console: true }) as never;
        window.api.executeCommand = vi.fn().mockResolvedValue({
            outcome: 'sent',
            sensitive: true,
            data: { response: 'private-value' },
            output: { text: 'private-value' },
        }) as never;
        await act(async () => open('mc'));
        const line = screen.getByRole('textbox', { name: 'Command' });
        fireEvent.change(line, { target: { value: 'invite Alex private-value' } });
        expect(document.body.textContent).not.toContain('private-value');
        fireEvent.click(screen.getByRole('option', { name: /Add account/ }));
        fireEvent.change(screen.getByLabelText(/user/), { target: { value: 'Alex' } });
        const password = screen.getByLabelText(/pass/);
        expect(password).toHaveAttribute('type', 'password');
        fireEvent.change(password, { target: { value: '  private-value  ' } });
        await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Execute' })));
        expect(window.api.executeCommand).toHaveBeenCalledWith('s1', {
            mode: 'form',
            command: 'account',
            args: { user: 'Alex', pass: '  private-value  ' },
        });
        expect(useUIStore.getState().commandHistoryMap.s1[0]).toMatchObject({
            command: 'account Alex ••••',
            outcome: 'sent',
        });
        expect(JSON.stringify(useUIStore.getState().commandHistoryMap)).not.toContain('private-value');
        expect(document.body.textContent).not.toContain('private-value');
    });

    it('플러그인 명령의 별명과 지원 조건을 표시하고 수동으로 다시 조회한다', async () => {
        window.api.instanceCommands = vi.fn().mockResolvedValue({
            console: true,
            commands: [
                {
                    name: 'new-item',
                    group: 'Extension',
                    aliases: ['spawn-it'],
                    label: 'Add item',
                    ready: false,
                    reason: 'unsupported_version',
                },
            ],
        }) as never;
        await act(async () => open('mc'));
        fireEvent.click(screen.getByRole('tab', { name: 'Plugins' }));
        fireEvent.change(screen.getByRole('textbox', { name: 'Command' }), { target: { value: 'spawn-it' } });
        const option = screen.getByRole('option', { name: /Add item/ });
        expect(option).toHaveAttribute('aria-disabled', 'true');
        expect(option.textContent).toMatch(/version/);
        await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Refresh commands' })));
        expect(window.api.instanceCommands).toHaveBeenLastCalledWith('s1', true);
    });

    it('직접 치는 명령은 칸마다 색을 나누고, 틀린 칸의 이유를 알린다', () => {
        open('mc');
        fireEvent.change(screen.getByRole('textbox'), { target: { value: 'give Steve diamond 99' } });
        expect([...document.querySelectorAll('.cmdline-hl [class^="tok-"]')].map((e) => e.className)).toEqual([
            'tok-name',
            'tok-ok',
            'tok-ok',
            'tok-bad',
        ]);
        expect(screen.getByRole('status').textContent).toBe('amount allows only 1–64. Got: 99');
    });

    it('빠진 칸을 알리고, 다 채우면 보낼 수 있다고 알린다', () => {
        open('mc');
        const line = screen.getByRole('textbox');
        fireEvent.change(line, { target: { value: 'give Steve ' } });
        expect(screen.getByRole('status').textContent).toBe('Enter item too.');
        fireEvent.change(line, { target: { value: 'give Steve diamond 3' } });
        expect(screen.getByRole('status').textContent).toBe('Ready to send. Press Enter to send.');
    });

    // WebKit(맥·리눅스 웹뷰)은 변환을 확정하는 Enter를 조합이 끝난 뒤 keyCode 229로 보낸다
    it('IME 변환을 확정하는 Enter는 명령을 보내지 않는다', async () => {
        window.api.executeCommand = vi.fn().mockResolvedValue({ data: {} }) as never;
        open('mc');
        const line = screen.getByRole('textbox');
        fireEvent.change(line, { target: { value: 'say こんにちは' } });
        fireEvent.keyDown(line, { key: 'Enter', keyCode: 229 });
        expect(window.api.executeCommand).not.toHaveBeenCalled();
        fireEvent.keyDown(line, { key: 'Enter', keyCode: 13 });
        await screen.findByRole('button', { name: /say こんにちは/ });
        expect(window.api.executeCommand).toHaveBeenCalledTimes(1);
    });

    it('목록에 없는 입력은 자동으로 원문으로 바꾸지 않고 데몬이 양식을 판정한다', async () => {
        window.api.executeCommand = vi.fn().mockResolvedValue({ data: {} }) as never;
        open('mc');
        const line = screen.getByRole('textbox');
        fireEvent.change(line, { target: { value: 'tp Steve Alex' } });
        expect(screen.getByRole('status').textContent).toMatch(/No matching commands/);
        fireEvent.keyDown(line, { key: 'Enter' });
        await screen.findByRole('button', { name: /tp Steve Alex/ });
        expect(window.api.executeCommand).toHaveBeenCalledWith('s1', { mode: 'form', command: 'tp Steve Alex' });
    });

    it('원문 전송 중 연결이 끊기면 입력을 기록이나 오류에 남기지 않는다', async () => {
        window.api.instanceCommands = vi.fn().mockResolvedValue({ commands: [], console: true }) as never;
        window.api.executeCommand = vi
            .fn()
            .mockResolvedValue({ error_code: 'ETIMEDOUT', error: 'private-value' }) as never;
        await act(async () => open('mc'));
        fireEvent.keyDown(screen.getByRole('combobox', { name: 'Input mode' }), { key: 'ArrowDown' });
        fireEvent.click(await screen.findByRole('option', { name: 'Raw console' }));
        const line = screen.getByRole('textbox', { name: 'Command' });
        fireEvent.change(line, { target: { value: 'unlisted private-value' } });
        await act(async () => fireEvent.keyDown(line, { key: 'Enter' }));
        const history = useUIStore.getState().commandHistoryMap.s1;
        expect(history).toHaveLength(1);
        expect(JSON.stringify(history)).not.toContain('private-value');
    });

    it('API로 요청하는 명령은 누르면 칸이 있는 입력 창이 뜨고, 칸 값을 이름 붙여 보낸다', async () => {
        window.api.executeCommand = vi.fn().mockResolvedValue({ data: {} }) as never;
        open('pal');
        fireEvent.click(screen.getByRole('option', { name: /Announce/ }));
        expect(screen.getByLabelText(/Message/)).toHaveFocus();
        const send = screen.getByRole('button', { name: 'Execute' });
        expect((send as HTMLButtonElement).disabled).toBe(true);
        fireEvent.change(screen.getByLabelText(/Message/), { target: { value: 'hello all' } });
        fireEvent.click(send);
        await screen.findByRole('button', { name: /announce hello all/ });
        expect(window.api.executeCommand).toHaveBeenCalledWith('s1', {
            mode: 'form',
            command: 'announce',
            args: { message: 'hello all' },
        });
        expect(useUIStore.getState().commandHistoryMap.s1[0].command).toBe('announce hello all');
        expect(screen.getByRole('textbox', { name: 'Command' })).toHaveFocus();
    });

    it('칸 정보가 없는 모듈은 평범한 입력 줄로 둔다 (안내 없음)', () => {
        open('bare');
        fireEvent.change(screen.getByRole('textbox'), { target: { value: 'anything goes' } });
        expect(screen.queryByRole('status')).toBeNull();
    });
});
