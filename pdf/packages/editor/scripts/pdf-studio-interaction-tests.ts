// Guards for PDF Studio's page menu, Hand tool wheel, frame batching and edit safety (QF-9400 to QF-9403).
// Run: node --import ./scripts/lib/register-tsx-alias.mjs --import tsx scripts/pdf-studio-interaction-tests.ts
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { createEditQueue, looksLikePdf, verifyPageStructure, type PageSize } from "../src/components/document-editor/pdf-studio/pdf-studio-edit-guard.ts";
import { dropDestination, edgeScrollDelta, moveChoices, parsePagePosition } from "../src/components/document-editor/pdf-studio/pdf-studio-page-menu.ts";
import { createFactorCoalescer, createFrameCoalescer, isTrackpadScroll, wheelIntent, wheelZoomFactor } from "../src/components/document-editor/pdf-studio/pdf-studio-wheel.ts";

const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");
const studio = "src/components/document-editor/pdf-studio";
const wheel = (over: Partial<{ ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; deltaX: number; deltaY: number; deltaMode: number }> = {}) => ({ ctrlKey: false, metaKey: false, shiftKey: false, deltaX: 0, deltaY: 100, deltaMode: 0, ...over });
const off = { hand: false, space: false };

test("QF-9400 the Hand tool and Space never take the wheel: it scrolls", () => {
  for (const state of [{ hand: true, space: false }, { hand: false, space: true }, { hand: true, space: true }]) {
    assert.equal(wheelIntent(wheel({ deltaY: 100 }), state), "scroll", JSON.stringify(state));
    assert.equal(wheelIntent(wheel({ deltaY: -120 }), state), "scroll");
    assert.equal(wheelIntent(wheel({ deltaY: 3, deltaMode: 1 }), state), "scroll");
    assert.equal(wheelIntent(wheel({ shiftKey: true }), state), "scroll", "Shift+wheel scrolls sideways");
  }
});

test("QF-9400 Ctrl or Cmd with the wheel (and a pinch) zooms, in every tool", () => {
  for (const state of [off, { hand: true, space: false }, { hand: false, space: true }]) {
    assert.equal(wheelIntent(wheel({ ctrlKey: true }), state), "zoom");
    assert.equal(wheelIntent(wheel({ metaKey: true, deltaY: 4 }), state), "zoom");
  }
});

test("QF-9400 a trackpad's smooth scroll scrolls; a mouse notch still zooms in the editing tools (QF-4213)", () => {
  assert.equal(wheelIntent(wheel({ deltaY: 7 }), off), "scroll");
  assert.equal(wheelIntent(wheel({ deltaY: 23.5 }), off), "scroll", "fractional pixels are a trackpad");
  assert.equal(wheelIntent(wheel({ deltaY: 40, deltaX: 12 }), off), "scroll", "a diagonal swipe");
  assert.equal(wheelIntent(wheel({ deltaX: 90, deltaY: 10 }), off), "scroll", "a sideways swipe");
  assert.equal(wheelIntent(wheel({ deltaY: 100 }), off), "zoom");
  assert.equal(wheelIntent(wheel({ deltaY: -120 }), off), "zoom");
  assert.equal(wheelIntent(wheel({ deltaY: 3, deltaMode: 1 }), off), "zoom", "a line-mode wheel (Firefox)");
  assert.equal(isTrackpadScroll({ deltaX: 0, deltaY: 100, deltaMode: 0 }), false);
});

test("QF-9400 one wheel event zooms by a bounded factor", () => {
  assert.ok(wheelZoomFactor({ deltaY: -100, deltaMode: 0 }) > 1);
  assert.ok(wheelZoomFactor({ deltaY: 100, deltaMode: 0 }) < 1);
  assert.ok(wheelZoomFactor({ deltaY: -100000, deltaMode: 0 }) <= Math.exp(120 * 0.0025) + 1e-9, "a huge delta is clamped");
  assert.ok(Math.abs(wheelZoomFactor({ deltaY: 0, deltaMode: 0 }) - 1) < 1e-12);
});

