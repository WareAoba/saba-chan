import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { installOverlayScrollbars } from '../utils/overlayScrollbar';

// 스크롤바는 포인터를 올릴 때가 아니라 사람이 실제로 스크롤할 때만 뜬다
const box = document.createElement('div');
const thumb = () => document.querySelector('.ovs-y') as HTMLElement;
const waitForHidden = () => vi.waitFor(() => expect(thumb()).not.toHaveClass('show'), { timeout: 400 });
const wheel = () => {
    box.dispatchEvent(new Event('wheel', { bubbles: true }));
    box.dispatchEvent(new Event('scroll'));
};

beforeAll(() => {
    box.style.overflowY = 'auto';
    Object.defineProperty(box, 'scrollHeight', { value: 1000, configurable: true });
    Object.defineProperty(box, 'clientHeight', { value: 200 });
    Object.defineProperty(box, 'clientWidth', { value: 300 });
    box.getBoundingClientRect = () => ({ left: 0, top: 0, width: 300, height: 200, right: 300, bottom: 200 }) as DOMRect;
    document.body.appendChild(box);
    document.elementFromPoint = () => box;
    installOverlayScrollbars();
});

afterEach(() => {
    window.dispatchEvent(new Event('blur'));
    vi.useRealTimers();
    document.elementFromPoint = () => box;
    Object.defineProperty(box, 'scrollHeight', { value: 1000 });
    Object.defineProperty(box, 'scrollTop', { value: 0, configurable: true, writable: true });
    document.body.appendChild(box);
    box.replaceChildren();
});

describe('오버레이 스크롤바', () => {
    it('포인터만 올리면 뜨지 않는다', () => {
        box.dispatchEvent(new Event('pointermove', { bubbles: true }));
        expect(thumb().classList.contains('show')).toBe(false);
    });

    it('코드가 스크롤하면 뜨지 않는다 (콘솔 자동 내림 등)', () => {
        box.dispatchEvent(new Event('scroll'));
        expect(thumb().classList.contains('show')).toBe(false);
    });

    it('휠로 스크롤하면 뜬다', () => {
        wheel();
        expect(thumb().classList.contains('show')).toBe(true);
    });

    it('영역 안에서 키보드로 내리면 뜨고 탭을 옮기면 바로 사라진다', () => {
        const child = document.createElement('button');
        box.appendChild(child);
        child.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageDown', bubbles: true }));
        box.dispatchEvent(new Event('scroll'));
        expect(thumb()).toHaveClass('show');
        child.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
        box.dispatchEvent(new Event('scroll'));
        expect(thumb()).not.toHaveClass('show');
    });

    it('시간이 지나 사라진 콘솔 손잡이는 창 크기를 바꿔도 다시 나타나지 않는다', () => {
        vi.useFakeTimers();
        wheel();
        vi.advanceTimersByTime(1500);
        expect(thumb()).not.toHaveClass('show');
        window.dispatchEvent(new Event('resize'));
        expect(thumb()).not.toHaveClass('show');
    });

    it('설정 화면이 콘솔을 가리면 이전 손잡이와 뒤늦은 콘솔 이동은 표시하지 않는다', async () => {
        wheel();
        expect(thumb()).toHaveClass('show');
        document.elementFromPoint = () => document.body;
        box.hidden = true;
        try {
            await waitForHidden();
            window.dispatchEvent(new Event('resize'));
            box.dispatchEvent(new Event('scroll'));
            expect(thumb()).not.toHaveClass('show');
        } finally {
            box.hidden = false;
        }
    });

    it('다른 탭의 클릭이나 휠은 콘솔의 자동 내림을 사용자 스크롤로 만들지 않는다', () => {
        document.body.dispatchEvent(new Event('pointerdown', { bubbles: true }));
        document.body.dispatchEvent(new Event('wheel', { bubbles: true }));
        box.dispatchEvent(new Event('scroll'));
        expect(thumb()).not.toHaveClass('show');
    });

    it('팝업을 닫는 애니메이션 중에 크기가 남아 있어도 손잡이를 다시 띄우지 않는다', async () => {
        const popup = document.createElement('div');
        popup.dataset.state = 'open';
        popup.style.overflowX = popup.style.overflowY = 'visible';
        document.body.appendChild(popup);
        popup.appendChild(box);
        try {
            wheel();
            expect(thumb()).toHaveClass('show');
            popup.dataset.state = 'closed';
            await waitForHidden();
            wheel();
            expect(thumb()).not.toHaveClass('show');
        } finally {
            popup.remove();
        }
    });

    it('내용이 줄어 한 화면에 다 들어오면 손잡이를 즉시 뺀다', async () => {
        wheel();
        expect(thumb()).toHaveClass('show');
        Object.defineProperty(box, 'scrollHeight', { value: 200 });
        box.textContent = '짧은 내용';
        await waitForHidden();
    });

    it('팝업이 열리면 끌던 손잡이를 놓고, 팝업을 닫아도 다시 띄우지 않는다', async () => {
        wheel();
        thumb().dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, bubbles: true }));
        const popup = document.createElement('dialog');
        popup.open = true;
        document.body.appendChild(popup);
        document.elementFromPoint = () => popup;
        await waitForHidden();
        expect(thumb()).not.toHaveClass('drag');
        popup.remove();
        document.elementFromPoint = () => box;
        box.dispatchEvent(new Event('scroll'));
        expect(thumb()).not.toHaveClass('show');
    });

    it('가로로 끌 때는 잡은 포인터만 움직이고, 포커스를 잃으면 끌기를 끝낸다', () => {
        const horizontal = document.querySelector('.ovs-x') as HTMLElement;
        box.style.overflowX = 'auto';
        Object.defineProperty(box, 'scrollWidth', { value: 900, configurable: true });
        try {
            wheel();
            expect(horizontal).toHaveClass('show');
            horizontal.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'mouse', bubbles: true }));
            const move = (pointerId: number) => horizontal.dispatchEvent(new PointerEvent('pointermove', { pointerId, clientX: 100 }));
            move(2);
            expect(box.scrollLeft).toBe(0);
            move(1);
            expect(box.scrollLeft).toBe(300);
            window.dispatchEvent(new Event('blur'));
            move(1);
            expect(horizontal).not.toHaveClass('drag');
            expect(horizontal).not.toHaveClass('show');
            expect(thumb()).not.toHaveClass('show');
        } finally {
            box.scrollLeft = 0;
            box.style.overflowX = '';
            Object.defineProperty(box, 'scrollWidth', { value: 0 });
        }
    });

    it('드래그 중 포인터 캡처를 잃으면 끌기와 자동 숨김 대기가 끝난다', () => {
        vi.useFakeTimers();
        wheel();
        thumb().dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, bubbles: true }));
        expect(thumb()).toHaveClass('drag');
        thumb().dispatchEvent(new PointerEvent('lostpointercapture', { pointerId: 1 }));
        expect(thumb()).not.toHaveClass('drag');
        vi.advanceTimersByTime(1500);
        expect(thumb()).not.toHaveClass('show');
    });
});

