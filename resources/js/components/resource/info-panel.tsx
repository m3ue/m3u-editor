import { Link } from '@inertiajs/react';

import { Button } from '@/components/ui/button';
import { Spinner } from '@/components/ui/spinner';
import { __ } from '@/lib/i18n';
import { type FieldAction, type Icon } from '@/wayfinder/pages';

import { icons } from './icons';

/** A fact to read, not a setting (`Field::panel`): its icon, the fact, a line of help and its buttons. */
export function InfoPanel({
    icon,
    value,
    help,
    actions,
    running,
    onAction,
}: {
    icon: Icon;
    /** Translated already. */
    value: string;
    help: string | null;
    actions: FieldAction[];
    running?: string | null;
    onAction?: (action: FieldAction) => void;
}) {
    const PanelIcon = icons[icon];
    return (
        <div className="flex items-start gap-4 rounded-xl border bg-muted/30 p-4 sm:p-5">
            <span className="flex size-11 shrink-0 items-center justify-center rounded-xl bg-primary/10 text-primary">
                <PanelIcon className="size-5" />
            </span>
            <div className="grid min-w-0 flex-1 gap-1">
                <p className="text-base font-semibold">{value}</p>
                {help && <p className="text-sm text-muted-foreground">{__(help)}</p>}
                {actions.length > 0 && (
                    <div className="mt-3 flex flex-wrap gap-2">
                        {actions.map((action) => (
                            <PanelButton key={action.name} action={action} busy={running === action.name} onAction={onAction} />
                        ))}
                    </div>
                )}
            </div>
        </div>
    );
}

function PanelButton({ action, busy, onAction }: { action: FieldAction; busy: boolean; onAction?: (action: FieldAction) => void }) {
    const Icon = action.icon ? icons[action.icon] : null;
    const label = (
        <>
            {busy ? <Spinner /> : Icon && <Icon />}
            {__(action.label)}
        </>
    );
    if (action.link) {
        return (
            <Button type="button" variant="outline" size="sm" asChild>
                {action.new_tab ? (
                    <a href={action.url} target="_blank" rel="noreferrer">
                        {label}
                    </a>
                ) : (
                    <Link href={action.url}>{label}</Link>
                )}
            </Button>
        );
    }
    return (
        <Button
            type="button"
            variant="outline"
            size="sm"
            title={action.tooltip ? __(action.tooltip) : undefined}
            disabled={busy || !onAction}
            onClick={() => onAction?.(action)}
        >
            {label}
        </Button>
    );
}
