// SPDX-License-Identifier: GPL-3.0-or-later
import { describe, expect, it } from "vitest";
import { DISCONNECTED_STATUS, type CutStatus, type DeviceInfo } from "../ipc";
import type { PassVm } from "../cut/viewmodel";
import { estimateSeconds, formatDuration, fromPassSettings, orderRows, seedFromJob, testCutControl, toPassSettings } from "./sendModel";

const row = (key: string, extra: Partial<PassVm> = {}): PassVm => ({
  key, shapeCount: 1, enabled: true, presetId: null, speed: null, force: null, repeatCount: null, ...extra,
});

const cameo1: DeviceInfo = {
  instance_id: "usb:sn:A", machine_id: "cameo1", transport: { Usb: { locator: "sn:A" } }, candidate: false, host: null,
} as DeviceInfo;
const READY: CutStatus = { ...DISCONNECTED_STATUS, phase: "Idle", actions: { cut: true, cancel: false, resume: false, confirm: false } };

describe("pass settings saved with the project", () => {
  it("round-trip between a row and the document's PassSettings", () => {
    const settings = { enabled: false, presetId: "v", speed: 4, force: null, repeatCount: 2, trackEnhancing: true, tool: "Pen" as const };
    expect(fromPassSettings(toPassSettings(settings))).toEqual(settings);
    const blank = { enabled: true, presetId: null, speed: null, force: null, repeatCount: null, trackEnhancing: null, tool: null };
    expect(toPassSettings(blank)).toMatchObject({ output: true, pen: null, track_enhancing: null });
    expect(fromPassSettings(toPassSettings(blank))).toEqual(blank);
  });

  // A document from upstream's backend, or one never cut, has no job; its rows come back as planned.
  it("seeds fresh rows from the job, in its order, and leaves them alone without one", () => {
    const rows = [row("color:ff0000ff"), row("color:0000ffff"), row("preset:htv")];
    expect(seedFromJob(rows, undefined)).toBe(rows);
    const job = {
      pass_settings: {
        "color:0000ffff": toPassSettings({ ...row("x"), speed: 7, enabled: false }),
        // The saved preset was cleared; the pass keeps the one it is keyed on.
        "preset:htv": toPassSettings({ ...row("x"), presetId: null }),
      },
      pass_order: ["color:0000ffff", "gone", "color:ff0000ff"],
      mirror: false,
    };
    const seeded = seedFromJob(rows, job);
    expect(seeded.map((r) => r.key)).toEqual(["color:0000ffff", "color:ff0000ff", "preset:htv"]);
    expect(seeded[0]).toMatchObject({ speed: 7, enabled: false });
    expect(seeded[1]).toEqual(rows[0]);
    expect(seeded[2].presetId).toBe("htv");
  });

  it("orders saved keys first, then the rest as planned, skipping keys with no pass", () => {
    const rows = ["a", "b", "c"].map((key) => ({ key }));
    expect(orderRows(rows, ["c", "zzz", "a"]).map((r) => r.key)).toEqual(["c", "a", "b"]);
    expect(orderRows(rows, []).map((r) => r.key)).toEqual(["a", "b", "c"]);
  });
});

describe("testCutControl", () => {
  it("allows a test cut on a ready cutter for this design, and says why not otherwise", () => {
    expect(testCutControl({ status: READY, connected: cameo1, sending: false, mismatch: false })).toEqual({ enabled: true, reason: null });
    expect(testCutControl({ status: READY, connected: null, sending: false, mismatch: false }).reason).toBe("Connect a cutter first");
    expect(testCutControl({ status: READY, connected: cameo1, sending: false, mismatch: true }).enabled).toBe(false);
    expect(testCutControl({ status: READY, connected: cameo1, sending: true, mismatch: false }).reason).toBe("Sending…");
    // Permission is the status's actions, not its phase.
    const busy = { ...READY, actions: { ...READY.actions, cut: false } };
    expect(testCutControl({ status: busy, connected: cameo1, sending: false, mismatch: false }).reason).toBe("The cutter is not ready");
  });
});

describe("estimateSeconds", () => {
  const lookup = { presets: [{ id: "v", name: "Vinyl", machine_id: "cameo1", builtin: true, settings: { speed: 5, force: 10, repeat_count: 2 } }], loaded: true };
  it("reads speed n as n cm/s, applies repeats, adds per-pass overhead, and skips disabled rows", () => {
    const a = { ...row("color:ff0000ff"), cutLengthMm: 500 };
    const b = { ...row("color:0000ffff"), cutLengthMm: 900 };
    // 500 mm at 100 mm/s = 5 s, plus 4 s overhead.
    expect(estimateSeconds([{ ...a, speed: 10 }], lookup)).toBeCloseTo(9);
    // From the preset: 500 mm × 2 runs at 50 mm/s = 20 s + 4.
    expect(estimateSeconds([{ ...a, presetId: "v" }], lookup)).toBeCloseTo(24);
    expect(estimateSeconds([a, { ...b, enabled: false }], lookup)).toBeCloseTo(500 / 50 + 4);
    // Upstream's backend sends no length: the overhead alone.
    expect(estimateSeconds([row("all")], lookup)).toBeCloseTo(4);
  });
  it("formats", () => {
    expect(formatDuration(42)).toBe("42 s");
    expect(formatDuration(125)).toBe("2 min 5 s");
    expect(formatDuration(3720)).toBe("1 h 2 min");
  });
});
