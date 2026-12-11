# M3U Editor (Laravel for Rust)

This is the Laravel for Rust side of M3U Editor. It runs the queued jobs (under its own Horizon supervisors), the schedule (`src/console/schedule.rs`, as tasks move from PHP's `routes/console.php`), the Reverb server, the public HTTP surface (playlists, EPGs, HDHomeRun), and the UI (Inertia, React and shadcn/ui) at the paths the Filament panel had. The PHP app one directory up owns the database migrations and settings; its old Filament panel (under `/prev`) is only a reference for porting, and the UI shows a "not available yet" page for the pages it doesn't have yet. Both apps share one database, one Redis, and the `storage/app/private` disk.

This app is becoming the main application, and PHP is going away. Until then, ports are faithful: a Rust port matches the PHP code's output byte for byte, and the parity suite proves it.

## Project Layout

- `src/app.rs`: application configuration (`Application::configure()`), providers (Horizon), middleware and routing.
- `src/http/handlers/ui/`: the UI's routes and handlers (Inertia pages, sign-in, the pages not ported yet), grouped by domain (see "UI layout" below). Its frontend is in `resources/js` (pages in `resources/js/pages`, shadcn/ui components in `resources/js/components/ui`), built with `npm run build` into `public/build`; `m3ue-worker wayfinder:generate` writes the typed routes and page props it imports.
- `src/http/handlers/`: the route handlers: the public routes moved over from PHP (each module registers its own, listed in `handlers/mod.rs`), the panel API (`panel`) and the UI (`ui`). `src/http/middleware/`: the middleware the routes share. `src/http/` itself keeps the request and response helpers the handlers share (`base_url`, `input`, `query`, `response`, `sanctum`, `signature`). A request Rust doesn't serve yet goes back to PHP with `response::editor()` (an `X-Accel-Redirect` to nginx's internal `/@php` location).
- `src/jobs/`: queued jobs, one per PHP job class they replace.
- `src/console/`: console commands.
- `src/models/`: database models (the tables are the PHP app's).
- `src/config/`: configuration sections. Read environment variables here, not in handlers or jobs.
- Domain modules (`src/playlist/`, `src/epg/`, `src/custom_playlist/`, `src/dvr/`, `src/media/`, `src/network/`): the ported services.
- `src/http/handlers/api_docs.rs`: the API docs at `/docs/api` (`laravel-openapi`, Scramble's port): which routes they show, and the place to declare an operation's request and response types (`OpenApiServiceProvider::operation`).
- `src/mail/`: the editor's emails and the `smtp` mailer (Settings > SMTP over `lettre`). Their views are in `resources/views/mail`, embedded in the binary as the `editor::` namespace.
- `src/support/`: shared value objects and helpers that mirror PHP behavior (string, URL, JSON and time quirks).
- `tests/`: integration tests (`#[laravel::test]`, built by `src/testing.rs`). `parity/`: the PHP against Rust parity suite (see `parity/README.md`).
- `database/schema/postgres-schema.sql`: the editor's schema, dumped from its PHP migrations, that the test databases are built from.

## Commands

- Run tests: `cargo test --release --lib` (filter by name, e.g. `cargo test --release --lib epg`)
- Run the integration tests: `cargo test --release --test <name>`. Tests that take an `Application` get a copy of the test database each (`refresh_database`), so they need a PostgreSQL user that can create databases, set in a `.env.testing` (`DB_HOST`, `DB_PORT`, `DB_USERNAME`, `DB_PASSWORD`), and `psql` on the `PATH`. Tests that reach Redis use its database 15 on the `.env.testing` server (`REDIS_SERVER_PORT`).
- Refresh the test schema after the editor's migrations change: migrate a scratch database with the editor (`createdb m3ue_rust_schema`, then `DB_DATABASE=m3ue_rust_schema php artisan migrate`), dump it with `DB_DATABASE=m3ue_rust_schema php artisan schema:dump --path=rust-worker/database/schema/postgres-schema.sql`, then drop it. The test databases rebuild when the dump changes.
- Lint Rust: `cargo clippy --release --all-targets -- -D warnings`
- Format Rust: `cargo fmt`
- Build: `cargo build --release`
- Parity: `PARITY_MODE=compare parity/parity.sh <suite>` (or `all`). Use `PARITY_MODE=check` for a suite whose PHP side has been removed; never `record` it, or its goldens are lost.
- Run both apps locally: `docs/local-development.md` (one directory up), with `tools/dev-rust.sh` and `tools/Caddyfile.dev`.

## Keeping the local development docs current

`docs/local-development.md` is how contributors run and test both apps. Update it in the same change when:

- work moves from PHP to Rust (its "Port status" section);
- a process is added or removed (a supervisor in `docker/8.4/supervisord.conf` or `start-container`);
- the Rust app reads a new environment variable (add it to `tools/dev-rust.sh` too);
- nginx's routing changes (`docker/8.4/nginx/laravel.conf`; make the same change in `tools/Caddyfile.dev`).

## Conventions

- Check the installed framework docs first. Never guess Laravel for Rust APIs from Laravel PHP or other Rust frameworks. Use the `writing-laravel-rust-apps` skill to locate the Markdown docs for the installed `laravel-rust` version.
- Use the framework before reaching past it:
  - `use laravel::prelude::*;` in handlers, routes and other files that use its types or helpers.
  - `laravel::http::client` for outbound HTTP (its `configure_transport` for reqwest-level settings such as redirect policies).
  - `laravel::task` (`spawn`, `spawn_blocking`, `background`, `timeout`, `sleep`, `map`, `try_join!`) rather than Tokio directly, so tasks keep the application context.
  - `laravel::now()` for the current time, `laravel::storage` for disk files, models and the query builder for SQL.
  - Raw SQL only where the builder can't express the query (for example `uuid::text` comparisons), with a comment saying why.
- Port faithfully. Keep PHP's quirks unless the user asks for a fix, and fix bugs on both sides together.
- Check sibling files before adding new code and match the existing patterns. Keep a model's enums and helpers in the model's file.
- Write expressive, direct, idiomatic Rust. Use comments sparingly, for a non-obvious why, often naming the PHP method a function ports.
- No em or en dashes anywhere. Use American English, and call the product "M3U Editor".

## UI resources

List pages (Filament's resources) are built on the resource kit, `src/http/handlers/ui/resource/mod.rs`: a handler describes its `Table` (columns, rows, search, sort, pages) and its header, row and bulk `Action`s (each with an optional confirmation and form `Field`s), and `resources/js/components/resource` draws them. Each action posts to a route of the page's own, which does the work and redirects back with a `toast`. Page a model query in the database with `resource::paginate`; `Listing` is for rows held in memory (a disk listing). Create and edit forms are actions too: `Field` has text, email, textarea, password (with `generate()`), toggle, select, checkbox and file inputs, `visible_when` shows a field only while a toggle is on (hidden fields aren't sent), `bulk_toggleable()` adds "Select all" to a checkbox list, and `Row::value` fills a row action's form with the record's current values (see `src/http/handlers/ui/admin/users.rs`). Clicking a row runs its `edit` action, else its `view`, unless the table names another in `record_action`. Columns may be `toggleable()` or `hidden()` (the user shows them from the Columns menu, kept per page), carry a header `tooltip()`, and color badge values with `colors()`; `progress` and `toggle` columns draw a bar and a switch, `image` an image from the cell's URL, and `text_input` a text box that saves on blur or Enter (Filament's `TextInputColumn`, with the row's `placeholder()`; see `src/http/handlers/ui/epg/channels.rs`). A row adds a cell's second line with `description()`, disables an action with `disable()`, points an action somewhere of its own with `url()`, and drops out of bulk selection with `unselectable()`. `Action::group` puts actions in a menu (a page header draws one as a menu too), `Action::visit` opens a page of the app, and `Table.poll` reloads the rows every few seconds (see `src/http/handlers/ui/playlists/sources/mod.rs`). `Table.filters` adds select filters above the rows (`TableFilter`, sent as query values and kept while paging; see `src/http/handlers/ui/playlists/sources/migrate_provider.rs`). `Action::for_record` turns a row's menu into a record page's header menu: its `{key}` filled in, only the offered actions, and the `disabled` ones shown but not usable (`sources::header_actions`). A record's own form page (Filament's create and edit pages) is a `Form` of `FormTab`s of `FormSection`s, drawn by `ResourceForm` with the tab in the URL's `?tab=`; a section lays its fields out in `columns(n)` columns (Filament's `Grid::columns()`), each field taking one unless it sets `column_span(n)` or `column_span_full()`; its fields add `number`, `display`, `cron` (`Field::cron()` puts the cron helper beside the label, which previews runs from `/cron-helper`), `regex_tester()` adds the regex tester (`RegexTester`: a panel trying a pattern on samples from `/regex-tester`, inside a text field, whose pattern and replacement it may write back, or beside a list's label), `multi_select` (searchable, and `reorderable()` to rank its picks, as the Merged EPGs' sources in `src/http/handlers/ui/epg/merged.rs`) and `buttons` (a row of icon buttons whose picked option's description is the help) inputs, `hint`, `suffix` and `placeholder`, `generate_url_safe()` for a password that goes in stream URLs, a `list` input (Filament's simple repeater: add, remove and reorder text values, at most `max_items`), and `tags` (Filament's `TagsInput`, with suggestions). `info()` puts a question-mark tooltip beside a label (`hint()` is a warning, and `link()` a "Learn More" link), `label_when` relabels a field while another holds a value (`placeholder_when` and `options_when` swap its placeholder and a select's options the same way, and `options_when_all` follows several fields; `help_when_all` swaps its help, and `disabled_when` locks a toggle while another holds a value), `sets_on_change` sets other fields when it changes (Filament's `afterStateUpdated()` with `$set`; in a repeater, its own card's), `clearable()` adds a confirmed "Clear all" to a multi-select, and `search_select` is a multi-select whose options a route of the page's finds as the user types (sent the fields it names, as lists), with the picked values' labels (`single()` picks at most one, and `search_by_post()` searches with a POST, keeping a sent password out of the URL, as the EPG form's SchedulesDirect lineup search in `src/http/handlers/ui/epg/epgs/form.rs` does). For lists too long for a dropdown (thousands of groups), `table_select` is Filament's `ModalTableSelect`: the picked values as badges, and a dialog with a table that a route of the page's pages (a POST of `TableSelectQuery`, answered with a `TableSelectPage`: searched, sorted, filtered by what's picked, 15 to 100 a page), whose picks apply on "Confirm selection" (the Processing tab's group and category pickers in `src/http/handlers/ui/playlists/sources/processing.rs`). A form of one tab draws no tab list. `options_from` takes a select's options from a route of the page's instead, sent the fields it names and fetched again when one changes (the Dynamic Groups' genres and streaming services in `src/http/handlers/ui/playlists/sources/dynamic_groups.rs`). `visible_when` may name several toggles, `visible_when_equals` shows a field while another holds a value, and a `FormSection` takes `visible_when`, `visible_when_equals` and `hidden_when_all` too (its fields follow it). A select that isn't `required()` can be cleared back to its placeholder (saved as null). A tab's JSON column may be edited as flat fields merged back into it on save, keeping its other keys (the `import_prefs` of `src/http/handlers/ui/playlists/sources/processing.rs`). A `FieldAction` puts a button beside a text field, or on each item of a list (`item_action`), that posts the fields it `sends` (and the item as `value`) to a route of its own, which answers with a toast; `persistent_toast` keeps one up, its lines intact, until it's closed (see the connection tests in `src/http/handlers/ui/playlists/sources/form.rs`). An action may also write values back into the form with `resource::fill_form` (by path, `profiles.2.max_streams`). `Field::callout` boxes a message, `Field::buttons_row` is a row of `FieldAction`s, `Field::preview` a button that opens the `PreviewPanel` a route of the page's answers for the fields it sends (the Dynamic Groups' rule preview), `hidden_when_all` hides a field while every one of its values is held (for Filament's `visible(! a || ! b)`), and `disabled()` shows a field without letting it change. `Field::repeater` is Filament's relationship repeater: a list of records, each a card of fields (which may follow the form's fields in `visible_when`), posted as a list of objects whose errors come back by path (`profiles.0.username`); its handler saves the related rows itself (see the Provider Profiles in `src/http/handlers/ui/playlists/sources/form.rs`). A repeater over a JSON column (a list of rules) is `reorderable()`, titles its cards by every `item_label` field with `item_label_joined()`, and marks a card "(disabled)" with `disabled_by(toggle)`; a card's fields follow their own card's values in `visible_when` and the variants above (see the rules in `src/http/handlers/ui/playlists/sources/processing.rs`, whose `ValidRegexWhenToggled` checks a pattern while the `use_regex` beside it is on). A form with a picked file posts as multipart with `_method`, so its handler takes an `Option<UploadedFile>`. `http/handlers/ui/resource/rules.rs` has the rules the forms share (`UrlIsAllowed`, `UrlOrLocalPath` and `Cron`), and `http/handlers/ui/resource/list.rs` what the list pages share (the `Selected` keys a bulk action posts, `AfterDelete`, `status_label`, `sync_time` and `fresh_timestamp`). `http/handlers/ui/playlists/default_auth.rs` has the Default Authentication section the playlist forms share. `http/handlers/ui/playlists/tabs.rs` has the DVR, Requests and AIOStreams tabs they share, saved into the owner's `dvr_settings` and `playlist_request_settings` rows (keeping a hidden field's stored value). Its save handler takes `Sometimes<T>` fields, so a tab or field the form doesn't draw keeps its column (see `src/http/handlers/ui/playlists/sources/form.rs`). A create page uses the same form over an unsaved record (id 0, `sources::new_source`), whose field routes take `{record}` as `create` (`sources::find_or_new`, `sources::record_path`).

### UI layout

`src/http/handlers/ui/` is grouped by domain, as the domain modules under `src/` are. Each domain is a folder whose `mod.rs` declares its pages and registers their routes (`routes()`), which `src/http/handlers/ui/mod.rs` calls. A resource of one page is a file in its domain (`epg/maps.rs`); a resource with several pages (a list, a form and its tabs, a view page) is a folder of its own, whose `mod.rs` is the list page, with the others beside it (`epg/epgs/{mod,form,view}.rs`, `playlists/sources/{mod,form,processing,...}.rs`). What a domain's resources share sits in the domain (`playlists/tabs.rs`, `playlists/default_auth.rs`); what every page shares is the resource kit (`resource/`). Today's domains:

- `resource/`: the kit (`mod.rs`), its field helpers' routes (`cron_helper`, `regex_tester`), the shared rules (`rules`) and list helpers (`list`).
- `account/`: sign-in (`auth`) and the profile. `admin/`: Users and Backup & Restore.
- `epg/`: EPGs (`epgs/`, with the form and the view page), Merged EPGs (`merged/`, with the view page, which draws as an EPG's), EPG Maps and EPG Channels.
- `playlists/`: Sources (`sources/`, with the form, its tabs and Migrate Provider), and what the playlist forms share.
- Top level: the dashboard, the build and lang files, and the pages not ported yet.

Start a new page with the generator instead of by hand:

```
m3ue-worker make:resource Network --domain=networks --columns=name,loop_content,updated_at
```

It reads the model's fields from `src/models`, writes the handler (policy, search, sort, pages, delete actions) into the domain's folder and the React page from `stubs/`, registers the module and routes in the domain's `mod.rs` (making the domain, and adding it to `src/http/handlers/ui/mod.rs`, when it's new), takes the list page over in `src/http/handlers/ui/not_ported.rs`, and marks the sidebar entry ported. Records are scoped to their `user_id` unless you pass `--admin`; `--path` and `--title` override the defaults. Then fill in the page, add its strings to every `lang/*.json`, and run `wayfinder:generate` and `npm run build`. Record routes use the `{record}` parameter, which the not-ported routes share.

## Skills

Load the relevant skill under `.agents/skills/` when working on these areas:

- `writing-laravel-rust-apps`: locating version-matched framework docs, application structure, handlers, and Rust style.
- `database-and-models`: models, typed queries and relationships.
- `validation-and-input`: typed request bodies (`Valid<T>`), query structs (`Query<T>`) and custom rules.
- `auth-and-authorization`: request authentication and permission checks.
- `queues-and-workflows`: queued jobs, events, listeners and scheduled tasks.
- `testing-laravel-rust-apps`: feature tests, fakes, and testing jobs directly.
- `upgrading-laravel-rust`: upgrading `laravel-rust` and applying the bundled `docs/upgrade.md`.

The skills come from the Laravel for Rust starter app (`laravel/rust`, branch `0.x`) and are kept as published so they can be refreshed from it. Its `inertia-frontend` skill isn't copied in yet; use the framework's `inertia.md` docs for the UI.
