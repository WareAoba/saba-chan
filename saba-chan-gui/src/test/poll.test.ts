import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { startPoll } from '../utils/poll';

describe('주기 읽기', () => {
    beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] }));
    afterEach(() => {
        vi.useRealTimers();
        Object.defineProperty(document, 'hidden', { value: false, configurable: true });
    });

    it('수동 갱신은 진행 중인 요청 뒤에 하나만 예약하고 숨거나 멈춘 동안에는 실행하지 않는다', async () => {
        const read = vi.fn(async () => {});
        const stop = startPoll(read, 4000, { immediate: false });
        stop.refresh();
        stop.refresh();
        stop.refresh();
        expect(read).toHaveBeenCalledTimes(1);
        await vi.advanceTimersByTimeAsync(0);
        expect(read).toHaveBeenCalledTimes(2);
        expect(vi.getTimerCount()).toBe(1);
        Object.defineProperty(document, 'hidden', { value: true, configurable: true });
        document.dispatchEvent(new Event('visibilitychange'));
        stop.refresh();
        expect(read).toHaveBeenCalledTimes(2);
        stop();
        Object.defineProperty(document, 'hidden', { value: false, configurable: true });
        stop.refresh();
        expect(read).toHaveBeenCalledTimes(2);
        expect(vi.getTimerCount()).toBe(0);
    });

    it('앞 요청이 끝나기 전에는 다음 요청을 보내지 않는다', async () => {
        let resolve: () => void = () => {};
        const fn = vi.fn(() => new Promise<void>((r) => (resolve = r)));
        const stop = startPoll(fn, 1000);
        expect(fn).toHaveBeenCalledTimes(1);
        vi.advanceTimersByTime(5000);
        expect(fn).toHaveBeenCalledTimes(1);
        resolve();
        await Promise.resolve();
        await Promise.resolve();
        vi.advanceTimersByTime(1000);
        expect(fn).toHaveBeenCalledTimes(2);
        stop();
    });

    it('탭이 숨으면 쉬고, 다시 보이면 바로 읽는다', async () => {
        const fn = vi.fn(async () => {});
        const stop = startPoll(fn, 1000);
        await Promise.resolve();
        await Promise.resolve();
        Object.defineProperty(document, 'hidden', { value: true, configurable: true });
        vi.advanceTimersByTime(5000);
        expect(fn).toHaveBeenCalledTimes(1);
        Object.defineProperty(document, 'hidden', { value: false, configurable: true });
        document.dispatchEvent(new Event('visibilitychange'));
        expect(fn).toHaveBeenCalledTimes(2);
        stop();
    });

    it('다음 주기 전에 잠깐 숨겼다 돌아와도 즉시 한 번만 읽는다', async () => {
        const fn = vi.fn(async () => {});
        const stop = startPoll(fn, 60_000);
        await Promise.resolve();
        for (const hidden of [true, false]) {
            Object.defineProperty(document, 'hidden', { value: hidden, configurable: true });
            document.dispatchEvent(new Event('visibilitychange'));
        }
        expect(fn).toHaveBeenCalledTimes(2);
        await vi.advanceTimersByTimeAsync(60_000);
        expect(fn).toHaveBeenCalledTimes(3);
        stop();
    });

    it('창 복귀 때 진행 중인 요청이 있으면 겹치지 않고 끝난 직후 갱신한다', async () => {
        let resolve = () => {};
        const fn = vi.fn(() => new Promise<void>((r) => (resolve = r)));
        const stop = startPoll(fn, 60_000);
        for (const hidden of [true, false, true, false]) {
            Object.defineProperty(document, 'hidden', { value: hidden, configurable: true });
            document.dispatchEvent(new Event('visibilitychange'));
        }
        expect(fn).toHaveBeenCalledTimes(1);
        resolve();
        await Promise.resolve();
        expect(fn).toHaveBeenCalledTimes(2);
        stop();
        resolve();
    });

    it('멈춘 뒤에는 읽지 않는다', async () => {
        const fn = vi.fn(async () => {});
        const stop = startPoll(fn, 1000);
        stop();
        vi.advanceTimersByTime(5000);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(fn).toHaveBeenCalledTimes(1);
    });
});
