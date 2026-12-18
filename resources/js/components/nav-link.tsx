import { Link } from '@inertiajs/react';
import { type ComponentProps } from 'react';

/** A link to a page of the app (a page not ported yet shows that it isn't available yet). */
export function NavLink(props: ComponentProps<typeof Link> & { href: string }) {
    return <Link {...props} />;
}
