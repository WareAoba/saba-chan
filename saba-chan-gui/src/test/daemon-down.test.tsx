import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ServersPage as ServersPageImpl } from '../components/servers/ServersPage';
import { useSabaBubble } from '../stores/useSabaBubble';
import { useUIStore } from '../stores/useUIStore';
import type { ComponentType } from 'react';

/** 시험에 필요한 props만 넘기려고 느슨하게 받는다 */
const ServersPage = ServersPageImpl as unknown as ComponentType<Record<string, unknown>>;

const page = (servers: unknown[]) => (
    <ServersPage servers={servers} modules={[]} onAddServer={vi.fn()} drag={{ cardRefs: { current: {} } }} />
);

describe('데몬이 꺼져 있을 때 서버 화면', () => {
    afterEach(() => {
        cleanup();
        useUIStore.setState({ backgroundDaemonStatus: 'checking' });
    });

    it('서버가 비어 있으면 "서버 없음" 대신 데몬 연결 안내를 보인다', async () => {
        useUIStore.setState({ backgroundDaemonStatus: 'stopped' });
        await act(async () => render(page([])));
        expect(screen.queryByText(/No servers added|아직 서버가/)).toBeNull();
        // 잠든 사바쨩 + 깨우기
        expect(screen.getByText("Shh! She's still asleep…!")).toBeTruthy();
    });

    it('다시 시작 버튼이 데몬을 다시 띄운다', async () => {
        useUIStore.setState({ backgroundDaemonStatus: 'error' });
        window.api.daemonRestart = vi.fn().mockResolvedValue({ success: true }) as never;
        render(page([]));
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /Wake up/ }));
        });
        expect(window.api.daemonRestart).toHaveBeenCalled();
    });

    it('깨우기에 실패하면 깨운 표시를 남기지 않는다 (뒤늦은 졸린 사바쨩이 뜨지 않게)', async () => {
        useUIStore.setState({ backgroundDaemonStatus: 'stopped' });
        window.api.daemonRestart = vi.fn().mockResolvedValue({ success: false, error: 'no' }) as never;
        render(page([]));
        await act(async () => {
            fireEvent.click(screen.getByRole('button', { name: /Wake up/ }));
        });
        expect(useSabaBubble.getState().wokeAt).toBe(0);
    });

    it('데몬이 살아 있으면 원래 빈 화면이다', async () => {
        useUIStore.setState({ backgroundDaemonStatus: 'running' });
        await act(async () => render(page([])));
        expect(screen.getByText('No servers added')).toBeTruthy();
    });
});
