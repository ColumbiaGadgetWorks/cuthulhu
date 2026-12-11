// SPDX-License-Identifier: GPL-3.0-or-later
//
// The fork's additions to upstream's Send sheet, as pure functions: the pass settings saved with
// the project, the rough time estimate, and when Test cut may run. Ported from the simple dock
// the fork dropped for upstream's sheet.
import type { CutStatus, DeviceInfo, PassKey } from "../ipc";
import type { JobSettings, PassSettings } from "./ipc";
import { presetIdForKey, type PassVm, type PresetLookup } from "../cut/viewmodel";

/** What the operator set on a pass row: everything but what the planner says about it. */
export type RowSettings = Pick<PassVm, "enabled" | "presetId" | "speed" | "force" | "repeatCount" | "trackEnhancing" | "tool">;

export type Control = { enabled: boolean; reason: string | null };

/** A row's settings as the document saves them. */
export function toPassSettings(row: RowSettings): PassSettings {
  return {
    output: row.enabled,
    preset_id: row.presetId,
    speed: row.speed,
    force: row.force,
    repeat_count: row.repeatCount,
    track_enhancing: row.trackEnhancing ?? null,
    pen: row.tool === undefined || row.tool === null ? null : row.tool === "Pen",
  };
}

/** A saved pass back into row settings. */
export function fromPassSettings(l: PassSettings): RowSettings {
  return {
    enabled: l.output,
    presetId: l.preset_id,
    speed: l.speed,
    force: l.force,
    repeatCount: l.repeat_count,
    trackEnhancing: l.track_enhancing,
    tool: l.pen === null ? null : l.pen ? "Pen" : "Blade",
  };
}

/** Passes in the operator's saved order: keys named in `order` first, in that order, then the
 *  rest as the planner listed them. A saved key with no pass today is skipped, not an error —
 *  its colour is simply not in the design right now. */
export function orderRows<T extends { key: PassKey }>(rows: T[], order: PassKey[]): T[] {
  const rank = new Map(order.map((k, i) => [k, i]));
  return rows
    .map((r, i) => ({ r, i }))
    .sort((a, b) => (rank.get(a.r.key) ?? order.length + a.i) - (rank.get(b.r.key) ?? order.length + b.i))
    .map((x) => x.r);
}

/** Fresh rows from a plan, with what the project saved for each pass laid over them and put in
 *  the saved order. A document from upstream's backend, or one never cut, has no job: the rows
 *  come back as they were. A preset-keyed pass whose saved preset is gone keeps its own key's. */
export function seedFromJob<T extends PassVm>(rows: T[], job: JobSettings | null | undefined): T[] {
  if (!job) return rows;
  const seeded = rows.map((r) => {
    const saved = job.pass_settings?.[r.key];
    if (!saved) return r;
    const s = fromPassSettings(saved);
    return { ...r, ...s, presetId: s.presetId ?? presetIdForKey(r.key) };
  });
  return orderRows(seeded, job.pass_order ?? []);
}

/** What Test cut may do: the same permission as Cut (a connected, ready cutter for this design's
 *  machine), less the need for anything drawn. Permission is read from `status.actions`, never
 *  re-derived from the phase (AGENTS.md). */
export function testCutControl(args: { status: CutStatus; connected: DeviceInfo | null; sending: boolean; mismatch: boolean }): Control {
  if (args.connected === null) return { enabled: false, reason: "Connect a cutter first" };
  if (args.mismatch) return { enabled: false, reason: "The design is set up for another machine" };
  if (args.sending) return { enabled: false, reason: "Sending…" };
  if (!args.status.actions.cut) return { enabled: false, reason: "The cutter is not ready" };
  return { enabled: true, reason: null };
}

/** What a machine falls back to with no speed set, for estimating only. */
const DEFAULT_SPEED = 5;
/** Seconds each pass costs beyond its drawing: lowering, settling, the move to the next pass. */
const PASS_OVERHEAD_S = 4;

/** Seconds the enabled passes will take, roughly.
 *
 *  ponytail: speed `n` is read as n cm/s — Silhouette's own description of the scale — and
 *  travel moves and acceleration are ignored, so this is a guide for "is this a coffee or a
 *  lunch", not a promise. A per-machine feed-rate table measured on hardware is the upgrade. */
export function estimateSeconds(rows: (PassVm & { cutLengthMm?: number })[], lookup: PresetLookup): number {
  let total = 0;
  for (const r of rows) {
    if (!r.enabled || r.shapeCount === 0) continue;
    const preset = r.presetId !== null ? lookup.presets.find((p) => p.id === r.presetId) : undefined;
    const repeat = r.repeatCount ?? preset?.settings.repeat_count ?? 1;
    const speed = r.speed ?? preset?.settings.speed ?? DEFAULT_SPEED;
    total += ((r.cutLengthMm ?? 0) * repeat) / (speed * 10) + PASS_OVERHEAD_S;
  }
  return total;
}

export function formatDuration(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} min ${s % 60} s`;
  return `${Math.floor(m / 60)} h ${m % 60} min`;
}