function fakeFrames() {
  const queue: Array<() => void> = [];
  return { schedule: (callback: () => void) => queue.push(callback), cancel: (id: number) => { queue[id - 1] = () => undefined; }, tick: () => { const run = queue.splice(0); run.forEach((callback) => callback()); }, size: () => queue.length };
}

test("QF-9403 many events of a frame are applied once, to the last one; flush applies now; cancel drops", () => {
  const frames = fakeFrames();
  const seen: number[] = [];
  const batch = createFrameCoalescer<number>((value) => seen.push(value), frames.schedule, frames.cancel);
  [1, 2, 3, 4].forEach((value) => batch.push(value));
  assert.equal(frames.size(), 1, "one frame is asked for");
  frames.tick();
  assert.deepEqual(seen, [4]);
  batch.push(5);
  batch.flush();
  assert.deepEqual(seen, [4, 5], "flush applies at once");
  frames.tick();
  assert.deepEqual(seen, [4, 5], "the cancelled frame does nothing more");
  batch.push(6);
  batch.cancel();
  frames.tick();
  assert.deepEqual(seen, [4, 5], "cancel drops what waited");
});

test("QF-9403 zoom steps of a frame multiply, so no step is lost", () => {
  const frames = fakeFrames();
  const seen: number[] = [];
  const zoom = createFactorCoalescer((factor) => seen.push(factor), frames.schedule, frames.cancel);
  zoom.push(1.1);
  zoom.push(1.1);
  zoom.push(0.5);
  frames.tick();
  assert.equal(seen.length, 1);
  assert.ok(Math.abs(seen[0] - 1.1 * 1.1 * 0.5) < 1e-12);
  zoom.push(2);
  zoom.cancel();
  frames.tick();
  assert.equal(seen.length, 1);
});

test("QF-9401 a dragged page lands before or after the page it was dropped on, for every page and position", () => {
  for (let count = 1; count <= 7; count += 1) {
    for (let from = 1; from <= count; from += 1) {
      for (let target = 1; target <= count; target += 1) {
        if (target === from) continue;
        for (const position of ["before", "after"] as const) {
          const pages = Array.from({ length: count }, (_, index) => index + 1);
          const to = dropDestination(from, target, position, count);
          const [moved] = pages.splice(from - 1, 1);
          pages.splice(to - 1, 0, moved);
          const at = pages.indexOf(moved);
          const next = pages.indexOf(target);
          assert.equal(at, position === "before" ? next - 1 : next + 1, `count ${count} from ${from} onto ${target} ${position}`);
        }
      }
    }
  }
});

test("QF-9401 the menu offers only moves that change something; the position field takes a real page number", () => {
  assert.deepEqual(moveChoices(1, 5), { first: null, earlier: null, later: 2, last: 5 });
  assert.deepEqual(moveChoices(3, 5), { first: 1, earlier: 2, later: 4, last: 5 });
  assert.deepEqual(moveChoices(5, 5), { first: 1, earlier: 4, later: null, last: null });
  assert.deepEqual(moveChoices(1, 1), { first: null, earlier: null, later: null, last: null });
  assert.equal(parsePagePosition("3", 5), 3);
  assert.equal(parsePagePosition(" 03 ", 5), 3);
  for (const bad of ["", "0", "6", "-1", "2.5", "two", "1e1", "٣", "999999999"]) assert.equal(parsePagePosition(bad, 5), null, bad);
});

test("QF-9401 the rail scrolls under a dragged page near its edges and stays still in the middle", () => {
  assert.equal(edgeScrollDelta(300, 0, 600), 0);
  assert.ok(edgeScrollDelta(5, 0, 600) < 0);
  assert.ok(edgeScrollDelta(595, 0, 600) > 0);
  assert.ok(edgeScrollDelta(0, 0, 600) <= -22 + 0 && edgeScrollDelta(600, 0, 600) >= 22);
  assert.ok(Math.abs(edgeScrollDelta(40, 0, 600)) < Math.abs(edgeScrollDelta(5, 0, 600)), "faster the nearer the edge");
  assert.equal(edgeScrollDelta(10, 0, 80), 0, "a rail too short to have edges does not scroll");
});

