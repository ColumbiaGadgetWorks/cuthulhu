// SPDX-License-Identifier: GPL-3.0-or-later
//
// The fork's IPC commands. `../ipc.ts` re-exports this file, so a caller imports them from
// `../ipc` like any other command; they live here so that upstream's `ipc.ts` carries one line of
// the fork rather than a few hundred.
import { save as dialogSave, open as dialogOpen } from "@tauri-apps/plugin-dialog";
import type { ConfiguredPassDto } from "../cut/viewmodel";
import { download, invoke, isWeb } from "../transport";
import type { CutStarted, PassKey } from "../ipc";

// --- shape tools ---

/** A new contour `distanceMm` around the selection (negative insets), one undo. */
export async function offsetShapes(args: { ids: number[]; distanceMm: number; union: boolean; join: "Round" | "Miter" | "Bevel" }) {
  return invoke("offset_shapes", args);
}

/** The selection repeated into a `cols` × `rows` grid, gaps measured between boxes; one undo. */
export async function arrayCopies(args: { ids: number[]; cols: number; rows: number; gapXMm: number; gapYMm: number }) {
  return invoke("array_copies", args);
}

/** Rewrite a Text node's words, size and family in place; one undo. */
export async function updateText(args: { id: number; family: string; sizeMm: number; text: string }) {
  return invoke("update_text", args);
}

/** Every selected shape (and every shape under a selected container) becomes a Path of its outline. */
export async function convertToPath(args: { ids: number[] }) {
  return invoke("convert_to_path", args);
}

/** The selection unioned into one Path, replacing it; one undo. */
export async function weld(args: { ids: number[] }) {
  return invoke("weld", args);
}

/** `rgba` is `0xRRGGBBAA`, the document's `Style` encoding. One undo step for the selection. */
export async function setStrokeColor(args: { ids: number[]; rgba: number }) {
  return invoke("set_stroke_color", args);
}

// --- the cut job saved with the project (mirrors document::JobSettings) ---

/** Mirrors `document::PassSettings`: one pass's saved choices. `null` defers to the preset. */
export type PassSettings = {
  output: boolean;
  preset_id: string | null;
  speed: number | null;
  force: number | null;
  repeat_count: number | null;
  track_enhancing: boolean | null;
  pen: boolean | null;
};

/** Mirrors `document::JobSettings`. Absent from a document saved before it existed. */
export type JobSettings = {
  pass_settings: Record<PassKey, PassSettings>;
  pass_order: PassKey[];
  mirror: boolean;
  /** Mirrors `document::Registration`: the Group holding the marks, and whether the cut uses them. */
  registration?: { marks: number; enabled: boolean } | null;
};

/** `value: null` forgets the pass's settings. Saved with the project; not an undo step. */
export async function setPassSettings(key: PassKey, value: PassSettings | null) {
  return invoke("set_pass_settings", { key, value });
}

export async function setPassOrder(order: PassKey[]) {
  return invoke("set_pass_order", { order });
}

export async function setMirror(on: boolean) {
  return invoke("set_mirror", { on });
}

/** Sizes the artboard to the loaded media, clamped by the backend to the machine's reach. */
export async function setMedia(wMm: number, hMm: number) {
  return invoke("set_media", { wMm, hMm });
}

export type TestCutRequest = {
  device_instance_id: string;
  x_mm: number;
  y_mm: number;
  pass: ConfiguredPassDto;
  operator?: string | null;
};

/** Cuts Silhouette's test figure (10 mm square, triangle inside) at a point with one pass's
 *  settings, through the same plan and preflight as a real cut. */
export async function testCut(request: TestCutRequest): Promise<CutStarted> {
  return invoke("test_cut", { request });
}

// --- print & cut (registration marks) ---

/** Mirrors `document::Paper`. */
export type Paper = "letter" | "a4";

/** Mirrors `document::RegistrationArea`: where the marks are, in mm from the sheet's top-left
 *  corner — the top-left square's corner, and the distances to the other two marks' corners. */
export type RegistrationArea = {
  origin_x_mm: number;
  origin_y_mm: number;
  width_mm: number;
  length_mm: number;
};

/** Mirrors `driver_core::Registration` — the same four facts as they travel with a cut. */
export type Registration = {
  originXMm: number;
  originYMm: number;
  widthMm: number;
  lengthMm: number;
};

