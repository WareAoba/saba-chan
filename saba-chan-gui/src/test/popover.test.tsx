import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useRef, useState } from 'react';
import { describe, expect, it } from 'vitest';
import { Popover } from '../components/ui/Popover';
import { clickOutside } from './outside';

function Demo() {
    const [open, setOpen] = useState(false);
    return (
        <>
            <Popover
                open={open}
                onOpenChange={setOpen}
                label="Panel"
                className="demo-pop"
                trigger={
                    <button type="button" aria-label="Open">
                        o
                    </button>
                }
            >
                <button type="button">inside</button>
            </Popover>
            <p>outside</p>
        </>
    );
}

function AnchoredPanel() {
    const [open, setOpen] = useState(false);
    const anchorRef = useRef<HTMLDivElement>(null);
    return (
        <>
            <div ref={anchorRef}>
                <button type="button" onClick={() => setOpen(!open)}>Open</button>
                <button type="button">Neighbor</button>
            </div>
            <Popover open={open} onOpenChange={setOpen} label="Panel" anchorRef={anchorRef}>
                <button type="button">Inside</button>
            </Popover>
            <button type="button">Outside</button>
        </>
    );
}

// 동작은 Radix Popover가 맡는다. 앱 쪽 계약(트리거로 열고 Esc·바깥으로 닫고, 이름 붙은 창, 앱 모양 클래스)만 본다
describe('Popover', () => {
    it('앵커 안의 단추로 열면 포커스가 팝업으로 옮겨 가고 Esc로 닫으면 그 단추로 돌아온다', async () => {
        render(<AnchoredPanel />);
        const opener = screen.getByText('Open');
        opener.focus();
        fireEvent.click(opener);
        const inside = screen.getByText('Inside');
        expect(document.activeElement).toBe(inside);
        fireEvent.keyDown(inside, { key: 'Escape' });
        await waitFor(() => expect(document.activeElement).toBe(opener));
    });

    it('팝업 밖으로 이동한 포커스를 여는 단추가 빼앗지 않는다', async () => {
        render(<AnchoredPanel />);
        const opener = screen.getByText('Open');
        opener.focus();
        fireEvent.click(opener);
        const outside = screen.getByText('Outside');
        await clickOutside(outside);
        outside.focus();
        expect(screen.queryByRole('dialog')).toBeNull();
        expect(document.activeElement).toBe(outside);
    });

    it('트리거로 열면 이름 붙은 작은 창을 앱 모양으로 띄우고 Esc로 닫는다', () => {
        render(<Demo />);
        fireEvent.click(screen.getByLabelText('Open'));
        const dialog = screen.getByRole('dialog', { name: 'Panel' });
        expect(dialog.classList).toContain('saba-popover');
        expect(dialog.classList).toContain('demo-pop');
        expect(screen.getByLabelText('Open').getAttribute('aria-expanded')).toBe('true');
        fireEvent.keyDown(dialog, { key: 'Escape' });
        expect(screen.queryByRole('dialog')).toBeNull();
    });

    it('바깥을 누르면 닫는다', async () => {
        render(<Demo />);
        fireEvent.click(screen.getByLabelText('Open'));
        await clickOutside(screen.getByText('outside'));
        expect(screen.queryByRole('dialog')).toBeNull();
    });
});
