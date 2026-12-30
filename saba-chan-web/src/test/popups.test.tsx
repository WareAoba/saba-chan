import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useState } from 'react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { ServersTab } from '../components/ServersTab';
import { ConfirmHost, Sheet } from '../components/ui';
import { initI18n } from '../i18n';
import { useApp, useData } from '../store';
import { asServers, mockApi } from './mocks';

beforeAll(() => initI18n('ko'));

function Host() {
    const [open, setOpen] = useState(false);
    return (
        <>
            <button type="button" onClick={() => setOpen(true)}>
                열기
            </button>
            {open && (
                <Sheet title="서버 추가" onClose={() => setOpen(false)}>
                    <button type="button" onClick={() => useApp.getState().ask({ title: '추가할까요?' })}>
                        추가
                    </button>
                </Sheet>
            )}
            <ConfirmHost />
        </>
    );
}

// 겹치는 창은 화면 기준으로 떠야 한다. 들어오는 움직임이 transform을 남기는 상자 안에 있으면
// position: fixed가 그 상자를 기준으로 놓여 긴 화면의 맨 아래에 붙는다
describe('겹치는 창', () => {
    it('정지 대상을 읽고 취소에 초점을 둔다. Esc로 닫으면 원래 버튼에서 계속한다', async () => {
        const instanceStop = vi.fn();
        useData.setState({
            serversLoaded: true,
            servers: asServers([{ id: 's1', name: '야생 서버', module: 'mc', status: 'running' }]),
        });
        const { container } = render(
            <>
                <ServersTab api={mockApi({ instanceStop })} />
                <ConfirmHost />
            </>,
        );
        container.id = 'root';
        const trigger = screen.getByRole('button', { name: '야생 서버 정지' });
        trigger.focus();
        fireEvent.click(trigger);
        const dialog = screen.getByRole('dialog', { name: '“야생 서버” 정지할까요?', description: /연결이 끊깁니다/ });
        expect(container.inert).toBe(true);
        const cancel = screen.getByRole('button', { name: '취소' });
        expect(document.activeElement).toBe(cancel);
        fireEvent.keyDown(cancel, { key: 'Tab', shiftKey: true });
        expect(document.activeElement).toBe(screen.getByRole('button', { name: '서버 정지' }));
        fireEvent.keyDown(dialog, { key: 'Escape' });
        await waitFor(() => expect(document.activeElement).toBe(trigger));
        expect(container.inert).toBe(false);
        expect(instanceStop).not.toHaveBeenCalled();
    });

    it('확인창을 닫으면 그 아래 시트가 다시 활성화되고, 두 번째 Esc로만 시트를 닫는다', async () => {
        const { container } = render(<Host />);
        container.id = 'root';
        const trigger = screen.getByRole('button', { name: '열기' });
        trigger.focus();
        fireEvent.click(trigger);
        const sheet = screen.getByRole('dialog', { name: '서버 추가' });
        expect(sheet.hasAttribute('aria-describedby')).toBe(false);
        expect(document.activeElement).toBe(screen.getByRole('button', { name: '닫기' }));
        const action = screen.getByRole('button', { name: '추가' });
        action.focus();
        fireEvent.click(action);
        expect(screen.getAllByRole('dialog')).toHaveLength(1);
        const confirm = screen.getByRole('dialog', { name: '추가할까요?' });
        expect(confirm.hasAttribute('aria-describedby')).toBe(false);
        expect(sheet.parentElement?.inert).toBe(true);
        await act(async () => fireEvent.keyDown(confirm, { key: 'Escape' }));
        await waitFor(() => expect(document.activeElement).toBe(action));
        expect(container.inert).toBe(true);
        expect(screen.getByRole('dialog')).toBe(sheet);
        expect(sheet.parentElement?.inert).toBe(false);
        fireEvent.keyDown(action, { key: 'Escape' });
        await waitFor(() => expect(document.activeElement).toBe(trigger));
        expect(container.inert).toBe(false);
    });

    it('시트는 body 바로 아래에 그린다 (움직이는 화면 상자 안에 두지 않는다)', () => {
        const { container } = render(
            <div className="view">
                <Sheet title="Announce" onClose={() => {}}>
                    <input aria-label="Message" />
                </Sheet>
            </div>,
        );
        expect(container.querySelector('.scrim')).toBeNull();
        const scrim = document.querySelector('.scrim');
        expect(scrim?.parentElement).toBe(document.body);
        expect(screen.getByRole('button', { name: '닫기' })).toBeTruthy();
    });

    it('들어오는 움직임은 끝난 뒤 transform을 남기지 않는다 (fill-mode both 금지)', () => {
        const css = readFileSync(resolve(__dirname, '../styles.css'), 'utf8');
        // transform을 움직이는 keyframes 이름
        const moving = [...css.matchAll(/@keyframes\s+([\w-]+)\s*\{([^}]*\{[^}]*\})*[^}]*\}/g)]
            .filter((m) => m[0].includes('transform'))
            .map((m) => m[1]);
        const offenders = [...css.matchAll(/animation:\s*([\w-]+)[^;]*\bboth\b/g)]
            .map((m) => m[1])
            .filter((name) => moving.includes(name));
        expect(offenders).toEqual([]);
    });
});
