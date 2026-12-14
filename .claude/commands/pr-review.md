---
description: Review a diff/PR against M3U Editor's project-specific PR standards (queries, complexity, framework-first UI, no regressions, migration safety, wiring)
argument-hint: "[PR number | base-branch] (defaults to diffing against dev)"
---

Review the current changes in `m3u-editor` against this project's PR standards.

## Scope

This command is a focused, standards-only pass: it checks the six project-specific rules below, not general correctness. For a broader correctness and simplification review, use `/code-review` (or `/code-review ultra` for a deep multi-agent pass); the two complement each other and can both run on the same diff.

## Steps

1. **Load context**: invoke the `pr-review-standards` skill (`Skill` tool, skill name `pr-review-standards`), and read `app/AGENTS.md` for the app's layout and conventions.
2. **Get the diff** (from `m3u-editor/`):
   - If `$ARGUMENTS` looks like a PR number (`123` or `#123`), fetch it with `gh pr diff $ARGUMENTS`.
   - If `$ARGUMENTS` is a branch or ref, run `git diff $ARGUMENTS...HEAD`.
   - If `$ARGUMENTS` is empty, run `git diff dev...HEAD` (PRs target `dev`; fall back to `master` if `dev` doesn't exist).
3. **Walk the diff against the six rules** in `pr-review-standards`:
   1. Memory-efficient queries: unbounded `.get()` / `.all()` over playlist, channel or EPG scale tables that should stream (`chunk_by_id`, `lazy_by_id`, `cursor`).
   2. Unnecessary complexity: raw SQL the builder could express, a new function where extending one would do, logic copied instead of calling the domain module or the resource kit that owns it. Also the **stragglers**: when the PR adds a shared helper to stop duplication, grep the whole app for other call sites still inlining the pattern (the one check that looks outside the diff, see step 4).
   3. Framework-first UI: hand-rolled React where the resource kit (`Table`, `Field`, `Action`, `Form`) or a shadcn/ui component and Lucide icon exists, `window.confirm()` or `alert()`, hard-coded colors. The EPG guide, the in-app player, the dashboard, the Copilot chat and the Schedule Builder are approved custom surfaces.
   4. No regressions: an existing default or behavior the diff changes without an opt-in or a stated bug fix, in any feature, with the most scrutiny on the hot paths (imports, the sync pipeline, playlist and EPG outputs, the Xtream API, streaming). Changed parity goldens need a stated reason and the suite run; EPG mapping changes need the `epg-mapping` suite and a timing.
   5. Migration and schema safety: any change under `app/database/` gets checked. Flag an index or other locking DDL on the tables the import and sync jobs write, built inside the migration's transaction instead of `&Connection` with `CONCURRENTLY` (or the schema builder's `online`).
   6. Wiring: new environment variables in `docker/app-env.list`, new strings in every `lang/*.json`, `wayfinder:generate` run after route or prop changes, no em or en dashes, docs updated.
4. Only flag what's in the diff, **except** the straggler check and the control-flow context §4 and §5 need (reading the code a changed function calls). Don't relitigate pre-existing issues the PR didn't touch or enable.
5. **Report findings** with the `ReportFindings` tool, most severe first, each with the `category` of the rule it breaks (`memory-efficient-queries`, `unnecessary-complexity`, `framework-first-ui`, `regression-risk`, `migration-safety`, `wiring`) and `file`/`line` in the diff (or the straggler's own location). If nothing breaks these standards, report an empty list and say so briefly, without unrelated observations.
