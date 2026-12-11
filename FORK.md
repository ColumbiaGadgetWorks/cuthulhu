<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# The ColumbiaGadgetWorks fork

`ColumbiaGadgetWorks/cuthulhu` is `vcolombo/cuthulhu` plus a layer of its own. This file is that
layer's map. `AGENTS.md` (upstream's) still describes the product; read it first.

## Staying in sync with upstream

`main` here must keep `upstream/main` as an ancestor, so GitHub's **Sync fork** button (or
`git merge upstream/main`) keeps working. The rules that keep it that way:

- **Upstream wins where both do the same thing.** When upstream ships a feature the fork already
  had, the fork's copy goes and its data is migrated to upstream's format (see *Migrations*).
- **The fork's code lives in its own files.** New modules, new components, new docs. An edit to an
  upstream file is the smallest hook that wires the fork's file in: a `mod` line, a command in
  `generate_handler!`, a button that opens a fork dialog. A larger edit to an upstream file is a
  conflict waiting for the next sync.
- **Never rewrite or force-push `main`.** Merge upstream in; do not rebase the fork onto it.
- Fork-only docs (this file, `docs/web-ui.md`, `docs/linux/`, `docs/protocol/silhouette-cameo1.md`)
  are not upstream's to change, so they never conflict.

After a sync, run the gates in `AGENTS.md` (`cargo test --workspace --locked`, the UI build with a
committed `dist/`, the IPC inventory), plus `cargo build -p web --locked`, which builds the desktop
crate without Tauri the way the Pi release does.

## What the fork adds

| Area | Where | Notes |
|---|---|---|
| Original Silhouette Cameo (`cameo1`, `0b4d:1121`) | `crates/driver-silhouette/src/model.rs`, `encode.rs`, `usb.rs`; `driver-registry` | Cut-verified on hardware; see `apps/desktop/MANUAL-CHECKLIST.md` § Cameo 1 for what is not. `docs/protocol/silhouette-cameo1.md` cites every fact. |
| Per-machine speed ceiling, track enhancing, pen tool | `driver-core` (`Settings`, `MachineCaps`), `cutplan::preflight`, `cutplan::presets` | Carried by the CLI (`--track-enhancing`, `--pen`), presets and the cut request. |
| Cut job saved with the project | `crates/document/src/job.rs`, `fileio` manifest version 3 | Per-pass settings, pass order, mirror, media, registration. |
| Media bounds and mirror at the chokepoint | `cutplan::plan_cut` | The cutting area is narrowed to the loaded media; mirroring includes upstream's weed lines. |
| Print & cut (registration marks) | `crates/document/src/registration.rs`, `crates/fileio/src/print.rs`, `driver-core` registration session, `ui/src/printcut/` | Cameo 1 only. |
| Shape tools | `crates/document/src/shape_tools.rs`, `crates/geometry/src/offset.rs`, `ui/src/shapes/`, `ui/src/interaction/nest.ts` | Offset/contour, copies, weld, to path, nest. Editable text. |
| Usage log | `apps/desktop/src/usage.rs`, `ui/src/usage/` | `<config_dir>/cuthulhu/usage.jsonl`, with CSV export. |
| Shared presets file, material notes and blade depth | `apps/desktop/src/settings.rs`, `ui/src/cut/PresetsLocationRow.tsx` | `<config_dir>/cuthulhu/settings.json` holds `presets_path`. |
| Browser UI on a Raspberry Pi | `apps/web/`, `ui/src/transport.ts`, `ui/src/web/`, `docs/web-ui.md` | `cuthulhu-web` answers the desktop's IPC commands over HTTP; the desktop crate builds without Tauri for it (`default-features = false`). |
| LightBurn bridge (`cuthulhu-grbld`) | `crates/grbl-host/`, `docs/lightburn.md`, `setup-new.md`, `TESTING.md` | GRBL over TCP (port 23) so LightBurn can send to a Silhouette; replaces `cuthulhu-web` on its Pi. Branch `grbl-listener` until merged; not yet verified on hardware. |
| Linux packaging and releases | `apps/desktop/linux/`, `tauri.linux.conf.json`, `.github/workflows/release*.yml`, `Cross.toml` | `.deb`/`.rpm` with the udev rule; `v*` tags for the desktop, `web-v*` tags for the Pi. |

Dropped in favour of upstream when the fork was synced on 2026-12-11: the fork's simple
LightBurn-style dock and Classic toggle (upstream's Send sheet, Job panel and colour Layers cover
it), the Weed box tool (upstream's per-pass weed border and lines), and the Cut Host without
sign-in (upstream kept per-client tokens and added a protocol version).

## Migrations

What changed for a running install when the fork was synced with upstream, and how each is handled:

- **Cut Host sign-in is back.** A Pi set up while the fork had no tokens has a `cutd.toml` with no
  `[tokens]` table, and the daemon now refuses to start on it. Run
  `sudo cuthulhu-cutd migrate-tokens --config /etc/cuthulhu/cutd.toml` (see `docs/cut-host.md`):
  it backs the file up, adds a `[tokens]` entry with a fresh random token, keeps the file's owner,
  and prints the token. Running it again changes nothing. Each desktop then pairs again once with
  that token. A desktop's `hosts.json` entries saved without a token load as "pair again".
- **Projects** keep manifest version 3. Upstream is at version 2; if upstream ever ships its own
  version 3 the fork must renumber its step, not reuse the number.
- **Preferences.** Upstream's appearance and units live in their own file; the fork's
  `settings.json` (presets location) is untouched.
- **Operator name** was kept by the simple dock in the browser's local storage under the same key
  the Send sheet now reads, so it carries over.

## Releasing

See `summary.md` § *How to release a change*. In short: pass the gates, bump `apps/web/Cargo.toml`
for a Pi release and run `release-web.yml` with a `web-v*` tag; desktop releases use `v*` tags and
`release.yml`.
