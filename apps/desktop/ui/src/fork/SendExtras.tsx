// SPDX-License-Identifier: GPL-3.0-or-later
//
// The fork's controls in upstream's Send sheet, kept in this file so the sheet carries one line
// per place they appear: a pass row's tool switches, and the preview step's job panel (who is
// cutting, mirror, the time estimate, print & cut, and a test cut).
import { useState, type ReactNode } from "react";
import * as ipc from "../ipc";
import { loadOperator, operatorForRequest, saveOperator } from "../operator";
import { toCutRequest, type Caps, type PassVm, type PresetLookup } from "../cut/viewmodel";
import type { JobSettings } from "./ipc";
import { presetAdvice } from "../cut/presetDraft";
import { estimateSeconds, formatDuration, testCutControl, toPassSettings } from "./sendModel";

/** Track enhancing and Blade/Pen for one pass, shown only on a machine that has them, and what the
 *  pass's preset says about its material (blade depth, mirror, notes). Unset (`null`) defers to the
 *  pass's preset, as speed and force do. */
export function PassToolToggles({ row, caps, presetLookup, disabled, onChange }: {
  row: PassVm;
  caps: Caps;
  presetLookup: PresetLookup;
  disabled: boolean;
  onChange: (patch: Partial<PassVm>) => void;
}): ReactNode {
  const advice = presetAdvice(presetLookup.presets.find((p) => p.id === row.presetId));
  if (!caps.supportsTrackEnhancing && !caps.supportsPen && advice === null) return null;
  return (
    <div className="mt-1 flex flex-wrap items-center gap-3 text-xs">
      {advice !== null ? <p className="w-full text-muted-foreground">{advice}</p> : null}
      {caps.supportsTrackEnhancing ? (
        <label className="flex items-center gap-1">
          <input
            type="checkbox"
            disabled={disabled}
            checked={row.trackEnhancing === true}
            onChange={(e) => onChange({ trackEnhancing: e.target.checked ? true : null })}
          />
          Track enhancing
        </label>
      ) : null}
      {caps.supportsPen ? (
        <label className="flex items-center gap-1">
          <input
            type="checkbox"
            disabled={disabled}
            checked={row.tool === "Pen"}
            onChange={(e) => onChange({ tool: e.target.checked ? "Pen" : null })}
          />
          Pen (draw, do not cut)
        </label>
      ) : null}
    </div>
  );
}

/** The operator's name as the next cut request should carry it. Read at the moment of the click,
 *  so the field below and the request agree without threading state through the sheet. */
export function currentOperator(): string | null {
  return operatorForRequest(loadOperator());
}

/** Saves what the operator cut with onto the project — each pass's settings and their order — so
 *  the next open of the sheet starts from it. Panel state, not an undo step; best effort, since
 *  the cut has already been accepted and a failed save must not read as a failed cut. */
export async function rememberRows(rows: PassVm[], onError: (msg: string) => void): Promise<void> {
  try {
    for (const row of rows) await ipc.setPassSettings(row.key, toPassSettings(row));
    await ipc.setPassOrder(rows.map((r) => r.key));
  } catch (e) {
    onError(`The cut started, but its settings were not saved with the project: ${ipc.ipcErrorMessage(e)}`);
  }
}

export function SendJobPanel({ rows, presetLookup, connected, status, mismatch, job, registration, onMirror, onError }: {
  rows: (PassVm & { cutLengthMm?: number })[];
  presetLookup: PresetLookup;
  connected: ipc.DeviceInfo | null;
  status: ipc.CutStatus;
  mismatch: boolean;
  job: JobSettings | null | undefined;
  registration: ipc.Registration | null | undefined;
  /** Sets the job's mirror; the sheet replans, since a mirrored plan is different geometry. */
  onMirror: (on: boolean) => void;
  onError: (msg: string) => void;
}): ReactNode {
  const [operator, setOperator] = useState(loadOperator);
  const [sending, setSending] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const mirrored = job?.mirror === true;
  const cutting = rows.filter((r) => r.enabled && r.shapeCount > 0);
  const estimate = cutting.length > 0 ? formatDuration(estimateSeconds(rows, presetLookup)) : null;
  // A material cut face down (heat transfer vinyl) wants a mirrored job. Said, not done: the
  // operator may already have mirrored the artwork itself.
  const wantsMirror = !mirrored && cutting.some((r) => presetLookup.presets.find((p) => p.id === r.presetId)?.mirror === true);
  const test = testCutControl({ status, connected, sending, mismatch });

  const runTestCut = () => {
    if (!test.enabled || connected === null) return;
    // The first pass's settings, enabled or not: a test cut checks the material about to be cut.
    const pass = toCutRequest(connected.instance_id, "", "Color", null, rows.slice(0, 1)).passes[0] ?? {
      key: "all", enabled: true, preset_id: null, speed: null, force: null, repeat_count: null, track_enhancing: null, tool: null,
    };
    setSending(true);
    setNotice(null);
    ipc
      .testCut({ device_instance_id: connected.instance_id, x_mm: 0, y_mm: 0, pass, operator: operatorForRequest(operator) })
      .then(() => setNotice("Test cut sent: a 10 mm square with a triangle, at the media's origin."))
      .catch((e) => onError(ipc.ipcErrorMessage(e)))
      .finally(() => setSending(false));
  };

  return (
    <div className="space-y-2 rounded-lg border border-border bg-card p-3 text-xs">
      <label className="flex items-center justify-between gap-2">
        <span className="text-muted-foreground">Operator</span>
        <input
          aria-label="Operator"
          value={operator}
          placeholder="Who is cutting"
          onChange={(e) => {
            setOperator(e.target.value);
            saveOperator(e.target.value);
          }}
          className="h-7 min-w-0 flex-1 rounded-md border border-input bg-background px-2"
        />
      </label>
      <label className="flex items-center gap-2">
        <input type="checkbox" aria-label="Mirror" checked={mirrored} onChange={(e) => onMirror(e.target.checked)} />
        Mirror (heat transfer vinyl, cut face down)
      </label>
      {wantsMirror ? <p role="status" className="text-warning">This material is cut face down: turn on Mirror unless the artwork is already mirrored.</p> : null}
      {estimate !== null ? (
        <p data-testid="cut-estimate" className="text-muted-foreground" title="Rough: drawing time at the set speeds, plus a few seconds a pass">
          Estimated time: {estimate}
        </p>
      ) : null}
      {registration ? (
        <p role="status" className="rounded-md bg-accent/40 p-2">
          Print &amp; cut: the cutter scans the registration marks before it cuts. Load the printed sheet with its marks at the top left.
        </p>
      ) : null}
      {connected !== null ? (
        <div className="flex items-center gap-2">
          <button
            type="button"
            disabled={!test.enabled}
            title={test.reason ?? "Cuts a small square at the media's origin with the first pass's settings"}
            onClick={runTestCut}
            className="h-7 rounded-md border border-input px-2 disabled:opacity-50"
          >
            Test cut
          </button>
          {notice ? <span className="text-muted-foreground">{notice}</span> : null}
        </div>
      ) : null}
    </div>
  );
}
