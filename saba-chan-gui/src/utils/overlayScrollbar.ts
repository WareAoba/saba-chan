// 앱 전체 오버레이 스크롤바.
// 기본 스크롤바는 CSS(base.css)에서 숨기고, 사람이 실제로 스크롤한 영역 위에만
// 얇은 손잡이 하나를 띄운다 (포인터를 올리기만 해서는 뜨지 않는다).
// 손잡이는 내용 위에 겹쳐 그려서 레이아웃을 밀지 않는다.

const HIDE_MS = 900;
const MIN_THUMB = 24;
const EDGE = 2;
/** 휠·터치·키·끌기 뒤 이 시간 안의 스크롤만 사람이 한 것으로 본다 (콘솔 자동 내림 같은 코드 스크롤은 손잡이를 띄우지 않는다) */
const INTENT_MS = 800;

const scrollableY = (el: HTMLElement) => {
    if (el.scrollHeight <= el.clientHeight + 1) return false;
    const o = getComputedStyle(el).overflowY;
    return o === 'auto' || o === 'scroll';
};
const scrollableX = (el: HTMLElement) => {
    if (el.scrollWidth <= el.clientWidth + 1) return false;
    const o = getComputedStyle(el).overflowX;
    return o === 'auto' || o === 'scroll';
};

/**
 * 스크롤 영역 중 화면에 실제로 보이는 사각형: 창과, 내용을 잘라 내는 바깥 상자들(overflow가 visible이 아닌 것)의 안쪽과 겹치는 부분.
 * 손잡이를 이 안으로만 그려 다른 요소 위로 뚫고 나오지 않게 한다
 */
function visibleRect(el: HTMLElement, r: DOMRect) {
    let left = Math.max(0, r.left);
    let top = Math.max(0, r.top);
    let right = Math.min(window.innerWidth, r.right);
    let bottom = Math.min(window.innerHeight, r.bottom);
    for (let p = el.parentElement; p && p !== document.body && p !== document.documentElement; p = p.parentElement) {
        const cs = getComputedStyle(p);
        if (cs.overflowX === 'visible' && cs.overflowY === 'visible') {
            if (cs.position === 'fixed') break;
            continue;
        }
        const pr = p.getBoundingClientRect();
        const pl = pr.left + p.clientLeft;
        const pt = pr.top + p.clientTop;
        if (cs.overflowX !== 'visible') {
            left = Math.max(left, pl);
            right = Math.min(right, pl + p.clientWidth);
        }
        if (cs.overflowY !== 'visible') {
            top = Math.max(top, pt);
            bottom = Math.min(bottom, pt + p.clientHeight);
        }
        if (cs.position === 'fixed') break;
    }
    return { left, top, right, bottom };
}

/** 손잡이 상자(x, y, w, h) 중 보이는 사각형 밖을 잘라 낸다. 다 잘리면 false */
function clipTo(thumb: HTMLElement, x: number, y: number, w: number, h: number, v: ReturnType<typeof visibleRect>) {
    const l = Math.max(0, v.left - x);
    const t = Math.max(0, v.top - y);
    const r = Math.max(0, x + w - v.right);
    const b = Math.max(0, y + h - v.bottom);
    if (l + r >= w || t + b >= h) return false;
    thumb.style.clipPath = l || t || r || b ? `inset(${t}px ${r}px ${b}px ${l}px round 999px)` : '';
    return true;
}

/** 모달에 덮였는지 확인할 때도 창과 바깥 상자 안에 남은 부분만 검사한다. */
function measure(el: HTMLElement) {
    if (!el.isConnected || el.closest('[hidden], [inert], [data-state="closed"]')) return;
    const r = el.getBoundingClientRect();
    const vis = visibleRect(el, r);
    const { left, top, right, bottom } = vis;
    if (left >= right || top >= bottom) return;
    const hit = document.elementFromPoint((left + right) / 2, top + Math.min((bottom - top) / 2, 20));
    if (el.contains(hit)) return { r, vis };
}

