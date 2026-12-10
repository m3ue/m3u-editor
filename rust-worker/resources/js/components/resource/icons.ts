import {
    ArchiveRestore,
    BellRing,
    DatabaseBackup,
    Download,
    type LucideIcon,
    Pencil,
    Plus,
    RefreshCw,
    Trash2,
    Upload,
    UserPlus,
    VenetianMask,
} from 'lucide-react';

import { type Icon } from '@/wayfinder/pages';

/** The Lucide icons an action may name (`resource::Icon` in Rust). Add one in both places. */
export const icons: Record<Icon, LucideIcon> = {
    'archive-restore': ArchiveRestore,
    'bell-ring': BellRing,
    'database-backup': DatabaseBackup,
    download: Download,
    pencil: Pencil,
    plus: Plus,
    'refresh-cw': RefreshCw,
    trash2: Trash2,
    upload: Upload,
    'user-plus': UserPlus,
    'venetian-mask': VenetianMask,
};
