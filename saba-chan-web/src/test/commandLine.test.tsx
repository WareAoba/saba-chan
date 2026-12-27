import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { CommandsPanel } from '../components/CommandsPanel';
import { initI18n } from '../i18n';
import { asServer, mockApi } from './mocks';

// 웹 명령 탭도 앱과 같다. 직접 치는 명령은 입력 줄에서 색으로 나누고 안내하며,
// API로 요청하는 명령은 카드를 눌러 칸이 있는 입력 창으로 보낸다
beforeAll(() => initI18n('en'));
afterEach(cleanup);

const input = (name: string, extra: object = {}) => ({ name, label: name, type: 'text', required: true, ...extra });
const mc = {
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
};
const pal = {
    name: 'pal',
    commands: { fields: [{ name: 'announce', label: 'Announce', method: 'rest', inputs: [input('message')] }] },
};

const panel = async (moduleData: object, executeCommand = vi.fn().mockResolvedValue({ data: {} })) => {
    const api = mockApi({ instanceCommands: vi.fn().mockResolvedValue({}), executeCommand });
    const server = asServer({ id: 's1', name: 'S', module: moduleData === mc ? 'mc' : 'pal', status: 'running' });
    await act(async () => render(<CommandsPanel api={api} server={server} moduleData={moduleData} running />));
    return executeCommand;
};

describe('웹 명령 입력', () => {
    it('명령 양식과 원문 모드를 나누고 서버가 민감하다고 한 원문을 기록에 남기지 않는다', async () => {
        const executeCommand = vi
            .fn()
            .mockResolvedValue({ success: true, sensitive: true, outcome: 'sent', message: 'private-value' });
        const api = mockApi({
            instanceCommands: vi.fn().mockResolvedValue({ console: true, commands: [] }),
            executeCommand,
        });
        const server = asServer({ id: 's1', name: 'S', module: 'example', status: 'running' });
        await act(async () => render(<CommandsPanel api={api} server={server} running />));
        fireEvent.keyDown(screen.getByRole('combobox', { name: 'Input mode' }), { key: 'ArrowDown' });
        fireEvent.click(await screen.findByRole('option', { name: 'Raw console' }));
        const line = screen.getByRole('textbox', { name: 'Command' });
        fireEvent.change(line, { target: { value: 'custom private-value' } });
        await act(async () => fireEvent.submit(line.closest('form') as HTMLFormElement));
        expect(executeCommand).toHaveBeenCalledWith('s1', { command: 'custom private-value', mode: 'console' });
        expect(document.body.textContent).not.toContain('private-value');
        expect(document.body.textContent).toContain('Sent · unconfirmed');
    });

    it('서버 명령과 플러그인을 구별하고 비활성 조건과 별명 검색을 지원한다', async () => {
        const api = mockApi({
            instanceCommands: vi.fn().mockResolvedValue({
                console: false,
                commands: [
                    { name: 'one', label: 'Regular', ready: true, risk: 'caution' },
                    {
                        name: 'two',
                        label: 'Added command',
                        group: 'Test add-on',
                        ready: false,
                        reason: 'in_game_only',
                        aliases: ['alternate'],
                    },
                ],
            }),
        });
        const server = asServer({ id: 's1', name: 'S', module: 'example', status: 'running' });
        await act(async () => render(<CommandsPanel api={api} server={server} running />));
        expect(screen.queryByText('Added command')).toBeNull();
        expect(screen.getByRole('button', { name: /Regular/ }).textContent).toContain('Caution');
        fireEvent.click(screen.getByRole('tab', { name: 'Plugins' }));
        fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'alternate' } });
        const item = screen.getByRole('button', { name: /Added command/ }) as HTMLButtonElement;
        expect(item.disabled).toBe(true);
        expect(item.textContent).toMatch(/in.game/i);
    });
    it('직접 치는 명령은 입력 줄에서 칸마다 색을 나누고 이유를 알리며, 친 줄 그대로 보낸다', async () => {
        const exec = await panel(mc);
        const line = screen.getByRole('textbox', { name: 'Command' });
        fireEvent.change(line, { target: { value: 'give Steve diamond 99' } });
        expect([...document.querySelectorAll('.cmdline-hl [class^="tok-"]')].map((e) => e.className)).toEqual([
            'tok-name',
            'tok-ok',
            'tok-ok',
            'tok-bad',
        ]);
        // 틀린 칸은 글자 기호 대신 x 아이콘(tone-bad)으로 알린다
        const status = screen.getByRole('status');
        expect(status.textContent).toBe('amount allows only 1–64. Got: 99');
        expect(status.classList.contains('tone-bad')).toBe(true);
        fireEvent.change(line, { target: { value: 'give Steve diamond 3' } });
        await act(async () => fireEvent.submit(line.closest('form') as HTMLFormElement));
        expect(exec).toHaveBeenCalledWith('s1', { mode: 'form', command: 'give Steve diamond 3' });
    });

    // 서버가 거절한 명령(데몬의 `rejected`)은 성공으로 남기지 않고 까닭을 보인다
    it('서버가 거절한 명령은 실패로 보인다', async () => {
        await panel(mc, vi.fn().mockResolvedValue({ success: true, protocol: 'stdin', rejected: { reason: null } }));
        const line = screen.getByRole('textbox', { name: 'Command' });
        fireEvent.change(line, { target: { value: 'list extra' } });
        await act(async () => fireEvent.submit(line.closest('form') as HTMLFormElement));
        expect(screen.getAllByText('Server rejected the command').length).toBeGreaterThan(0);
        expect((line as HTMLInputElement).value).toBe('list extra');
    });

    it('콘솔 명령 카드도 각 인자 칸을 열고 입력 전에는 전송하지 않는다', async () => {
        const exec = await panel(mc);
        fireEvent.click(screen.getByRole('button', { name: /Give Item/ }));
        expect(screen.getByLabelText(/player/)).toBeTruthy();
        expect(screen.getByRole('spinbutton')).toBeTruthy();
        expect(exec).not.toHaveBeenCalled();
    });

    it('API로 요청하는 명령만 있는 모듈은 입력 줄 없이 카드와 입력 창으로 둔다', async () => {
        const exec = await panel(pal);
        expect(screen.queryByRole('textbox', { name: 'Command' })).toBeNull();
        fireEvent.click(screen.getByRole('button', { name: /Announce/ }));
        fireEvent.change(screen.getByLabelText(/message/), { target: { value: 'hello' } });
        await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Send' })));
        expect(exec).toHaveBeenCalledWith('s1', { mode: 'form', command: 'announce', args: { message: 'hello' } });
    });
});
