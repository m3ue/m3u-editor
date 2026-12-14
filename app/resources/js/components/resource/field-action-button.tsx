import { InputGroupButton } from '@/components/ui/input-group';
import { Spinner } from '@/components/ui/spinner';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { type FieldAction } from '@/wayfinder/pages';

import { icons } from './icons';

/** A button beside a field (`resource::FieldAction`): its icon, else its label. */
export function FieldActionButton({
    action,
    running,
    onRun,
}: {
    action: FieldAction;
    running: boolean;
    onRun: () => void;
}) {
    const Icon = action.icon ? icons[action.icon] : null;
    const button = (
        <InputGroupButton
            size={Icon ? 'icon-xs' : 'xs'}
            aria-label={__(action.label)}
            disabled={running}
            onClick={onRun}
        >
            {running ? <Spinner /> : Icon ? <Icon /> : __(action.label)}
        </InputGroupButton>
    );
    return (
        <Tooltip>
            <TooltipTrigger asChild>{button}</TooltipTrigger>
            <TooltipContent>{__(action.tooltip ?? action.label)}</TooltipContent>
        </Tooltip>
    );
}
