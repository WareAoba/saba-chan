import type { ComponentProps, ComponentType } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { required } from './assertions';

vi.mock('../components/ExtensionSlot', () => ({ default: () => null, SlotView: () => null, useSlotPages: () => [] }));

import { ServerRow as ServerRowFull } from '../components/servers/ServerRow';
import { useServerStore } from '../stores/useServerStore';

// 이 시험이 보는 props만 넘기므로 나머지는 선택으로 느슨하게 받는다
const ServerRow = ServerRowFull as unknown as ComponentType<Partial<ComponentProps<typeof ServerRowFull>>>;

const row = (server: Record<string, unknown>, props: ComponentProps<typeof ServerRow> = {}) =>
    render(
        <ServerRow
            server={server as never}
            index={0}
            moduleData={{ name: 'mc', game_name: 'Minecraft' } as never}
            onSelect={() => {}}
            onStart={() => {}}
            onStop={() => {}}
            onPointerDown={() => {}}
            skipNextClick={{ current: false }}
            {...props}
        />,
    );

describe('서버 목록 한 줄', () => {
    it.each(['Enter', ' '])('시작 버튼의 %s 입력을 상세 열기가 가로채지 않는다', (key) => {
        useServerStore.setState({ modulesLoaded: true });
        const onSelect = vi.fn();
        const onStart = vi.fn();
        row({ id: 'a', name: 'A', module: 'mc', status: 'stopped' }, { onSelect, onStart });
        const start = screen.getByRole('button', { name: 'A Start' });
        start.focus();
        // jsdom은 키의 기본 동작을 실행하지 않으므로, 취소되지 않은 뒤 이어지는 클릭을 보낸다.
        expect(fireEvent.keyDown(start, { key })).toBe(true);
        fireEvent.click(start);
        expect(onSelect).not.toHaveBeenCalled();
        expect(onStart).toHaveBeenCalledExactlyOnceWith('a');
        fireEvent.click(screen.getByRole('button', { name: /^A\s*Minecraft/ }));
        expect(onSelect).toHaveBeenCalledExactlyOnceWith('a');
    });

    it('접속자 수가 있으면 상태 글자 대신 접속자 수를 보이고, 상태는 툴팁에 남긴다', () => {
        useServerStore.setState({ modulesLoaded: true });
        row({ id: 'a', name: 'A', module: 'mc', status: 'running', players: { online: 3, max: 20 } });
        const players = screen.getByText('3/20').closest('.server-row-players');
        expect(required(players).getAttribute('data-tooltip')).toContain('3/20');
        expect(document.querySelector('.server-row-sub .status-chip')).toBeNull();
    });

    it('접속자 수가 없으면 상태 글자를 보인다', () => {
        useServerStore.setState({ modulesLoaded: true });
        row({ id: 'b', name: 'B', module: 'mc', status: 'stopped' });
        expect(document.querySelector('.server-row-sub .status-chip')).not.toBeNull();
        expect(document.querySelector('.server-row-players')).toBeNull();
    });

    // 정지된 서버는 오류처럼 빨갛지 않고 회색이다
    it('정지된 서버는 회색(idle)으로 보인다', () => {
        useServerStore.setState({ modulesLoaded: true });
        row({ id: 'c', name: 'C', module: 'mc', status: 'stopped' });
        expect(required(document.querySelector('.server-row-dot')).classList.contains('tone-idle')).toBe(true);
        expect(required(document.querySelector('.server-row-sub .status-chip')).classList.contains('tone-idle')).toBe(true);
    });
});
