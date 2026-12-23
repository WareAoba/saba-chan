import type { ComponentProps, ComponentType } from 'react';
import { act, render, renderHook, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const slotRenders = vi.hoisted(() => ({ count: 0 }));

vi.mock('../components/ExtensionSlot', () => ({
    default: () => {
        slotRenders.count++;
        return null;
    },
    SlotView: () => null,
    useSlotPages: () => [],
}));
vi.mock('../components/servers/ServerConsole', () => ({ ServerConsole: () => null }));
vi.mock('../components/Modals/CommandModal', () => ({ default: () => null }));

import { ServerDetail as ServerDetailFull } from '../components/servers/ServerDetail';
import { PageActiveContext } from '../hooks/usePageActive';
import { useUptime } from '../hooks/useUptime';
import { useServerStore } from '../stores/useServerStore';

// 이 시험이 보는 props만 넘기므로 나머지는 선택으로 느슨하게 받는다
const ServerDetail = ServerDetailFull as unknown as ComponentType<Partial<ComponentProps<typeof ServerDetailFull>>>;

describe('가동 시간 표시', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });
    afterEach(() => {
        vi.useRealTimers();
        Object.defineProperty(document, 'hidden', { value: false, configurable: true });
    });

    it('1초마다 가동 시간 글자만 바뀌고 상세 전체는 다시 그리지 않는다', async () => {
        const now = Math.floor(Date.now() / 1000);
        useServerStore.setState({ modulesLoaded: true });
        const server = { id: 'srv-1', name: 'Uptime', module: 'mc', status: 'running', start_time: now - 7384 };
        const detail = (
            <ServerDetail
                server={server as never}
                moduleData={{ name: 'mc' } as never}
                modules={[]}
                servers={[server] as never}
                consoleProps={{ consoles: {}, popoutOpen: {}, consolePopoutIds: [] } as never}
            />
        );
        const page = (active: boolean) => <PageActiveContext.Provider value={active}>{detail}</PageActiveContext.Provider>;
        const view = render(page(true));
        expect(screen.getAllByText('02:03:04').length).toBeGreaterThan(0);
        const before = slotRenders.count;

        await act(async () => {
            await vi.advanceTimersByTimeAsync(1000);
        });

        expect(screen.getAllByText('02:03:05').length).toBeGreaterThan(0);
        expect(slotRenders.count).toBe(before);

        view.rerender(page(false));
        expect(vi.getTimerCount()).toBe(0);
        await vi.advanceTimersByTimeAsync(10_000);
        view.rerender(page(true));
        expect(screen.getAllByText('02:03:15').length).toBeGreaterThan(0);
    });

    it('여러 곳에 떠도 시계는 하나이고, 숨으면 멈추고 돌아오면 지난 시간을 바로 반영한다', async () => {
        const now = Math.floor(Date.now() / 1000);
        const header = renderHook(() => useUptime(now - 3661, 2));
        const info = renderHook(() => useUptime(now - 3661, 2));
        expect(header.result.current).toBe('01:01:01');
        expect(vi.getTimerCount()).toBe(1);
        header.unmount();
        expect(vi.getTimerCount()).toBe(1);

        const hide = (hidden: boolean) => {
            Object.defineProperty(document, 'hidden', { value: hidden, configurable: true });
            document.dispatchEvent(new Event('visibilitychange'));
        };
        hide(true);
        expect(vi.getTimerCount()).toBe(0);
        await vi.advanceTimersByTimeAsync(60_000);
        expect(info.result.current).toBe('01:01:01');
        await act(async () => hide(false));
        expect(info.result.current).toBe('01:02:01');
        expect(vi.getTimerCount()).toBe(1);
        info.unmount();
        expect(vi.getTimerCount()).toBe(0);
    });

    it('시작 시각이 없으면 시계를 만들지 않고 미래 시각이면 0부터 보인다', () => {
        const clock = renderHook((time: number | null) => useUptime(time, 2), { initialProps: null as number | null });
        expect(clock.result.current).toBeNull();
        expect(vi.getTimerCount()).toBe(0);
        clock.rerender(Math.floor(Date.now() / 1000) + 60);
        expect(clock.result.current).toBe('00:00:00');
    });
});
