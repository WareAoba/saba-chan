import { act, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';

const { connect, init } = vi.hoisted(() => ({
    connect: vi.fn(() => ({ leave: vi.fn() })),
    init: vi.fn<() => Promise<void>>(),
}));

vi.mock('../App', () => ({ App: () => <p>ready</p> }));
vi.mock('../api', () => ({ createWebApi: () => ({ api: {} }) }));
vi.mock('../i18n', () => ({ initI18n: init, startLanguage: () => 'ko' }));
vi.mock('../session', () => ({ createSession: connect }));

it('번역이 없으면 일회용 링크를 공개하거나 쓰지 않고, 재시도에 성공한 뒤 한 번만 연결한다', async () => {
    document.body.innerHTML = '<div id="root"></div>';
    window.location.hash = 'test-only-link';
    let release!: () => void;
    const pending = new Promise<void>((resolve) => {
        release = resolve;
    });
    init.mockRejectedValueOnce(new Error('503')).mockRejectedValueOnce(new Error('503')).mockReturnValue(pending);
    await act(async () => {
        await import('../main');
    });
    const retry = await screen.findByRole('button', { name: '다시 시도' });
    expect(screen.getByRole('alert').textContent).toContain('화면을 불러오지 못했습니다');
    expect(window.location.hash).toBe('');
    expect(document.body.textContent).not.toContain('test-only-link');
    expect([localStorage.length, sessionStorage.length]).toEqual([0, 0]);
    expect(connect).not.toHaveBeenCalled();
    await act(async () => retry.click());
    expect(retry.hasAttribute('disabled')).toBe(false);
    act(() => {
        retry.click();
        retry.click();
    });
    expect(init).toHaveBeenCalledTimes(3);
    expect(retry.hasAttribute('disabled')).toBe(true);
    await act(async () => release());
    await screen.findByText('ready');
    expect(connect).toHaveBeenCalledTimes(1);
    expect(connect).toHaveBeenCalledWith(expect.objectContaining({ link: 'test-only-link' }));
});