const A4: PageSize = [595, 842];
const LETTER: PageSize = [612, 792];
const WIDE: PageSize = [900, 600];
const sizes = (): PageSize[] => [A4, LETTER, WIDE, [400, 400]];

test("QF-9402 a correct page edit passes the check; a broken one is named", () => {
  const before = sizes();
  const moved: PageSize[] = [before[2], before[0], before[1], before[3]];
  assert.equal(verifyPageStructure({ op: "movePage", page: 3, to: 1 }, before, moved), null);
  assert.match(verifyPageStructure({ op: "movePage", page: 3, to: 1 }, before, before) ?? "", /order/);
  assert.match(verifyPageStructure({ op: "movePage", page: 3, to: 1 }, before, before.slice(0, 3)) ?? "", /count/);
  assert.equal(verifyPageStructure({ op: "deletePage", page: 2 }, before, [before[0], before[2], before[3]]), null);
  assert.match(verifyPageStructure({ op: "deletePage", page: 2 }, before, [before[1], before[2], before[3]]) ?? "", /other than the deleted/);
  assert.match(verifyPageStructure({ op: "deletePage", page: 2 }, before, before) ?? "", /fewer/);
  const blank: PageSize = [612, 792];
  assert.equal(verifyPageStructure({ op: "insertBlankPage", after: 2, width: 612, height: 792 }, before, [before[0], before[1], blank, before[2], before[3]]), null);
  assert.match(verifyPageStructure({ op: "insertBlankPage", after: 2, width: 612, height: 792 }, before, [before[0], before[1], [10, 10], before[2], before[3]]) ?? "", /wrong size/);
  assert.equal(verifyPageStructure({ op: "insertBlankPage", after: 0, width: 612, height: 792 }, before, [blank, ...before]), null, "insert at the very start");
  assert.equal(verifyPageStructure({ op: "insertPages", after: 1, pdf: "", pages: [] }, before, [before[0], A4, A4, before[1], before[2], before[3]]), null);
  assert.match(verifyPageStructure({ op: "insertPages", after: 1, pdf: "", pages: [] }, before, [before[0], A4, before[2], before[3]]) ?? "", /missing|changed/);
  assert.equal(verifyPageStructure({ op: "rotatePage", page: 3, rotation: 90 }, before, [before[0], before[1], [600, 900], before[3]]), null, "the rotated page may swap its size");
  assert.match(verifyPageStructure({ op: "rotatePage", page: 3, rotation: 90 }, before, [before[0], [1, 2], [600, 900], before[3]]) ?? "", /other than the rotated/);
  assert.match(verifyPageStructure({ op: "rotatePage", page: 3, rotation: 90 }, before, [before[0], before[1], [Number.NaN, 900], before[3]]) ?? "", /size/);
  assert.equal(verifyPageStructure({ op: "restyleText", page: 1 } as never, before, before), null, "an edit that is not about pages keeps the page list");
  assert.match(verifyPageStructure({ op: "restyleText", page: 1 } as never, before, before.slice(1)) ?? "", /page count/);
});

test("QF-9402 produced PDF bytes need a header, a trailer and a real size", () => {
  const body = (extra: string) => new TextEncoder().encode(`%PDF-1.7\n${"x".repeat(100)}\n${extra}`);
  assert.equal(looksLikePdf(body("%%EOF\n")), true);
  assert.equal(looksLikePdf(body("no trailer")), false);
  assert.equal(looksLikePdf(new TextEncoder().encode("hello world".repeat(20))), false);
  assert.equal(looksLikePdf(new Uint8Array(10)), false);
});

