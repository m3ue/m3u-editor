import { cn } from 'cn';
import { Loader2Icon } from 'lucide-react';

function Spinner({ className, ...props }: React.ComponentProps<'svg'>) {
    return <Loader2Icon data-slot="spinner" role="status" aria-label="Loading" className={cn('size-4 animate-spin', className)} {...props} />;
}

// Material's indeterminate circle: a smooth arc that grows and shrinks as it turns (resources/css/app.css)
function ActivitySpinner({ className, ...props }: React.ComponentProps<'svg'>) {
    return (
        <svg
            data-slot="spinner"
            role="status"
            aria-label="Loading"
            viewBox="0 0 50 50"
            className={cn('activity-spinner size-4', className)}
            {...props}
        >
            <circle cx="25" cy="25" r="20" fill="none" stroke="currentColor" strokeWidth="5" strokeLinecap="round" />
        </svg>
    );
}

export { ActivitySpinner, Spinner };
