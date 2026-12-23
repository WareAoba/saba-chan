export const initialOf = (name: string | null | undefined) => (name || '?').trim().charAt(0).toUpperCase() || '?';

interface AvatarProps {
    name?: string | null;
    url?: unknown;
    size?: number;
}

export function Avatar({ name, url, size = 36 }: AvatarProps) {
    const edge = `var(--dc-avatar-size, ${size}px)`;
    return (
        <span className="dc-avatar" style={{ width: edge, height: edge }}>
            {typeof url === 'string' && url.startsWith('http') ? (
                // 사진은 끌리지 않는다: 칩을 끌 때 브라우저가 사진만 따로 끌지 않게
                // 지연 로딩하지 않는다: 숨겨 미리 그려 둔 탭(App KeptPage)에서도 미리 받아 탭을 열 때 늦게 뜨지 않게
                <img src={url} alt="" referrerPolicy="no-referrer" draggable={false} />
            ) : (
                initialOf(name)
            )}
        </span>
    );
}
