import type { Ref } from 'react';

/** 시작 애니메이션과 첫 실행 가이드에서 같은 캐릭터와 회전 링을 쓴다. */
export function OpeningLogo({ logoRef }: { logoRef?: Ref<HTMLDivElement> }) {
    return (
        <div ref={logoRef} className="loading-logo-container" aria-hidden="true">
            <i className="glow-blur" />
            <i className="glow-ring" />
            <i className="glow-mask" />
            <img src="./title.png" alt="" className="loading-logo-img" />
        </div>
    );
}
