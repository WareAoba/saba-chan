import { useSyncExternalStore } from 'react';
import { startPoll } from '../utils/poll';

// 머리와 정보 탭에 함께 보이더라도 창마다 시계 하나만 돌린다.
const listeners = new Set<() => void>();
let stop: (() => void) | undefined;

function subscribe(listener: () => void) {
    listeners.add(listener);
    stop ??= startPoll(
        () => {
            for (const update of listeners) update();
        },
        1000,
        { immediate: false },
    );
    return () => {
        listeners.delete(listener);
        if (!listeners.size) {
            stop?.();
            stop = undefined;
        }
    };
}

const currentSecond = () => Math.floor(Date.now() / 1000);
const idle = () => () => undefined;

/** 시작 시각은 epoch 초. 앱은 시간을 두 자리 이상, 웹은 한 자리부터 표시한다. */
export function useUptime(startTime: number | null, hourDigits: 1 | 2 = 1) {
    const now = useSyncExternalStore(startTime ? subscribe : idle, currentSecond);
    if (!startTime) return null;
    const elapsed = Math.max(0, now - startTime);
    const h = String(Math.floor(elapsed / 3600)).padStart(hourDigits, '0');
    const m = String(Math.floor((elapsed % 3600) / 60)).padStart(2, '0');
    const s = String(elapsed % 60).padStart(2, '0');
    return `${h}:${m}:${s}`;
}