/** Mirrors `desktop::state::RegistrationStatus`. `marks` is null when the document has none
 *  (including after their add was undone); `problem` says why marks that are there cannot be read. */
export type RegistrationStatus = {
  marks: number | null;
  enabled: boolean;
  area: RegistrationArea | null;
  problem: string | null;
};

/** The template's default layout on a sheet of `paper`. */
export async function registrationAreaForPaper(paper: Paper): Promise<RegistrationArea> {
  return invoke("registration_area_for_paper", { paper });
}

/** Lays out the marks (replacing any already there) as one undo step, and turns registration on. */
export async function addRegistrationMarks(area: RegistrationArea) {
  return invoke("add_registration_marks", { area });
}

/** Refused when turning it on with no marks to register against. */
export async function setRegistrationEnabled(on: boolean): Promise<void> {
  return invoke("set_registration_enabled", { on });
}

export async function registrationStatus(): Promise<RegistrationStatus> {
  return invoke("registration_status", {});
}

/** Writes the printable sheet — marks and artwork at true size on `paper` — to `path`. */
export async function exportPrintSvg(path: string, paper: Paper): Promise<void> {
  await invoke("export_print_svg", { path, paper });
  if (isWeb()) download(path);
}

// In a browser a "path" is the name the server keeps the file under, and the download is the save.
export async function pickPrintPath(): Promise<string | null> {
  if (isWeb()) return "cuthulhu-print.svg";
  return dialogSave({ defaultPath: "cuthulhu-print.svg", filters: [{ name: "SVG for printing", extensions: ["svg"] }] });
}

// --- usage log (mirrors desktop::usage) ---

export type UsageOutcome = "completed" | "cancelled" | "failed" | "unknown";

/** One pass of a logged job, with the settings it was actually cut with (resolved, not typed). */
export type UsagePass = {
  key: PassKey;
  preset_id: string | null;
  preset_name: string | null;
  speed: number | null;
  force: number | null;
  repeat_count: number;
  /** This pass's share of the job's length. */
  cut_length_mm: number;
};

/** One line of `<config_dir>/cuthulhu/usage.jsonl`. Times are RFC 3339 in UTC. */
export type UsageEntry = {
  started_at: string;
  ended_at: string;
  duration_s: number;
  operator: string | null;
  machine_id: string;
  device_instance_id: string;
  /** The Cut Host's id when the job ran on one. */
  host: string | null;
  /** The project's file name when it had been saved or opened. */
  document: string | null;
  passes: UsagePass[];
  /** Blade travel while cutting, counting every repeat. */
  cut_length_mm: number;
  outcome: UsageOutcome;
  error: string | null;
};

/** The newest `limit` jobs, newest first. */
export async function usageLog(limit: number): Promise<UsageEntry[]> {
  return invoke("usage_log", { limit });
}

/** Writes the whole log as CSV at `path`; answers how many jobs it holds. */
export async function exportUsageCsv(path: string): Promise<number> {
  const n = await invoke<number>("export_usage_csv", { path });
  if (isWeb()) download(path);
  return n;
}

export async function pickCsvSavePath(): Promise<string | null> {
  if (isWeb()) return "cuthulhu-usage.csv";
  return dialogSave({ defaultPath: "cuthulhu-usage.csv", filters: [{ name: "CSV", extensions: ["csv"] }] });
}

// --- where presets live (mirrors desktop::settings::PresetsLocation) ---

export type PresetsLocation = { path: string; custom: boolean; defaultPath: string };

export async function getPresetsLocation(): Promise<PresetsLocation> {
  return invoke("get_presets_location", {});
}

/** A file, or a folder meaning `presets.json` inside it; `null` goes back to this computer's own
 *  file. Refused with `presets_unreachable` when the folder is not there (an unmounted share). */
export async function setPresetsLocation(path: string | null): Promise<PresetsLocation> {
  return invoke("set_presets_location", { path });
}

/** A folder rather than a file, so a share that holds no presets yet can still be chosen. */
export async function pickPresetsFolder(): Promise<string | null> {
  // The server keeps its own presets; there is no folder of the browser's to point it at.
  if (isWeb()) return null;
  const r = await dialogOpen({ directory: true, multiple: false, title: "Folder for the shared presets.json" });
  return typeof r === "string" ? r : null;
}
