import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { AppearanceTab } from '../components/Modals/settings/AppearanceTab';
import { ConsoleTab } from '../components/Modals/settings/ConsoleTab';
import { TroubleshootTab } from '../components/Modals/settings/TroubleshootTab';
import i18n from '../i18n';
import { THEME_DEFAULTS } from '../utils/themeManager';

vi.mock('../components/Modals/WindowBackdropSetting', () => ({ WindowBackdropSetting: () => null }));
vi.mock('../components/DiagnosticsPanel', () => ({ DiagnosticsPanel: () => null }));

afterEach(() => {
    vi.restoreAllMocks();
});

it('같은 설정이 두 곳에 있어도 누른 제목에 해당하는 스위치만 바꾼다', () => {
    const first = vi.fn();
    const second = vi.fn();
    const props = {
        customTheme: THEME_DEFAULTS,
        handleResetTheme: vi.fn(),
        handleThemeChange: vi.fn(),
        selectedTheme: 'auto' as const,
    };
    render(
        <>
            <AppearanceTab {...props} handleCustomThemeChange={first} />
            <AppearanceTab {...props} handleCustomThemeChange={second} />
        </>,
    );
    fireEvent.click(screen.getAllByText(i18n.t('gui:settings_modal.gradient_label'))[1]);
    expect(first).not.toHaveBeenCalled();
    expect(second).toHaveBeenCalledWith({ useGradient: !THEME_DEFAULTS.useGradient });
});

it('콘솔 배경 제목을 누르면 해당 색상 선택기가 열린다', () => {
    render(<ConsoleTab customTheme={THEME_DEFAULTS} handleCustomThemeChange={vi.fn()} />);
    const title = i18n.t('gui:settings_modal.console_bg_label');
    const trigger = screen.getByRole('button', { name: title });
    fireEvent.click(screen.getByText(title));
    expect(trigger).toHaveAttribute('aria-expanded', 'true');
});

it('접힌 GUI 시험은 버튼으로 열고 닫으며 접힌 동안 내부 버튼은 탭 순서에서 빠진다', () => {
    const props = { devMode: true, setGuiTestOpen: vi.fn(), handleUninstall: vi.fn() };
    const { rerender } = render(<TroubleshootTab {...props} guiTestOpen={false} />);
    const toggle = screen.getByRole('button', { name: 'GUI Test', expanded: false });
    expect(toggle).toBeInstanceOf(HTMLButtonElement);
    const panel = document.getElementById(toggle.getAttribute('aria-controls') ?? '');
    expect(panel).toHaveAttribute('inert');
    fireEvent.click(toggle);
    expect(props.setGuiTestOpen).toHaveBeenCalledWith(true);
    rerender(<TroubleshootTab {...props} guiTestOpen />);
    expect(panel).not.toHaveAttribute('inert');
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    fireEvent.click(toggle);
    expect(props.setGuiTestOpen).toHaveBeenLastCalledWith(false);
});
