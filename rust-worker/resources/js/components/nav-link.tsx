import { Link } from '@inertiajs/react';
import { type ComponentProps, type MouseEvent } from 'react';

// Inertia's Link takes its own visit callbacks under some of the anchor's event names
type NavLinkProps = Omit<ComponentProps<'a'>, 'onClick' | 'onProgress' | 'onError' | 'onCancel'> & {
    href: string;
    ported?: boolean;
    onClick?: (event: MouseEvent) => void;
};

/** An Inertia link for a page this app serves, else a plain link (a full load into the panel). */
export function NavLink({ href, ported, ...props }: NavLinkProps) {
    return ported ? <Link href={href} {...props} /> : <a href={href} {...props} />;
}
