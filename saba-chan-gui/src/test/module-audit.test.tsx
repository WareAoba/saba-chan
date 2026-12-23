import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    clearModuleAuditCache,
    ExtensionAuditNotice,
    ModuleAuditNotice,
} from '../components/servers/ModuleAuditNotice';

describe('ModuleAuditNotice (데몬 M12)', () => {
    afterEach(() => {
        cleanup();
        delete (window.api as Partial<typeof window.api>).moduleAudit;
        delete (window.api as Partial<typeof window.api>).extensionAudit;
        clearModuleAuditCache();
    });

    it('연결 함수가 없거나 선언 밖 사용이 없으면 아무것도 안 그린다', async () => {
        const { container, rerender } = render(<ModuleAuditNotice moduleName="game" />);
        expect(container.innerHTML).toBe('');
        window.api.moduleAudit = vi.fn().mockResolvedValue({ declared: {}, findings: [], undeclared: [] });
        rerender(<ModuleAuditNotice moduleName="other" />);
        await waitFor(() => expect(window.api.moduleAudit).toHaveBeenCalledWith('other'));
        expect(container.innerHTML).toBe('');
    });

    it('선언하지 않은 능력을 경고하고, 펼치면 파일:줄을 보여 준다', async () => {
        window.api.moduleAudit = vi.fn().mockResolvedValue({
            undeclared: [
                { permission: 'network', file: 'lifecycle.py', line: 12, detail: 'urllib.request' },
                { permission: 'network', file: 'lifecycle.py', line: 40, detail: 'socket' },
                { permission: 'spawn_process', file: 'helper.py', line: 3, detail: 'subprocess.run' },
            ],
        });
        render(<ModuleAuditNotice moduleName="game" />);
        expect(await screen.findByText(/uses undeclared capabilities/)).toBeTruthy();
        expect(screen.getByText(/network access, running other programs/)).toBeTruthy();
        fireEvent.click(screen.getByRole('button', { name: 'Details (3)' }));
        expect(screen.getByText('helper.py:3')).toBeTruthy();
    });

    it('익스텐션도 같은 모양으로 경고하고, 실패한 검사는 다시 묻는다', async () => {
        window.api.extensionAudit = vi
            .fn()
            .mockResolvedValueOnce({ success: false, error: 'boom' })
            .mockResolvedValue({ undeclared: [{ permission: 'dynamic_code', file: 'main.py', line: 7 }] });
        const { container, unmount } = render(<ExtensionAuditNotice extId="music" name="Music" />);
        await waitFor(() => expect(window.api.extensionAudit).toHaveBeenCalledTimes(1));
        // 검사하지 못했으면 깨끗하다고 보이지 않게 알린다
        expect(
            await screen.findByText(
                "Code check failed for 'Music'. It is checked again on next open.",
            ),
        ).toBeTruthy();
        expect(container.querySelector('.tone-warn')).toBeNull();
        unmount();
        render(<ExtensionAuditNotice extId="music" name="Music" />);
        expect(await screen.findByText("Extension 'Music' uses undeclared capabilities")).toBeTruthy();
        expect(screen.getAllByText(/running dynamic code/).length).toBeGreaterThan(0);
        expect(window.api.extensionAudit).toHaveBeenCalledWith('music');
    });

    it('캐시를 비운 뒤 이전 검사가 실패해도 새 검사 결과는 재사용한다', async () => {
        let finish: (result: object) => void = () => {};
        const old = new Promise<object>((resolve) => { finish = resolve; });
        window.api.moduleAudit = vi.fn().mockReturnValueOnce(old).mockResolvedValue({ undeclared: [] });
        const view = render(<ModuleAuditNotice moduleName="game" />);
        await act(async () => clearModuleAuditCache());
        await act(async () => finish({ error: 'offline' }));
        view.unmount();
        await act(async () => render(<ModuleAuditNotice moduleName="game" />));
        expect(window.api.moduleAudit).toHaveBeenCalledTimes(2);
    });

    it('캐시를 비우면 떠 있는 경고도 다시 묻고, 파일 단위 항목은 줄 번호 없이 보인다', async () => {
        window.api.moduleAudit = vi
            .fn()
            .mockResolvedValueOnce({ undeclared: [] })
            .mockResolvedValue({ undeclared: [{ permission: 'opaque_code', file: 'helper.pyc', line: 0 }] });
        render(<ModuleAuditNotice moduleName="game" />);
        await waitFor(() => expect(window.api.moduleAudit).toHaveBeenCalledTimes(1));
        act(() => clearModuleAuditCache());
        expect((await screen.findAllByText(/compiled code with no source/)).length).toBeGreaterThan(0);
        fireEvent.click(screen.getByRole('button', { name: 'Details (1)' }));
        expect(screen.getByText('helper.pyc')).toBeTruthy();
    });
});
