import {
    ArchiveRestore,
    DatabaseBackup,
    Download,
    type LucideIcon,
    Pencil,
    Plus,
    RefreshCw,
    Trash2,
    Upload,
} from 'lucide-react';

import { type Icon } from '@/wayfinder/pages';

/** The Lucide icons an action may name (`resource::Icon` in Rust). Add one in both places. */
export const icons: Record<Icon, LucideIcon> = {
    'archive-restore': ArchiveRestore,
    'database-backup': DatabaseBackup,
    download: Download,
    pencil: Pencil,
    plus: Plus,
    'refresh-cw': RefreshCw,
    trash2: Trash2,
    upload: Upload,
};
