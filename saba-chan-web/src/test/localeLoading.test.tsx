import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../App';
import i18n, { initI18n, setLanguage } from '../i18n';
import { useApp } from '../store';

const delay = vi.hoisted(() => {
    let release!: () => void;
    const wait = new Promise<void>((resolve) => {
        release = resolve;
    });
    return { wait, release };
});

vi.mock('@locales/de/web.json', async (original) => {
    await delay.wait;
    return original();
});
vi.mock('@locales/fr/web.json', () => {
    throw new Error('503');
});

beforeEach(() => {
    localStorage.clear();
    useApp.setState({ toasts: [] });
});
afterEach(cleanup);

it('선택한 번역을 받지 못하면 저장한 언어를 바꾸지 않고 영어로 연결한다', async () => {
    localStorage.setItem('saba-web.language', 'fr');
    await initI18n();
    expect(i18n.language).toBe('en');
    expect(document.title).toBe('Saba-chan Web');
    expect(localStorage.getItem('saba-web.language')).toBe('fr');
});

it('이전 선택의 번역이 늦게 도착해도 마지막에 선택한 언어를 유지한다', async () => {
    await initI18n('en');
    const first = setLanguage('de');
    await setLanguage('ko');
    delay.release();
    await first;
    expect(document.documentElement.lang).toBe('ko');
    expect(i18n.language).toBe('ko');
    expect(localStorage.getItem('saba-web.language')).toBe('ko');
});

it('언어 전환 중 통신 오류가 나면 기존 언어로 실패를 표시한다', async () => {
    await initI18n('en');
    useApp.setState({ session: { phase: 'closed', reason: 'no_link', expiresAt: null, hostId: null, warning: false } });
    render(<App session={null} />);
    fireEvent.click(screen.getByRole('button', { name: 'Language EN' }));
    fireEvent.click(screen.getByRole('menuitemradio', { name: 'Français' }));
    expect(await screen.findByText(i18n.t('errors.generic'))).toBeTruthy();
    expect(i18n.language).toBe('en');
    expect(localStorage.getItem('saba-web.language')).toBeNull();
});
