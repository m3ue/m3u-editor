import { icons } from '@/components/resource/icons';
import { cn } from '@/lib/utils';
import { type Stat } from '@/wayfinder/pages';

/** The tiles' colors, in turn (the dashboard's): the icon's chip and, in light mode, a wash across the card. */
const palette = [
    { tint: 'bg-sky-500 text-white dark:bg-sky-500/10 dark:text-sky-400', wash: 'from-sky-500/10' },
    { tint: 'bg-violet-500 text-white dark:bg-violet-500/10 dark:text-violet-400', wash: 'from-violet-500/10' },
    { tint: 'bg-amber-500 text-white dark:bg-amber-500/10 dark:text-amber-400', wash: 'from-amber-500/12' },
    { tint: 'bg-emerald-500 text-white dark:bg-emerald-500/10 dark:text-emerald-400', wash: 'from-emerald-500/10' },
    { tint: 'bg-rose-500 text-white dark:bg-rose-500/10 dark:text-rose-400', wash: 'from-rose-500/10' },
];

/** A count with its thousands separators; anything else ("0/∞", "184 days", "4,097") as it is. */
function formatStat(value: string): string {
    return /^-?\d+$/.test(value) ? Number(value).toLocaleString() : value;
}

/** A stats widget (Filament's `StatsOverviewWidget`): a tile per stat, its icon, label, value and a line below. */
export function StatCards({ stats, className }: { stats: Stat[]; className?: string }) {
    return (
        <div className={cn('grid gap-3 sm:grid-cols-2 xl:grid-cols-4', className)}>
            {stats.map((stat, index) => {
                const Icon = icons[stat.icon];
                const style = palette[index % palette.length];
                return (
                    <div
                        key={stat.label}
                        className={cn(
                            'flex items-center gap-4 rounded-2xl border bg-card bg-gradient-to-br to-transparent to-60% p-4 shadow-sm dark:bg-none dark:shadow-none',
                            style.wash,
                        )}
                    >
                        <span className={cn('flex size-11 shrink-0 items-center justify-center rounded-xl shadow-sm dark:shadow-none', style.tint)}>
                            <Icon className="size-5" />
                        </span>
                        <div className="grid min-w-0 gap-0.5">
                            <span className="truncate text-xs font-medium tracking-wide text-muted-foreground uppercase">{stat.label}</span>
                            <span className="text-2xl leading-tight font-semibold tracking-tight tabular-nums">{formatStat(stat.value)}</span>
                            {stat.description ? (
                                <span className="truncate text-xs text-muted-foreground" title={stat.description}>
                                    {stat.description}
                                </span>
                            ) : null}
                        </div>
                    </div>
                );
            })}
        </div>
    );
}