test("QF-9402 edits run one at a time and in order; a save holds new ones and waits for the running one", async () => {
  const queue = createEditQueue();
  const log: string[] = [];
  const slow = (name: string, ms: number) => async () => {
    log.push(`start ${name}`);
    await new Promise((resolve) => setTimeout(resolve, ms));
    log.push(`end ${name}`);
    return name;
  };
  const results = await Promise.all([queue.run(slow("a", 20)), queue.run(slow("b", 1)), queue.run(slow("c", 1))]);
  assert.deepEqual(results, ["a", "b", "c"]);
  assert.deepEqual(log, ["start a", "end a", "start b", "end b", "start c", "end c"], "never two at once");

  log.length = 0;
  const running = queue.run(slow("running", 30));
  await new Promise((resolve) => setTimeout(resolve, 5));
  const release = queue.hold();
  const waiting = queue.run(slow("waiting", 1));
  await queue.quiet(); // the save waits for the edit that is running
  assert.deepEqual(log, ["start running", "end running"], "the running edit finished; the new one has not started");
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.ok(!log.includes("start waiting"), "held while the save reads the document");
  release();
  await Promise.all([running, waiting]);
  assert.deepEqual(log.slice(2), ["start waiting", "end waiting"]);
  release(); // releasing twice is harmless

  const failing = queue.run(async () => {
    throw new Error("engine refused");
  });
  await assert.rejects(failing, /engine refused/);
  assert.equal(await queue.run(async () => "still works"), "still works", "an error does not stop the queue");
});

test("QF-9400..9403 the editor wires them: wheel intent, page menu moves, frame batching, verified edits, a save hold", () => {
  const canvas = read(`${studio}/pdf-studio-canvas.tsx`);
  assert.ok(canvas.includes("wheelIntent(event, { hand: handOn(), space: spaceHeld.current }) === \"scroll\") return;"), "the scroll intent returns before preventDefault");
  assert.ok(!/const onWheel[\s\S]{0,300}Math\.exp\(-Math\.max/.test(canvas), "no inline zoom maths left in the wheel handler");
  assert.ok(canvas.includes("scrollFrame.push(") && canvas.includes("createFactorCoalescer"), "pan and zoom apply once per frame");
  const menu = read(`${studio}/pdf-studio-context-menu.tsx`);
  for (const label of ["Move to first", "Move earlier", "Move later", "Move to last", "Move to position…", "Duplicate page", "Move this page…"]) assert.ok(menu.includes(label), label);
  assert.ok(!menu.includes("target.thumbnail && pageStructure ? ("), "the move items are on the canvas menu too");
  const editor = read(`${studio}/pdf-studio-editor.tsx`);
  assert.ok(editor.includes("editQueue.run(() => applyUnqueued(requested))"), "edits run through the queue");
  assert.ok(editor.includes("checkAppliedEdit(engine, operation, sizesRef.current, next, history.current.operations)"), "a page edit is verified");
  assert.ok(read(`${studio}/pdf-studio-edit-guard.ts`).includes("await engine.goTo(next - 1, operations.slice(0, next - 1))"), "and rolled back when it came back wrong");
  const actions = read(`${studio}/use-pdf-studio-page-actions.ts`);
  assert.ok(actions.includes('{ kind: "movePage", page, pageCount: sizes.length, resolve }') && actions.includes('op: "insertPages", after: page'), "move to position and duplicate go through the engine's operations");
  assert.ok(editor.includes("looksLikePdf(await engine.bytes())"), "a save checks the produced PDF first");
  assert.ok(editor.includes("const releaseEdits = editQueue.hold();") && editor.includes("releaseEdits();"), "a save holds new edits and always lets them go");
  const rail = read(`${studio}/pdf-studio-rail.tsx`);
  assert.ok(rail.includes("dropDestination(from, target, drop.position, sizes.length)") && rail.includes("edgeScrollDelta("), "the rail uses the tested drop rule and scrolls at its edges");
  const overlay = read(`${studio}/pdf-studio-overlay.tsx`);
  assert.ok(overlay.includes("moveFrame.push(snapshotPointer(event))") && overlay.includes("moveFrame.flush();"), "pointer moves apply once per frame and the release reads the last one");
});
