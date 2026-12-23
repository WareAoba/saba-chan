import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { GuideCard } from '../components/guides/GuideCard';
import { useGuideStore } from '../components/guides/guides';
import { DesktopOverlay } from '../components/shell/DesktopOverlay';
import Toast from '../components/Toast/Toast';
import { Segmented, SegmentedChoice } from '../components/ui/StatusChip';

vi.mock('../components/shell/ServerQuickList', () => ({ useQuickServers: () => ({ servers: [], run: vi.fn() }) }));
vi.mock('../components/ExtensionSlot', () => ({ default: () => <button type="button">Extension</button> }));

describe('패널 키보드 조작', () => {
    afterEach(() => {
        cleanup();
        vi.useRealTimers();
        vi.restoreAllMocks();
        useGuideStore.setState(useGuideStore.getInitialState());
    });

    const items = [
        { id: 'a', label: 'A' },
        { id: 'b', label: 'B' },
    ];
    it('세그먼트 탭의 좌우 방향키는 포커스만 옮기고, 누르면 한 번 선택한다', async () => {
        const onChange = vi.fn();
        render(<Segmented items={items} value="a" onChange={onChange} ariaLabel="Page" />);
        const [a, b] = screen.getAllByRole('tab');
        act(() => a.focus());
        fireEvent.keyDown(a, { key: 'ArrowLeft' });
        await waitFor(() => expect(b).toHaveFocus());
        expect(onChange).not.toHaveBeenCalled();
        fireEvent.click(b);
        expect(onChange.mock.calls).toEqual([['b']]);
    });

    it('세그먼트 설정은 방향키로 이동하면서 한 번 선택한다', async () => {
        const onChange = vi.fn();
        render(<SegmentedChoice items={items} value="a" onChange={onChange} ariaLabel="Mode" />);
        const [a, b] = screen.getAllByRole('radio');
        act(() => a.focus());
        fireEvent.keyDown(a, { key: 'ArrowRight' });
        fireEvent.keyUp(a, { key: 'ArrowRight' });
        await waitFor(() => expect(b).toHaveFocus());
        expect(onChange.mock.calls).toEqual([['b']]);
    });

    it('가이드 목록에 포커스를 두고 Esc로 닫으면 더 보기로 돌려준다', async () => {
        useGuideStore.setState({
            guides: [{ id: 'test', title: 'Guide A', group: 'start', icon: 'save', summary: '', steps: [], done: false, new: false, step: 0 }],
        });
        vi.spyOn(useGuideStore.getState(), 'refreshGuides').mockResolvedValue(undefined);
        render(<GuideCard />);
        fireEvent.click(screen.getByRole('button', { name: 'Guides' }));
        const more = screen.getByRole('button', { name: 'More' });
        more.focus();
        fireEvent.click(more);
        const dialog = screen.getByRole('dialog', { name: 'Guides' });
        expect(dialog.contains(document.activeElement)).toBe(true);
        fireEvent.keyDown(dialog, { key: 'Escape' });
        await waitFor(() => expect(more).toHaveFocus());
        expect(screen.queryByRole('dialog')).toBeNull();
    });

    it('토스트 닫기와 실행은 각각 독립된 단추다', () => {
        vi.useFakeTimers();
        const action = { label: 'Undo', onClick: vi.fn() };
        render(<Toast />);
        const show = () => {
            act(() => {
                window.showToast?.('Saved', 'info', 0, { action });
            });
        };
        show();
        const close = screen.getByRole('button', { name: /Saved.*Close/ });
        const undo = screen.getByRole('button', { name: 'Undo' });
        expect(close.contains(undo)).toBe(false);
        close.focus();
        expect(close).toHaveFocus();
        fireEvent.click(close);
        act(() => {
            vi.advanceTimersByTime(310);
        });
        expect(screen.queryByText('Saved')).toBeNull();
        expect(action.onClick).not.toHaveBeenCalled();
        show();
        fireEvent.click(screen.getByRole('button', { name: 'Undo' }));
        expect(action.onClick).toHaveBeenCalledTimes(1);
    });

    it('오버레이 앱 열기와 메뉴를 키보드로 쓰며 익스텐션의 단추는 별개다', () => {
        const overlayAction = vi.fn();
        const overlayMenu = vi.fn();
        const previous = window.api;
        window.api = { ...previous, overlayAction, overlayMenu, overlayFit: vi.fn(), onOverlayScale: vi.fn() };
        try {
            render(<DesktopOverlay />);
            const open = screen.getByRole('button', { name: 'Open Saba-chan' });
            expect(within(open).queryByRole('button')).toBeNull();
            const extension = screen.getByRole('button', { name: 'Extension' });
            fireEvent.pointerDown(extension, { button: 0 });
            fireEvent.pointerUp(extension, { button: 0 });
            expect(overlayAction).not.toHaveBeenCalled();
            open.focus();
            fireEvent.click(open, { detail: 0 });
            expect(overlayAction).toHaveBeenCalledWith('open_app');
            fireEvent.keyDown(open, { key: 'F10', shiftKey: true });
            expect(overlayMenu).toHaveBeenCalledTimes(1);
        } finally {
            window.api = previous;
        }
    });
});
