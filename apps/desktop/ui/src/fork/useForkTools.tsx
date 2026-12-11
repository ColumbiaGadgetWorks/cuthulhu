// SPDX-License-Identifier: GPL-3.0-or-later
//
// The fork's editing tools and dialogs, as one hook that upstream's App calls once: a Tools menu
// for the top bar, the dialogs it opens, and text editing on double-click. Kept here so App
// carries a handful of lines of the fork rather than its state and handlers.
import { useEffect, useState, type ReactNode } from "react";
import { ChevronDown, Wrench } from "lucide-react";
import * as ipc from "../ipc";
import type { DocSnapshot } from "../App";
import type { Move, Unit } from "../interaction/align";
import type { SendTime } from "../interaction/useCanvasInteraction";
import { nest } from "../interaction/nest";
import { unionBounds, type Scene } from "../render/hittest";
import type { Bounds } from "../render/hittest";
import { Button } from "../components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "../components/ui/dropdown-menu";
import { ShapeToolDialog } from "../shapes/ShapeToolDialog";
import { COPIES_FORM, NEST_FORM, OFFSET_FORM, nestRefusal, type NestRequest } from "../shapes/viewmodel";
import { PrintCutDialog } from "../printcut/PrintCutDialog";
import { UsageLogDialog } from "../usage/UsageLogDialog";
import { TextDialog } from "../text/TextDialog";
import { selectedText, type TextSource } from "../text/viewmodel";
import { download, isWeb } from "../transport";
import { PiFilesDialog } from "../web/PiFilesDialog";
import { ServerDialog } from "../web/ServerDialog";
import { checkForUpdate } from "../web/server";
import "./fork.css";

/** How far inside the registration marks' outer corners nested pieces start, mm. */
const MARKS_INSET_MM = 6;

type Tool = "offset" | "copies" | "nest" | "print" | "usage" | "files" | "server" | null;

type NodeOpJson = { Add?: { parent: number; node: { id: number } } };

