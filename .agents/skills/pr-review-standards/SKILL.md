---
name: pr-review-standards
description: "Project-specific PR review standards for M3U Editor (the Laravel for Rust app), supplementing the general-purpose /code-review skill. Apply whenever reviewing a diff, PR, or branch in this project (via /code-review, /review, /pr-review, or a direct request to review changes). Enforces six rules: (1) memory-efficient queries - no unbounded get()/all() over playlist, channel or EPG scale tables, stream with chunk_by_id/lazy_by_id/cursor instead; (2) no unnecessary complexity - no raw SQL where the query builder or a model can say it, no new function where extending an existing one works, no duplicated logic where a shared domain module or the UI resource kit already owns it (including stragglers a PR's own new helper should have replaced but didn't); (3) framework-first UI - the resource kit (Table, Field, Action, Form) and shadcn/ui components and Lucide icons over hand-rolled React, except approved custom surfaces (the EPG guide, the in-app player, the dashboard); (4) no regressions - existing behavior and defaults don't change unless the user opted in or it's a stated bug fix, and what jobs write and public routes answer doesn't change without a stated reason and a test; (5) migration/schema safety - DDL that locks the tables the import and sync jobs write to (an index built without online/CONCURRENTLY) must be called out; (6) the wiring a change needs - env variables in docker/app-env.list, strings in every lang/*.json, typed routes regenerated, no em or en dashes."
metadata:
  author: m3u-editor
---

# PR Review Standards (M3U Editor)

Project-specific checks to apply on top of general code review. The app is a Laravel for Rust app (with an Inertia, React and shadcn/ui frontend); `AGENTS.md` describes its layout and conventions, and this skill assumes them. These are the gates a generic Rust or React review would miss.

---

## 1. Memory-Efficient Queries

Flag `.get()` / `.all()` on a query that isn't bounded to a small, known-size result (a lookup by id, a `limit()`, a page of a UI table, a short list for a select). Reads over playlist, channel, EPG or series scale tables must stream, so memory stays flat however large the provider:

Incorrect:
```rust
let channels = Channel::query().filter(Channel::playlist_id.eq(playlist.id)).get().await?;
for channel in channels {
    sync_channel(&channel).await?;
}
```

Correct:
```rust
let mut pages = Channel::query().filter(Channel::playlist_id.eq(playlist.id)).chunk_by_id(1000);
while let Some(page) = pages.try_next().await? {
    for channel in page {
        sync_channel(&channel).await?;
    }
}
```

- `chunk_by_id` / `lazy_by_id` page by primary key, so they stay correct when the loop updates or deletes the rows it walks. `cursor` streams one query's rows and is for read-only passes (it can't eager-load relationships). Don't push a mutating loop onto `cursor`.
- `resource::paginate` for a UI table is bounded already. Don't flag it, or small lookups. The rule targets imports, syncs, exports, merges, probes and other bulk jobs (`src/playlist/`, `src/epg/`, `src/jobs/`, `src/media/`).

## 2. No Unnecessary Complexity

Prefer the simpler tool that already exists.

**Raw SQL where the builder or a model can say it.** `laravel::db::query!`, `AssertSqlSafe(...).unprepared()` and hand-built SQL strings are for what the builder can't express (a `uuid::text` comparison, a Postgres-only feature), with a comment saying why (`AGENTS.md`). Flag raw SQL that only avoids the builder.

**A new function where extending an existing one would do.** Before approving one, check whether a function in the same module already does most of the job and could take a parameter instead. Near-duplicate pairs (`sync_playlist` / `sync_playlist_forced`) are the tell.

**Logic duplicated where a shared module owns it.** Domain logic lives in its module (`crate::playlist::actions`, `crate::playlist::channels`, `crate::dvr::actions`, `crate::media::cached_content_dispatch`, `crate::proxy::client`, ...) and the UI's shared pieces in the resource kit (`src/http/handlers/ui/resource/`: `list`, `rules`, the `Field`s and `Action`s) and a domain's shared files (`playlists/tabs.rs`, `playlists/default_auth.rs`). A handler, job or command that copies that logic instead of calling it gets flagged, with the shared function to call (or to extract).

**Stragglers left behind by the PR's own new helper.** When a PR extracts a shared function to stop duplication, grep the whole app (Rust and `resources/js`) for other call sites with the inline pattern it replaces. A PR that centralizes 2 of 3 copies and leaves the third is a PR-scoped finding, even though the third isn't in the diff.

Don't flag necessary duplication: short code that looks alike but diverges in real behavior isn't a copy.

## 3. Framework-First UI

The UI is built from the resource kit and shadcn/ui, not hand-rolled React.

- **List, form and record pages** use the resource kit (`Table`, `Column`, `Action`, `Form`, `FormTab`, `FormSection`, `Field`, `Detail`), drawn by `resources/js/components/resource`. A new list page starts from `m3ue-worker make:resource`. Flag a page that hand-builds a table, a form, filters, a confirmation or a dialog the kit already offers, or a kit capability reimplemented in one page instead of added to the kit for every page.
- **Components** come from `resources/js/components/ui` (shadcn/ui on Radix): `Button`, `Badge`, `Dialog`, `Sheet`, `DropdownMenu`, `Tooltip`, `Select`, `Tabs`, `Skeleton` and the rest. Flag a hand-rolled equivalent (a `<button className="inline-flex ...">`, a div-based menu, a CSS spinner) and a raw `<svg>` where a Lucide icon exists. A shadcn component the app lacks is added with its CLI into `components/ui`, not hand-written.
- **Confirmations** are an action's `confirm` (or `AlertDialog`), never `window.confirm()`. **Toasts** are the redirect's `toast` or `sonner`, never `alert()`.
- Styling is Tailwind v4 with the theme's tokens (`bg-card`, `text-muted-foreground`, `--primary`); flag hard-coded colors that break light or dark mode.

