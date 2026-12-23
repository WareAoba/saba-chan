import clsx from 'clsx';
import { RadioGroup, Tabs } from 'radix-ui';
import type { ComponentProps, ReactNode } from 'react';

/**
 * 상태 점 + 글자 (gui-design-reference §8 status-chip, N4: 색·점·글자 3중 표시)
 * tone: ok | stop | warn | info | idle
 */
interface StatusChipProps {
    tone?: 'ok' | 'stop' | 'warn' | 'info' | 'idle';
    label: ReactNode;
    detail?: ReactNode;
    pulse?: boolean;
    className?: string;
    title?: string;
}

export function StatusChip({ tone = 'idle', label, detail, pulse = false, className, title }: StatusChipProps) {
    return (
        <span className={clsx('status-chip', `tone-${tone}`, { pulse }, className)} data-tooltip={title}>
            <span className="status-chip-dot" aria-hidden="true" />
            <span className="status-chip-label">{label}</span>
            {detail && <span className="status-chip-detail">{detail}</span>}
        </span>
    );
}

/**
 * 눌린 홈 안의 세그먼트 탭. items: [{ id, label, icon? }]
 */
interface SegmentedProps {
    items: { id: string; label: ReactNode; icon?: ReactNode }[];
    value: string;
    onChange: (id: string) => void;
    ariaLabel?: string;
    /** 가이드가 짚는 자리 이름의 앞부분: 탭마다 `data-spot="<앞부분>.<id>"` (화면 강조, guides/Spotlight) */
    spot?: string;
}

export function Segmented({ items, value, onChange, ariaLabel, spot }: SegmentedProps) {
    return (
        <Tabs.Root asChild value={value} activationMode="manual">
            <Tabs.List className="segmented" aria-label={ariaLabel}>
                {items.map((item) => (
                    <Tabs.Trigger
                        key={item.id}
                        value={item.id}
                        data-spot={spot ? `${spot}.${item.id}` : undefined}
                        aria-controls={undefined}
                        className={clsx('segmented-item', { active: value === item.id })}
                        onClick={() => onChange(item.id)}
                    >
                        {item.icon}
                        <span>{item.label}</span>
                    </Tabs.Trigger>
                ))}
            </Tabs.List>
        </Tabs.Root>
    );
}

/** Radix가 포커스를 옮기기 전에 키를 떼도 이동과 선택은 한 번에 이뤄져야 한다. */
export function RadioOptions(props: ComponentProps<typeof RadioGroup.Root>) {
    return (
        <RadioGroup.Root
            {...props}
            onKeyDownCapture={(e) => {
                if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
                const previous = e.key === 'ArrowUp' || e.key === 'ArrowLeft';
                if (!previous && e.key !== 'ArrowDown' && e.key !== 'ArrowRight') return;
                const items = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>('[role="radio"]:enabled'));
                const at = items.indexOf(e.target as HTMLButtonElement);
                if (at < 0) return;
                e.preventDefault();
                e.stopPropagation();
                const next = items[(at + (previous ? -1 : 1) + items.length) % items.length];
                next.focus();
                next.click();
            }}
        />
    );
}

/** 세그먼트 모양으로 설정 값 하나를 고른다 (화면을 바꾸는 탭이 아니다) */
export function SegmentedChoice({
    items,
    value,
    onChange,
    ariaLabel,
    ariaLabelledBy,
}: SegmentedProps & { ariaLabelledBy?: string }) {
    return (
        <RadioOptions
            className="segmented"
            aria-label={ariaLabel}
            aria-labelledby={ariaLabelledBy}
            value={value}
            onValueChange={onChange}
        >
            {items.map((item) => (
                <RadioGroup.Item
                    key={item.id}
                    value={item.id}
                    className={clsx('segmented-item', { active: value === item.id })}
                >
                    {item.icon}
                    <span>{item.label}</span>
                </RadioGroup.Item>
            ))}
        </RadioOptions>
    );
}