export function useForkTools(a: {
  doc: DocSnapshot | null;
  selected: number[];
  setSelected: (ids: number[]) => void;
  /** Outermost selected ids, as align uses them. */
  units: number[];
  expand: (ids: number[]) => number[];
  unitsOf: (s: Scene, ids: number[], expand: (ids: number[]) => number[]) => Unit[];
  interaction: {
    editsLockNow: () => unknown;
    effectiveScene: Scene;
    transformEach: (key: string, make: (scene: Scene, now: SendTime) => Move[]) => void;
  };
  edit: (fn: () => Promise<unknown>) => Promise<boolean>;
  run: (fn: () => Promise<unknown>) => Promise<boolean>;
  refresh: () => Promise<unknown>;
  setError: (msg: string | null) => void;
  lastPath: string | null;
  setLastPath: (p: string) => void;
  /** Loads a project the way File → Open does. */
  openPath: (p: string) => Promise<void>;
}) {
  const { doc, selected, setSelected, units, expand, unitsOf, interaction, edit, run, setError } = a;
  const [tool, setTool] = useState<Tool>(null);
  const [editingText, setEditingText] = useState<TextSource | null>(null);
  const [updateAvailable, setUpdateAvailable] = useState(false);
  // Asked once per page load, quietly: a Pi with no internet just never shows the badge.
  useEffect(() => {
    if (!isWeb()) return;
    checkForUpdate().then((c) => setUpdateAvailable(c.updateAvailable), () => {});
  }, []);

  // Commands that add shapes select what they added, so the next move or delete acts on it.
  const selectAdded = (delta: unknown) => {
    if (!Array.isArray(delta)) return;
    const adds = (delta as NodeOpJson[]).flatMap((o) => (o.Add ? [o.Add] : []));
    const ids = new Set(adds.map((x) => x.node.id));
    const outer = adds.filter((x) => !ids.has(x.parent)).map((x) => x.node.id);
    if (outer.length > 0) setSelected(outer);
  };

  // Mirrored in place about the selection's centre, read when it is sent like align's moves.
  const flip = (axis: "x" | "y") => {
    const ids = units;
    interaction.transformEach(`flip:${axis}:${ids.join(",")}`, (sc, now) => {
      const shapes = new Set(now.expand(ids));
      const boxes = sc.nodes.filter((n) => shapes.has(n.id)).map((n) => n.bounds);
      if (boxes.length === 0) return [];
      const b = unionBounds(boxes);
      return [{ ids, m: axis === "x" ? [-1, 0, 0, 1, 2 * b.x + b.w, 0] : [1, 0, 0, -1, 0, 2 * b.y + b.h] }];
    });
  };

  // Through the canvas queue, like align: every piece's move is one batch and one undo. Checked
  // against the scene on screen first, so a nest that cannot place every piece moves none.
  const onNest = async ({ gapMm, allowTurn }: NestRequest): Promise<boolean> => {
    if (interaction.editsLockNow() !== null) {
      setError("Wait for the document to finish loading before nesting");
      return false;
    }
    if (!doc) return false;
    // With registration on, the marks stay where they were printed and the pieces are packed
    // inside them, where preflight will accept them; moved marks no longer match the sheet.
    const reg = doc.job?.registration?.enabled ? doc.job.registration.marks : null;
    const ids = units.filter((id) => id !== reg);
    const areaIn = (sc: Scene, artboard: Bounds, ex: (ids: number[]) => number[]): Bounds => {
      if (reg === null) return artboard;
      const shapes = new Set(ex([reg]));
      const boxes = sc.nodes.filter((n) => shapes.has(n.id)).map((n) => n.bounds);
      if (boxes.length === 0) return artboard;
      const b = unionBounds(boxes);
      // ponytail: inset past the corner marks' 5 mm square and arms by a fixed 6 mm rather than
      // packing around the marks' true outlines.
      return { x: b.x + MARKS_INSET_MM, y: b.y + MARKS_INSET_MM, w: b.w - 2 * MARKS_INSET_MM, h: b.h - 2 * MARKS_INSET_MM };
    };
    const sc0 = interaction.effectiveScene;
    const refusal = nestRefusal(nest(unitsOf(sc0, ids, expand), areaIn(sc0, doc.artboard, expand), gapMm, allowTurn), allowTurn);
    if (refusal) {
      setError(refusal);
      return false;
    }
    setError(null);
    interaction.transformEach(`nest:${[...ids].sort((p, q) => p - q).join(",")}`, (sc, now) => {
      if (!now.artboard) return [];
      const r = nest(unitsOf(sc, ids, now.expand), areaIn(sc, now.artboard, now.expand), gapMm, allowTurn);
      return nestRefusal(r, allowTurn) ? [] : r.moves;
    });
    return true;
  };

  const none = selected.length === 0;
  const textSelected = doc ? selectedText(doc.nodes, selected) : null;
  const count = units.length;
  const selectionNote = `${count} piece${count === 1 ? "" : "s"} selected`;

  const item = (label: string, onSelect: () => void, disabled = false) => (
    <DropdownMenuItem key={label} disabled={disabled} onSelect={onSelect}>{label}</DropdownMenuItem>
  );

  const menu: ReactNode = (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm" aria-label="Tools">
          <Wrench />
          Tools
          {updateAvailable ? <span className="size-1.5 rounded-full bg-success" aria-label="Update available" /> : null}
          <ChevronDown className="opacity-60" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="w-56">
        {item("Edit text…", () => textSelected && setEditingText(textSelected), textSelected === null)}
        {item("Offset…", () => setTool("offset"), none)}
        {item("Copies…", () => setTool("copies"), none)}
        {item("Duplicate", () => void edit(async () => selectAdded(await ipc.arrayCopies({ ids: selected, cols: 2, rows: 1, gapXMm: 5, gapYMm: 0 }))), none)}
        {/* Replaces the selection, so what is selected afterwards is the one welded Path. */}
        {item("Weld", () => void edit(async () => selectAdded(await ipc.weld({ ids: selected }))), none)}
        {item("To path", () => void edit(() => ipc.convertToPath({ ids: selected })), none)}
        {item("Flip horizontal", () => flip("x"), none)}
        {item("Flip vertical", () => flip("y"), none)}
        {item("Nest…", () => setTool("nest"), count === 0)}
        <DropdownMenuSeparator />
        {item("Print & cut…", () => setTool("print"))}
        {item("Usage log…", () => setTool("usage"))}
        {isWeb() ? (
          <>
            <DropdownMenuSeparator />
            {item("Files on the Pi…", () => setTool("files"))}
            {item("Download project", () =>
              void run(async () => {
                const name = a.lastPath ?? (await ipc.pickSavePath());
                if (!name) return;
                await ipc.saveProject({ path: name });
                a.setLastPath(name);
                download(name);
              }),
            )}
            {item(updateAvailable ? "Server (update available)…" : "Server…", () => setTool("server"))}
          </>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );

  const close = () => setTool(null);
  const dialogs: ReactNode = (
    <>
      {tool === "offset" ? (
        <ShapeToolDialog
          form={OFFSET_FORM}
          note={selectionNote}
          onApply={(r) => edit(async () => selectAdded(await ipc.offsetShapes({ ids: selected, distanceMm: r.distanceMm, union: r.union, join: r.join })))}
          onClose={close}
        />
      ) : null}
      {tool === "copies" ? (
        <ShapeToolDialog
          form={COPIES_FORM}
          note={selectionNote}
          onApply={(r) => edit(async () => selectAdded(await ipc.arrayCopies({ ids: selected, ...r })))}
          onClose={close}
        />
      ) : null}
      {tool === "nest" ? (
        <ShapeToolDialog form={NEST_FORM} note={`${selectionNote}, packed across the media from its top`} onApply={onNest} onClose={close} />
      ) : null}
      {tool === "print" ? <PrintCutDialog onChanged={a.refresh} onClose={close} /> : null}
      {tool === "usage" ? <UsageLogDialog onClose={close} /> : null}
      {tool === "files" ? (
        <PiFilesDialog
          onOpen={(name) => {
            close();
            void run(() => a.openPath(name));
          }}
          onClose={close}
        />
      ) : null}
      {tool === "server" ? <ServerDialog onClose={close} /> : null}
      {editingText !== null ? (
        <TextDialog
          editing={editingText}
          onSubmit={(t) => edit(() => ipc.updateText({ id: editingText.id, family: t.family, sizeMm: t.sizeMm, text: t.text }))}
          onClose={() => setEditingText(null)}
        />
      ) : null}
    </>
  );

  /** The mat chosen in the status bar is the media the cut is bounded by: preflight refuses a
   *  shape off it (the fork's media bounds at the chokepoint), and it is saved with the project. */
  const syncMedia = (mat: Bounds) => {
    void run(() => ipc.setMedia(mat.w, mat.h));
  };

  /** Double-click on a selected text opens it for editing; anything else is left to the canvas. */
  const onCanvasDoubleClick = () => {
    if (textSelected) setEditingText(textSelected);
  };

  return { menu, dialogs, onCanvasDoubleClick, syncMedia };
}
