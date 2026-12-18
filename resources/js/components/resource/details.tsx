import { CircleCheck, CircleX } from 'lucide-react';

import { tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { __ } from '@/lib/i18n';
import { type Detail } from '@/wayfinder/pages';

/** A record page's infolist (Filament's `TextEntry` and boolean `IconEntry`), in a grid of `columns`. */
export function DetailList({ details, columns = 4 }: { details: Detail[]; columns?: 2 | 3 | 4 }) {
    const grid = { 2: 'sm:grid-cols-2', 3: 'sm:grid-cols-3', 4: 'sm:grid-cols-2 lg:grid-cols-4' }[columns];
    return (
        <dl className={`grid gap-4 ${grid}`}>
            {details.map((detail) => (
                <div key={detail.label} className="grid gap-1">
                    <dt className="text-sm text-muted-foreground">{__(detail.label)}</dt>
                    <dd className="text-sm font-medium">
                        <DetailValue detail={detail} />
                    </dd>
                </div>
            ))}
        </dl>
    );
}

function DetailValue({ detail }: { detail: Detail }) {
    if (typeof detail.value === 'boolean') {
        return detail.value ? (
            <CircleCheck className="size-5 text-emerald-600 dark:text-emerald-400" aria-label={__('Yes')} />
        ) : (
            <CircleX className="size-5 text-destructive" aria-label={__('No')} />
        );
    }
    const text = detail.value === null || detail.value === undefined ? '-' : String(detail.value);
    if (detail.tone) {
        return (
            <Badge variant="secondary" className={tones[detail.tone]}>
                {__(text)}
            </Badge>
        );
    }
    return <>{text}</>;
}
