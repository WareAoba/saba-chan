import type { ApiBody } from '../types/daemon';

/**
 * window.api 결과가 실패인지. 브리지는 실패하면 error를 싣고(api/daemon `failureBody`),
 * 데몬 본문은 실패면 success:false·error·error_code를 싣는다. ok:false는 셸 명령(업데이터 띄우기·창)의 결과다.
 * 명령 라우트는 서버가 거절한 명령(모듈의 실패 모양)에 `rejected`를 싣는다.
 */
export const failed = (res: ApiBody | null | undefined) =>
    !res ||
    res.ok === false ||
    res.success === false ||
    res.outcome === 'failed' ||
    res.outcome === 'rejected' ||
    Boolean(res.error || res.error_code || res.rejected);
