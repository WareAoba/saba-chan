import { describe, expect, it, vi } from 'vitest';
import { applyInstanceUpdate } from '../hooks/useInstanceMaintenance';

// 문구가 있는 키만 번역하고, 없으면 i18next처럼 defaultValue를 돌려준다
const texts: Record<string, string> = { 'errors.update_pending': '이미 진행 중' };
const t = ((key: string, opts?: Record<string, unknown>) =>
    key === 'events.server_update_apply_failed' ? `${opts?.name}: ${opts?.error}` : (texts[key] ?? opts?.defaultValue)) as never;

describe('게임 서버 업데이트 시작 실패 알림', () => {
    it('데몬의 영어 문장 대신 오류 코드의 번역 문구를 보인다', async () => {
        window.showToast = vi.fn();
        window.api.instanceApplyUpdate = vi
            .fn()
            .mockResolvedValue({ success: false, error: 'An update of this server is already under way', error_code: 'update_pending' });
        expect(await applyInstanceUpdate({ id: 'a', name: 'A', provisioning: false }, vi.fn(), t)).toBe(false);
        expect(window.showToast).toHaveBeenCalledWith('A: 이미 진행 중', 'error', 5000, undefined);
    });

    it('번역 문구가 없는 코드는 데몬 문장을 그대로 보인다', async () => {
        window.showToast = vi.fn();
        window.api.instanceApplyUpdate = vi.fn().mockResolvedValue({ success: false, error: 'boom', error_code: 'other' });
        await applyInstanceUpdate({ id: 'a', name: 'A', provisioning: false }, vi.fn(), t);
        expect(window.showToast).toHaveBeenCalledWith('A: boom', 'error', 5000, undefined);
    });
});