// 바깥 상자에 잘린 부분에는 손잡이를 그리지 않는다: 다른 요소 위로 뚫고 나오지 않게
describe('오버레이 스크롤바 자르기', () => {
    it('상단이 화면 밖으로 올라가도 보이는 부분을 스크롤하면 손잡이가 뜬다', () => {
        const initial = box.getBoundingClientRect;
        try {
            box.getBoundingClientRect = () => new DOMRect(0, -80, 300, 200);
            box.scrollTop = 600;
            document.elementFromPoint = (_, y) => y >= 0 ? box : null;
            wheel();
            expect(thumb()).toHaveClass('show');
        } finally {
            box.getBoundingClientRect = initial;
        }
    });

    it.each(['relative', 'fixed'])('바깥 상자(%s) 밖으로 나간 부분을 잘라 낸다', (position) => {
        const outer = document.createElement('div');
        outer.style.position = position;
        outer.style.overflowX = 'hidden';
        outer.style.overflowY = 'hidden';
        Object.defineProperty(outer, 'clientHeight', { value: 100 });
        Object.defineProperty(outer, 'clientWidth', { value: 300 });
        outer.getBoundingClientRect = () => ({ left: 0, top: 0, width: 300, height: 100, right: 300, bottom: 100 }) as DOMRect;
        document.body.appendChild(outer);
        outer.appendChild(box);
        box.dispatchEvent(new Event('wheel', { bubbles: true }));
        box.dispatchEvent(new Event('scroll'));
        // 손잡이 높이 40(200*200/1000), 위에서 0부터: 바깥 상자(높이 100) 안이라 자를 것이 없다
        expect(thumb().style.clipPath).toBe('');
        Object.defineProperty(box, 'scrollTop', { value: 800, configurable: true });
        box.dispatchEvent(new Event('wheel', { bubbles: true }));
        box.dispatchEvent(new Event('scroll'));
        // 맨 아래(160~200)는 바깥 상자 밖이라 통째로 잘려 숨는다
        expect(thumb().classList.contains('show')).toBe(false);
        outer.remove();
    });
});
