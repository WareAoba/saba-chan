import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { AddonMenuCard } from '../components/Modals/AddonVersions';
import { DataTransferSection } from '../components/Modals/DataTransferSection';
import NoticeModal from '../components/Modals/NoticeModal';
import { ContextMenuProvider } from '../components/ui/ContextMenu';
import i18n from '../i18n';
import { refreshNotices } from '../utils/noticeInbox';

it('데이터 이전의 레이블이 같은 창에 있는 스위치만 바꾼다', () => {
    render(
        <>
            <DataTransferSection />
            <DataTransferSection />
        </>,
    );
    const label = i18n.t('gui:data_transfer.secrets_label');
    const [first, second] = screen.getAllByRole('checkbox', { name: label });
    fireEvent.click(screen.getAllByText(label)[1]);
    expect(first).not.toBeChecked();
    expect(second).toBeChecked();
});

it('알림을 여는 단추와 지우는 단추를 따로 사용할 수 있다', async () => {
    const onClose = vi.fn();
    const onUpdate = vi.fn();
    const notice = { id: 1, at: 1700000300, level: 'info', source: 'Saba', message: 'Update ready', action: 'openUpdateModal', read: true };
    const remove = vi.fn().mockResolvedValue({ success: true });
    vi.stubGlobal('api', {
        noticesList: vi.fn().mockResolvedValue({ success: true, notices: [notice], unread: 0 }),
        noticesRead: vi.fn().mockResolvedValue({ success: true }),
        noticeRemove: remove,
    });
    try {
        await refreshNotices();
        await act(async () => {
            render(<NoticeModal isOpen onClose={onClose} onOpenUpdateModal={onUpdate} />);
        });
        const action = screen.getByRole('button', { name: /Update ready/ });
        expect(within(action).queryByRole('button')).toBeNull();
        action.focus();
        expect(action).toHaveFocus();
        fireEvent.click(action);
        expect(onUpdate).toHaveBeenCalledOnce();
        expect(remove).not.toHaveBeenCalled();
        await act(async () => fireEvent.click(screen.getByRole('button', { name: i18n.t('gui:notice_modal.dismiss') })));
        expect(remove).toHaveBeenCalledWith(1);
        expect(onUpdate).toHaveBeenCalledOnce();
        expect(screen.getByRole('button', { name: i18n.t('gui:modals.close') })).toHaveFocus();
    } finally {
        vi.unstubAllGlobals();
    }
});

it('설치 카드의 아이콘 단추에서 메뉴를 열고 화살표와 Enter로 선택할 수 있다', () => {
    const onSelect = vi.fn();
    render(
        <ContextMenuProvider>
            <AddonMenuCard name="Demo" icon={null} items={() => [{ id: 'pick', label: 'Choose version', onSelect }]}>
                Demo
            </AddonMenuCard>
        </ContextMenuProvider>,
    );
    const trigger = screen.getByRole('button', { name: 'Demo' });
    trigger.focus();
    fireEvent.click(trigger);
    expect(screen.getByRole('menuitem', { name: 'Choose version' })).toBeInTheDocument();
    fireEvent.keyDown(trigger, { key: 'ArrowDown' });
    fireEvent.keyDown(trigger, { key: 'Enter' });
    expect(onSelect).toHaveBeenCalledOnce();
    expect(trigger).toHaveFocus();
});
