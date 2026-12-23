/**
 * `fn`을 `ms`마다 부른다. 앞 요청이 끝난 뒤에야 다음을 잡아서 느린 연결에 요청이 쌓이지 않고,
 * 창·탭이 숨어 있는 동안은 쉬었다가 다시 보이면 바로 읽는다. 멈추는 함수를 돌려준다.
 * 반환값의 refresh()는 보일 때만 바로 읽는다. 읽는 중 여러 번 불러도 한 번만 더 읽는다.
 * `immediate: false`면 처음 읽기를 `ms` 뒤로 미룬다. `ms`가 함수면 다음 읽기를 잡을 때마다 묻는다 (앱·웹 공용)
 */
export function startPoll(
    fn: () => unknown,
    ms: number | (() => number),
    { immediate = true }: { immediate?: boolean } = {},
) {
    const gap = typeof ms === 'function' ? ms : () => ms;
    let stopped = false;
    let running = false;
    let resume = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const tick = async () => {
        timer = null;
        if (stopped || running || document.hidden) return;
        running = true;
        do {
            resume = false;
            try {
                await fn();
            } catch {
                // 한 번 실패해도 다음 주기에 다시 읽는다
            }
        } while (resume && !stopped && !document.hidden);
        running = false;
        if (!stopped && !document.hidden) timer = setTimeout(tick, gap());
    };
    const refresh = () => {
        if (stopped || document.hidden) return;
        if (timer !== null) clearTimeout(timer);
        if (running) resume = true;
        else void tick();
    };
    const onVisibility = () => {
        if (document.hidden) {
            if (timer !== null) clearTimeout(timer);
            timer = null;
        } else if (timer === null) {
            refresh();
        }
    };
    document.addEventListener('visibilitychange', onVisibility);
    if (immediate) tick();
    else if (!document.hidden) timer = setTimeout(tick, gap());
    const stop = () => {
        stopped = true;
        if (timer !== null) clearTimeout(timer);
        document.removeEventListener('visibilitychange', onVisibility);
    };
    return Object.assign(stop, { refresh });
}

/** 스트림을 열지 못했거나 끊긴 뒤 다시 열어 보기까지 (ms). 그동안은 조회로 읽는다 (앱·웹 공용) */
export const STREAM_RETRY_MS = 30_000;

/** 스트림을 연다. 닫는 함수를 주고, 열지 못했으면(던짐·거절·스트림이 없는 브리지) null */
export function connectStream(open: () => unknown): Promise<(() => void) | null> {
    return Promise.resolve()
        .then(open)
        .then(
            (c) => (typeof c === 'function' ? (c as () => void) : null),
            () => null,
        );
}