Approved custom surfaces, where hand-built UI is expected: the EPG guide viewer, the in-app player (`components/player`), the dashboard's cards and artwork, the Copilot chat and the Schedule Builder. Anywhere else, a custom pattern needs a stated reason (a real gap in the kit or shadcn) in the PR description.

## 4. No Regressions: Behavior Changes Are Opt-In

Existing behavior must not change as a side effect unless:

- the user opts into it (a setting, a form field, a new action), or
- it's a real bug fix or fills a real gap, and the PR description says so.

This is a whole-app rule. When reviewing:

1. Follow the control flow of the feature the diff touches (step order, defaults, what happens when an option is absent) against the base branch, not only the changed lines.
2. A changed default (a filter now on, an option that now runs unconditionally, a changed response shape on a public route or the token API) is a regression unless it's gated behind a new opt-in or is the stated fix.
3. Prefer additive changes: a new opt-in, with the old behavior as the default.

**Ported behavior.** The jobs and public routes were ported from the PHP app with its output byte for byte, and clients depend on it. A diff that changes what a job writes or a public route answers must say why and cover the change with a test in `tests/suite/`. Flag a changed expected file under `tests/Fixtures/` with no stated reason. A fix ported from the PHP app (`dev`) needs its own Rust test too.

**Hot paths** get the most scrutiny, because they're the flagship features and the costliest to get wrong:
- imports: `src/playlist/import/` (Xtream and M3U), `src/jobs/xtream_account.rs`, `src/epg/` imports (Schedules Direct included);
- the sync pipeline: `src/jobs/sync_pipeline.rs`, `src/playlist/follow_ups.rs`, `src/playlist/sync_*`, `SyncRun` and `playlist_sync_statuses`;
- outputs clients read: `src/playlist/output/` (M3U, EPG), the Xtream API (`src/xtream/`), HDHomeRun;
- streaming: `src/proxy/`, `src/http/handlers/media_proxy.rs`.

**EPG mapping** (`src/epg/mapping.rs`) regresses by speed rather than behavior: a change can pass every test and still turn minutes of mapping into hours (#1302). A diff touching its candidate queries needs a test of what it maps and a before-and-after timing of a large map in the PR description. Flag it when they're missing.

## 5. Migration / Schema Safety on Hot Tables

A migration can regress the app without touching its code, by locking a table the import and sync jobs write to continuously: `channels`, `epg_channels`, `playlists`, `epgs`, `series`, `episodes`, `groups` and the like. Any migration in `database/migrations` (or a change to `database/schema/postgres-schema.sql`) gets this check even when the rest of the PR is clean.

The pattern to catch: **a Postgres index (or other locking DDL) built inside the migration's transaction.** A plain `CREATE INDEX` holds a lock for the whole build and stalls in-flight imports.

Incorrect (`&mut Transaction<'_>`: the build locks writers out):
```rust
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE INDEX epg_channels_name_trgm ON epg_channels USING gin (lower(name) gin_trgm_ops)")
        .statement()
        .await?;
    Ok(())
}
```

Correct (`&Connection` opts out of the transaction, so the build can run concurrently; idempotent, since a failed run starts again from the top):
```rust
pub async fn migrate(db: &Connection) -> laravel::Result<()> {
    db.query("CREATE INDEX CONCURRENTLY IF NOT EXISTS epg_channels_name_trgm ON epg_channels USING gin (lower(name) gin_trgm_ops)")
        .statement()
        .await?;
    Ok(())
}
```

The schema builder's `online` index does the same. Flag blocking DDL on these tables unless the PR acknowledges the lock (a small table, a stated maintenance window). It applies to any locking statement, not only indexes. The first Rust migration also has a setup step (`AGENTS.md`: registering `migrations!`, `build.rs`, and the test server's `max_locks_per_transaction`); check it's done.

## 6. The Wiring a Change Needs

Small misses that tests often don't catch:

- **Environment variables.** The app starts with an empty environment plus what `docker/app.sh` passes, so a new variable must be in `docker/app-env.list` or it's ignored in the container (`tests/suite/app_env_list.rs` catches most). It's read in `src/config/`, not in a handler or job, and a user-facing one belongs in `.env.example` and `docs/local-development.md`.
- **Strings.** A new user-facing string is in every `lang/*.json`, sorted (`m3ue-worker lang:merge-conflicts`), and shown through `__()` (or `trans_choice()`) in React or `lang::get!` (or `lang::choice!`) in Rust. A plural's entry is keyed by its English plural, an object of its forms (`one`, `other`).
- **Typed routes and props.** A changed route or page prop needs `m3ue-worker wayfinder:generate` (its output under `resources/js/actions`, `resources/js/routes` and `resources/js/wayfinder` is committed).
- **Writing.** No em or en dashes anywhere (code, comments, strings, docs, commits, the PR description), American English, and the product is "M3U Editor".
- **Docs.** A ported page, a new process or a routing change updates `docs/local-development.md` (`AGENTS.md` lists when).

## How to Apply

1. Get the diff under review (`git diff <base>...HEAD`, or the PR's diff).
2. Walk the six sections against the changed files; most PRs touch one or two. A migration or schema change always gets §5.
3. Apply §4 to whatever the diff touches, with extra scrutiny on the hot paths it lists.
4. For §2's straggler check, search the whole app, not only the diff.
5. Report findings the way the invoking review expects (`ReportFindings` under `/code-review` or `/pr-review`), most severe first, each with the category of its rule: `memory-efficient-queries`, `unnecessary-complexity`, `framework-first-ui`, `regression-risk`, `migration-safety` or `wiring`.