export function installOverlayScrollbars() {
    if (typeof document === 'undefined' || document.documentElement.dataset.overlayScroll) return;
    document.documentElement.dataset.overlayScroll = 'on';

    const make = (axis: 'x' | 'y') => {
        const t = document.createElement('div');
        t.className = `ovs-thumb ovs-${axis}`;
        t.setAttribute('aria-hidden', 'true');
        document.body.appendChild(t);
        return t;
    };
    const ty = make('y');
    const tx = make('x');

    let target: HTMLElement | null = null;
    let hideTimer: ReturnType<typeof setTimeout> | undefined;
    let frame = 0;
    let drag: { thumb: HTMLElement; id: number; start: number; scroll: number } | null = null;
    let intent: { source: WeakRef<Node>; at: number } | null = null;

    const stopDrag = () => {
        if (!drag) return;
        const { thumb, id } = drag;
        drag = null;
        thumb.classList.remove('drag');
        if (thumb.hasPointerCapture?.(id)) thumb.releasePointerCapture(id);
    };

    const hide = (fade = false) => {
        intent = null;
        if (!target) return;
        clearTimeout(hideTimer);
        cancelAnimationFrame(frame);
        frame = 0;
        changes.disconnect();
        sizes?.disconnect();
        stopDrag();
        target = null;
        for (const t of [ty, tx]) {
            t.classList.remove('show');
            if (!fade) t.hidden = true;
        }
    };

    const place = (el = target) => {
        if (!el) return;
        const bounds = measure(el);
        if (!bounds) {
            if (el === target) hide();
            return;
        }
        if (el !== target) {
            target = el;
            watch(el);
        }
        const { r, vis } = bounds;
        // 손잡이 폭 (CSS의 6px와 margin -6px: 오른쪽·아래 끝에서 안쪽으로 들어온 자리)
        const T = 6;
        // 세로
        if (scrollableY(el)) {
            const ch = el.clientHeight;
            const h = Math.max(MIN_THUMB, (ch * ch) / el.scrollHeight);
            const max = el.scrollHeight - ch;
            const top = r.top + el.clientTop + (max > 0 ? (el.scrollTop / max) * (ch - h) : 0);
            ty.style.transform = `translate(${r.left + el.clientLeft + el.clientWidth - EDGE}px, ${top}px)`;
            ty.style.height = `${h}px`;
            const x = r.left + el.clientLeft + el.clientWidth - EDGE - T;
            if (clipTo(ty, x, top, T, h, vis)) ty.classList.add('show');
            else ty.classList.remove('show');
        } else ty.classList.remove('show');
        // 가로
        if (scrollableX(el)) {
            const cw = el.clientWidth;
            const w = Math.max(MIN_THUMB, (cw * cw) / el.scrollWidth);
            const max = el.scrollWidth - cw;
            const left = r.left + el.clientLeft + (max > 0 ? (el.scrollLeft / max) * (cw - w) : 0);
            tx.style.transform = `translate(${left}px, ${r.top + el.clientTop + el.clientHeight - EDGE}px)`;
            tx.style.width = `${w}px`;
            const y = r.top + el.clientTop + el.clientHeight - EDGE - T;
            if (clipTo(tx, left, y, w, T, vis)) tx.classList.add('show');
            else tx.classList.remove('show');
        } else tx.classList.remove('show');
        ty.hidden = !ty.classList.contains('show');
        tx.hidden = !tx.classList.contains('show');
        if (ty.hidden && tx.hidden) return hide();
        if (drag?.thumb.hidden) stopDrag();
    };

    // 손잡이를 표시하는 동안에만 내용과 상위 창을 감시한다. 숨은 탭도 원래 크기를 유지할 수 있다.
    const refresh = () => {
        if (!target || frame) return;
        frame = requestAnimationFrame(() => {
            frame = 0;
            place();
        });
    };
    const changes = new MutationObserver(refresh);
    const sizes = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(refresh);
    const watch = (el: HTMLElement) => {
        changes.disconnect();
        sizes?.disconnect();
        sizes?.observe(el);
        const attributeFilter = ['hidden', 'inert', 'aria-hidden', 'class', 'style', 'open', 'data-state'];
        changes.observe(el, { childList: true, subtree: true, attributeFilter, characterData: true });
        for (let p = el.parentElement; p; p = p.parentElement) {
            changes.observe(p, { childList: true, attributeFilter });
        }
    };

    const scheduleHide = (): void => {
        clearTimeout(hideTimer);
        hideTimer = setTimeout(() => {
            if (drag || ty.matches(':hover') || tx.matches(':hover')) {
                place();
                if (target) scheduleHide();
            } else hide(true);
        }, HIDE_MS);
    };

    // 입력을 받은 영역과 그 바깥의 스크롤 상자에만 해당 입력을 인정한다.
    const remember = (e: Event) => {
        if (e.target instanceof Node) intent = { source: new WeakRef(e.target), at: performance.now() };
    };
    const reset = () => hide();
    const capture = { passive: true, capture: true };
    document.addEventListener('wheel', remember, capture);
    document.addEventListener('touchmove', remember, capture);
    document.addEventListener('pointerdown', (e) => {
        if (e.target !== ty && e.target !== tx) hide();
    }, capture);
    document.addEventListener('pointermove', (e) => {
        if (e.buttons === 1 && !drag) remember(e);
    }, capture);
    const SCROLL_KEYS = new Set(['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'PageUp', 'PageDown', 'Home', 'End', ' ']);
    document.addEventListener('keydown', (e) => {
        if (SCROLL_KEYS.has(e.key)) remember(e);
        else if (e.key === 'Escape' || e.key === 'Tab') hide();
    }, capture);

    document.addEventListener(
        'scroll',
        (e) => {
            const el = e.target;
            if (!(el instanceof HTMLElement) || el === document.body || el === document.documentElement) return;
            if (drag && el !== target) return;
            const user = intent && performance.now() - intent.at < INTENT_MS && el.contains(intent.source.deref() ?? null);
            if (el !== target && !user) return;
            place(el);
            if (target === el && (drag || user)) scheduleHide();
        },
        true,
    );
    window.addEventListener('resize', reset);
    window.addEventListener('blur', reset);
    document.addEventListener('visibilitychange', reset);

    for (const thumb of [ty, tx]) {
        const vertical = thumb === ty;
        thumb.addEventListener('pointerdown', (e) => {
            if (!target || drag || e.button !== 0) return;
            e.preventDefault();
            thumb.setPointerCapture?.(e.pointerId);
            thumb.classList.add('drag');
            drag = {
                thumb,
                id: e.pointerId,
                start: vertical ? e.clientY : e.clientX,
                scroll: vertical ? target.scrollTop : target.scrollLeft,
            };
        });
        thumb.addEventListener('pointermove', (e) => {
            if (!target || drag?.thumb !== thumb || drag.id !== e.pointerId) return;
            const size = vertical ? target.clientHeight : target.clientWidth;
            const extent = vertical ? target.scrollHeight : target.scrollWidth;
            const length = Math.max(MIN_THUMB, (size * size) / extent);
            const ratio = (extent - size) / Math.max(1, size - length);
            if (vertical) target.scrollTop = drag.scroll + (e.clientY - drag.start) * ratio;
            else target.scrollLeft = drag.scroll + (e.clientX - drag.start) * ratio;
        });
        const up = (e: PointerEvent) => {
            if (drag?.thumb !== thumb || drag.id !== e.pointerId) return;
            stopDrag();
            scheduleHide();
        };
        thumb.addEventListener('pointerup', up);
        thumb.addEventListener('pointercancel', up);
        thumb.addEventListener('lostpointercapture', up);
    }
}
