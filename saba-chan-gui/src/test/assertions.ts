import { assert, vi } from 'vitest';

/** 테스트에 꼭 필요한 값이 없으면 해당 호출 위치에서 실패한다. */
export function required<T>(value: T): NonNullable<T> {
    assert.exists(value);
    return value;
}

export function toastCalls() {
    return vi.mocked(required(window.showToast)).mock.calls;
}
