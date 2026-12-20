import { type JsonValue, type Table } from '@/wayfinder/pages';

/**
 * Select all's rows (`list::Selection`, Filament's select all across pages): every row of the
 * table's query when the action runs, less the rows unticked since. The handler rebuilds the
 * query from the table's `select_all` scope and these query values.
 */
export type RowSelection = {
    scope: JsonValue;
    query: Record<string, string | null>;
    except: string[];
};

/** The table's tab, search and filters, by the query names its page reads them by. */
export function tableQuery(table: Table): Record<string, string | null> {
    return {
        activeTab: table.active_tab,
        search: table.search,
        ...Object.fromEntries(table.filters.map((filter) => [filter.name, filter.value])),
    };
}
