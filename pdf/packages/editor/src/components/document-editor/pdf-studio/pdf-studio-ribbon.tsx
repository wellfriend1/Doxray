"use client";

import { StudioLink as Link, useStudioHost } from "@/components/document-editor/pdf-studio/host";
import * as React from "react";
import { preserveInlineEditFocus } from "./pdf-studio-inline-edit";
import {
  ArrowDown, ArrowLeft, ArrowUp, BadgeCheck,
  Check,
  ChevronDown,
  ChevronUp,
  Circle,
  Expand,
  FileDown,
  FilePlus2,
  FileText, Group,
  FileUp,
  History,
  ListTree,
  MessageSquareText,
  Minus,
  MoreHorizontal,
  MoveHorizontal,
  PanelLeft,
  PanelRight,
  PenLine,
  Redo2,
  Replace,
  RotateCcw,
  RotateCw,
  Save,
  Download,
  Share2,
  ScanText,
  Search,
  Square,
  Trash2,
  Undo2,
  UserRound, Users,
  ZoomIn,
  ZoomOut,
  type LucideIcon,
} from "lucide-react";

import { Button, buttonVariants } from "@/components/ui/button";
import { Dropdown, DropdownContent, DropdownItem, DropdownLabel, DropdownSeparator, DropdownTrigger } from "@/components/ui/dropdown";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { STUDIO_LAYOUT } from "@/components/document-editor/pdf-studio/pdf-studio-skeleton";
import { ALL_PAGES_COMMANDS, ALL_PAGES_WINDOWED, REDACT_REWRITE_NOTE, STUDIO_TOOLS, withoutPdfOnly, type AllPagesMode } from "@/components/document-editor/pdf-studio/pdf-studio-tools";
import type { EditorTool } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { structureCommands } from "@/components/document-editor/pdf-studio/pdf-studio-ribbon-structure";
import { cn } from "@/lib/utils";

export type RibbonTab = "home" | "edit" | "comment" | "organize" | "forms" | "protect" | "fill" | "convert";

export const RIBBON_TABS: { id: RibbonTab; label: string }[] = [
  { id: "home", label: "Home" },
  { id: "edit", label: "Edit" },
  { id: "comment", label: "Comment" },
  { id: "organize", label: "Organize" },
  { id: "forms", label: "Forms" },
  { id: "protect", label: "Protect" },
  { id: "fill", label: "Fill & Sign" },
  { id: "convert", label: "Convert" },
];

/** What the ribbon and command bar can do; the editor implements each. */
export type StudioCommands = {
  setTool: (tool: EditorTool) => void;
  setShape: (shape: "rectangle" | "ellipse" | "line") => void;
  undo: () => void;
  redo: () => void;
  save: () => void;
  /** QF-3465: the PDF as edited, from the engine. */
  download: () => void;
  /** QF-3465: a 24-hour share link (a guest is asked to sign in). */
  share: () => void;
  zoomIn: () => void;
  zoomOut: () => void;
  fitWidth: () => void;
  fitPage: () => void;
  actualSize: () => void;
  find: (replace: boolean) => void;
  rotatePage: (page: number, delta: 90 | -90) => void;
  movePage: (page: number, to: number) => void;
  insertBlank: (after: number) => void;
  insertPdf: (after: number) => void;
  extractPage: (page: number) => void;
  deletePage: (page: number) => void;
  makeEditable: () => void;
  readAllPages: (mode: AllPagesMode) => void; // QF-9223: every scanned page, read, made searchable or made editable
  newSignature: () => void; signDigitally: () => void; requestSignatures: () => void; // QF-9122: certificate signature, signing request
  openPanel: (panel: "properties" | "prefill" | "history") => void;
  openStructure: (tab: "fields" | "bookmarks" | "metadata" | "links") => void; // QF-9330: the document-structure editor (forms, bookmarks, properties, links)
  openRail: (tab: "pages" | "bookmarks" | "comments" | "layers" | "signatures") => void;
  toggleRail: () => void;
  toggleProperties: () => void;
  selectGroup?: () => void; // QF-9044: the PDF's own group around the selection (absent when nothing groupable is selected)
};

export type RibbonState = {
  tool: EditorTool;
  shape: "rectangle" | "ellipse" | "line";
  ready: boolean;
  busy: boolean;
  saving: boolean;
  canUndo: boolean;
  canRedo: boolean;
  unsaved: number; inlineEditFocused?: boolean;
  currentPage: number;
  pageCount: number;
  windowed: boolean;
  scanned: boolean; image?: boolean;
  railOpen: boolean;
  propertiesOpen: boolean;
  zoomLabel: string;
};

/** One ribbon command: a tool (pressed while active), an action or a link. */
export type RibbonCommand = {
  id: string;
  icon: LucideIcon;
  label: string;
  hint: string;
  shortcut?: string;
  onClick?: () => void;
  href?: string;
  pressed?: boolean;
  disabled?: boolean;
};

/**
 * A group of commands. `primary` groups are the active tab's own tools: large
 * labelled tiles. `secondary` groups (Find, View) follow on every tab in a
 * quieter tone and are the first to become icons, then to fold into More.
 */
type RibbonGroup = { id: string; label: string; tier: "primary" | "secondary"; commands: RibbonCommand[] };

/**
 * QF-3021: the ribbon's one geometry. Every command is a 56px tile in the
 * 64px tool row (icon over label, or icon only when compact), so tools of
 * every tab line up and none is a 21px sliver. The tool row spreads its
 * groups across the whole width (`justify-between`, a divider centred in each
 * gap) and folds what does not fit into More (`useRibbonFit`).
 */
export const RIBBON_GEOMETRY = {
  toolRow: "flex h-full w-full min-w-0 items-center justify-center gap-x-3 overflow-x-auto px-2 [scrollbar-width:none] sm:px-3",
  tile: "h-14 w-[5.75rem] min-w-[5.75rem] max-xl:min-w-[5.75rem] shrink-0 flex-col gap-1.5 rounded-[var(--wf-control-radius)] px-1.5 py-0 font-ui text-[12px] leading-none",
  /** Labelled, but tighter: the step before anything folds into More. */
  dense: "w-[4.75rem] min-w-[4.75rem] max-xl:min-w-[4.75rem] px-1",
  /** A tab tool with its explanation beside it, while a sparse tab has the room (Protect, Forms, Convert). */
  rich: "h-14 w-[14rem] shrink-0 flex-row items-center justify-start gap-3 rounded-[var(--wf-control-radius)] px-3 py-0 text-left font-ui",
  compact: "h-14 w-11 min-w-11 max-xl:min-w-11 shrink-0 rounded-[var(--wf-control-radius)] p-0",
  divider: "h-9 w-px shrink-0 bg-[var(--border-default)]",
} as const;

const PRESSED =
  "bg-[color-mix(in_srgb,var(--brand)_14%,transparent)] text-[var(--text-brand)] ring-1 ring-inset ring-[color-mix(in_srgb,var(--brand)_40%,transparent)] hover:bg-[color-mix(in_srgb,var(--brand)_18%,transparent)] hover:text-[var(--text-brand)]";

const shortcutText = (shortcut: string) => shortcut.replace("Control", "Ctrl");

function TileFace({ command, tier, compact }: { command: RibbonCommand; tier: RibbonGroup["tier"]; compact: boolean }) {
  const Icon = command.icon;
  return (
    <>
      <Icon className={tier === "primary" ? "size-5" : "size-[18px]"} strokeWidth={1.75} aria-hidden="true" />
      {compact ? <span className="sr-only">{command.label}</span> : <span className={cn("max-w-full truncate whitespace-nowrap text-[13px] leading-none", tier === "primary" ? "font-semibold" : "font-medium")}>{command.label}</span>}
    </>
  );
}

/** A command as a ribbon tile, with its explanation (and shortcut) in a tooltip. */
function RichFace({ command }: { command: RibbonCommand }) {
  const Icon = command.icon;
  return (
    <>
      <Icon className="size-6 shrink-0" strokeWidth={1.6} aria-hidden="true" />
      <span className="flex min-w-0 flex-col items-start gap-1 text-left">
        <span className="whitespace-nowrap text-[14px] font-semibold leading-none">{command.label}</span>
        <span className="line-clamp-2 whitespace-normal text-[12px] font-normal leading-[1.25] text-[var(--text-secondary)]">{command.hint}</span>
      </span>
    </>
  );
}

function RibbonTile({ command, tier, compact, dense, rich = false }: { command: RibbonCommand; tier: RibbonGroup["tier"]; compact: boolean; dense: boolean; rich?: boolean }) {
  const className = cn(
    buttonVariants({ variant: "ghost" }),
    rich ? RIBBON_GEOMETRY.rich : compact ? RIBBON_GEOMETRY.compact : cn(RIBBON_GEOMETRY.tile, dense && RIBBON_GEOMETRY.dense),
    tier === "primary" ? "font-semibold text-[var(--text-primary)]" : "font-medium text-[var(--text-secondary)]",
    command.pressed && PRESSED,
  );
  const face = rich ? <RichFace command={command} /> : <TileFace command={command} tier={tier} compact={compact} />;
  const control = command.href ? (
    <Link href={command.href} className={className} aria-label={compact ? command.label : undefined}>
      {face}
    </Link>
  ) : (
    <button
      type="button"
      className={className}
      aria-pressed={command.pressed}
      aria-keyshortcuts={command.shortcut}
      onClick={command.onClick}
      disabled={command.disabled}
    >
      {face}
    </button>
  );
  return (
    <Tooltip>
      <TooltipTrigger asChild>{control}</TooltipTrigger>
      <TooltipContent>
        {rich ? <span className="mr-1.5 font-semibold">{command.label}.</span> : null}
        {compact ? <span className="mr-1.5 font-semibold">{command.label}.</span> : null}
        {command.hint}
        {command.shortcut ? <span className="ml-2 opacity-70">{shortcutText(command.shortcut)}</span> : null}
      </TooltipContent>
    </Tooltip>
  );
}

/** The current zoom, read out between Zoom out and Zoom in. */
function ZoomReadout({ label, compact }: { label: string; compact: boolean }) {
  return (
    <span className={cn("flex h-14 shrink-0 flex-col items-center justify-center gap-1.5 px-1 font-ui leading-none tabular-nums", compact ? "min-w-11" : "min-w-[3.25rem]")}>
      <span className="text-[14px] font-semibold text-[var(--text-primary)]">{label}</span>
      {compact ? null : <span className="text-[13px] font-medium text-[var(--text-secondary)]">Zoom</span>}
    </span>
  );
}

/** A collapsed group's commands inside the More menu. */
function OverflowItems({ group }: { group: RibbonGroup }) {
  return (
    <>
      <DropdownLabel className="px-2.5 pb-1 pt-2 font-ui text-[12px] font-semibold text-[var(--text-tertiary)]">{group.label}</DropdownLabel>
      {group.commands.map((command) => {
        const Icon = command.icon;
        const body = (
          <>
            <Icon className="size-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
            <span className="min-w-0 flex-1">{command.label}</span>
            {command.pressed ? (
              <>
                <Check className="size-4 shrink-0 text-[var(--text-brand)]" aria-hidden="true" />
                <span className="sr-only">(selected)</span>
              </>
            ) : command.shortcut ? (
              <span className="shrink-0 text-[11px] text-[var(--text-tertiary)]">{shortcutText(command.shortcut)}</span>
            ) : null}
          </>
        );
        return command.href ? (
          <DropdownItem key={command.id} asChild className="py-1.5 text-[13px]">
            <Link href={command.href}>{body}</Link>
          </DropdownItem>
        ) : (
          <DropdownItem
            key={command.id}
            className={cn("py-1.5 text-[13px] data-[disabled]:pointer-events-none data-[disabled]:opacity-50", command.pressed && "text-[var(--text-brand)]")}
            disabled={command.disabled}
            onSelect={() => command.onClick?.()}
          >
            {body}
          </DropdownItem>
        );
      })}
    </>
  );
}

/** One way to lay the tool row out: which tiers are icons and which groups are in More. */
type RibbonFit = { rich?: boolean; compactSecondary: boolean; compactPrimary: boolean; dense: boolean; folded: string[] };

/**
 * The layouts to try, widest first: the tab's own tools with their
 * explanation beside them is not used (QF-8620: one tile size in every tab); everything labelled; Find and View as
 * icons; the labelled tiles tighter; View then Find folded into More; the tab's own groups folded from
 * the last; then the same again with the tab's tools as icons (a phone).
 * The persistent Select group folds last.
 */
export function ribbonFits(groups: RibbonGroup[]): RibbonFit[] {
  const primary = groups.filter((group) => group.tier === "primary").map((group) => group.id);
  const secondary = groups.filter((group) => group.tier === "secondary").map((group) => group.id).reverse();
  const labelled = (folded: string[], dense = true): RibbonFit => ({ compactSecondary: true, compactPrimary: false, dense, folded });
  const icons = (folded: string[]): RibbonFit => ({ compactSecondary: true, compactPrimary: true, dense: true, folded });
  const fits: RibbonFit[] = [
    { compactSecondary: false, compactPrimary: false, dense: false, folded: [] },
    labelled([], false),
    labelled([]),
  ];
  for (let index = 1; index <= secondary.length; index += 1) fits.push(labelled(secondary.slice(0, index)));
  const foldable = primary.slice(1).reverse();
  for (let index = 1; index < foldable.length; index += 1) fits.push(labelled([...secondary, ...foldable.slice(0, index)]));
  fits.push(icons(secondary));
  for (let index = 1; index <= foldable.length; index += 1) fits.push(icons([...secondary, ...foldable.slice(0, index)]));
  fits.push(icons([...secondary, ...primary.slice(1), primary[0]].filter(Boolean)));
  return fits;
}

/**
 * QF-3021: picks the widest layout of `ribbonFits` that fits the tool row.
 * Before paint it steps to the next layout while the row overflows; a
 * change of width (or of tab) starts again from the widest.
 */
export function useRibbonFit(ref: React.RefObject<HTMLElement | null>, count: number, resetKey: string) {
  const [width, setWidth] = React.useState(0);
  const key = `${resetKey}|${width}`;
  const [fit, setFit] = React.useState({ key, index: 0 });
  const index = fit.key === key ? Math.min(fit.index, count - 1) : 0;
  React.useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    setWidth(element.clientWidth);
    const observer = new ResizeObserver(([entry]) => setWidth(Math.round(entry.contentRect.width)));
    observer.observe(element);
    return () => observer.disconnect();
  }, [ref]);
  React.useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    if (element.scrollWidth > element.clientWidth + 1 && index < count - 1) setFit({ key, index: index + 1 });
  }, [ref, index, key, count]);
  return index;
}

/** Arrow keys, Home and End move between a toolbar's commands (Tab still visits each). */
function onToolbarKey(event: React.KeyboardEvent<HTMLElement>) {
  if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
  const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>("button:not([disabled]), a[href]"));
  const at = items.indexOf(document.activeElement as HTMLElement);
  if (at < 0 || !items.length) return;
  event.preventDefault();
  const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : (at + (event.key === "ArrowRight" ? 1 : -1) + items.length) % items.length;
  items[next].focus();
}

/** The active tab's tool row: its groups spread over the width, with More for what does not fit. */
function RibbonToolRow({ tab, label, groups, zoomLabel }: { tab: RibbonTab; label: string; groups: RibbonGroup[]; zoomLabel: string }) {
  const ref = React.useRef<HTMLDivElement>(null);
  const fits = React.useMemo(() => ribbonFits(groups), [groups]);
  const fit = fits[useRibbonFit(ref, fits.length, tab)];
  const shown = groups.filter((group) => !fit.folded.includes(group.id));
  const folded = groups.filter((group) => fit.folded.includes(group.id));
  const items: React.ReactNode[] = [];
  shown.forEach((group, index) => {
    const compact = group.tier === "primary" ? fit.compactPrimary : fit.compactSecondary;
    if (index > 0) items.push(<span key={`${group.id}-divider`} aria-hidden="true" className={RIBBON_GEOMETRY.divider} />);
    items.push(
      <div key={group.id} role="group" aria-label={group.label} className={cn("flex shrink-0 items-center", fit.dense ? "gap-0.5" : "gap-1")} data-ribbon-group={group.id}>
        {group.commands.map((command) => (
          <React.Fragment key={command.id}>
            <RibbonTile command={command} tier={group.tier} compact={compact} dense={fit.dense} rich={Boolean(fit.rich) && group.tier === "primary" && group.id !== "select"} />
            {command.id === "zoomOut" ? <ZoomReadout label={zoomLabel} compact={compact} /> : null}
          </React.Fragment>
        ))}
      </div>,
    );
  });
  if (folded.length) {
    if (shown.length) items.push(<span key="more-divider" aria-hidden="true" className={RIBBON_GEOMETRY.divider} />);
    items.push(
      <Dropdown key="more">
        <Tooltip>
          <TooltipTrigger asChild>
            <DropdownTrigger asChild>
              <Button type="button" variant="ghost" className={cn(fit.compactPrimary ? RIBBON_GEOMETRY.compact : cn(RIBBON_GEOMETRY.tile, fit.dense && RIBBON_GEOMETRY.dense), "font-semibold text-[var(--text-primary)]")} aria-label={`More ${label.toLowerCase()}: ${folded.map((group) => group.label).join(", ")}`}>
                <MoreHorizontal className="size-5" strokeWidth={1.75} aria-hidden="true" />
                <span className={fit.compactPrimary ? "sr-only" : "whitespace-nowrap text-[13px] font-semibold leading-none"}>More</span>
              </Button>
            </DropdownTrigger>
          </TooltipTrigger>
          <TooltipContent>{folded.map((group) => group.label).join(", ")}</TooltipContent>
        </Tooltip>
        <DropdownContent align="end" className="max-h-[min(70vh,32rem)] min-w-[220px] overflow-y-auto p-1">
          {folded.map((group, index) => (
            <React.Fragment key={group.id}>
              {index > 0 ? <DropdownSeparator /> : null}
              <OverflowItems group={group} />
            </React.Fragment>
          ))}
        </DropdownContent>
      </Dropdown>,
    );
  }
  return (
    <div ref={ref} role="toolbar" aria-label={label} aria-orientation="horizontal" data-ribbon-fit={fits.indexOf(fit)} onKeyDown={onToolbarKey} className={RIBBON_GEOMETRY.toolRow}>
      {items}
    </div>
  );
}

/** An icon command of the command bar. */
function BarButton({ label, tip, icon: Icon, onClick, disabled, pressed, shortcut, className, expanded }: { label: string; tip: string; icon: LucideIcon; onClick: () => void; disabled?: boolean; pressed?: boolean; shortcut?: string; className?: string; expanded?: boolean }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button type="button" variant="ghost" size="icon" className={cn("shrink-0", pressed && "bg-[var(--bg-hover)] text-[var(--text-brand)]", className)} aria-label={label} aria-pressed={pressed} aria-expanded={expanded} aria-keyshortcuts={shortcut} onClick={onClick} disabled={disabled}>
          <Icon className="size-[18px]" strokeWidth={1.75} />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{tip}</TooltipContent>
    </Tooltip>
  );
}

/**
 * The command bar (document, ribbon tabs, history, panels and Save) and the
 * tool row of the active tab. Tools show their active state; commands that
 * act on a page act on the current page, which their tooltips name.
 */
export function PdfStudioRibbon({
  guest = false,
  backHref,
  documentId,
  title,
  versionNumber,
  tab,
  onTab,
  collapsed,
  onCollapsedChange,
  state,
  commands,
}: {
  /** A guest's PDF from this browser (QF-3465): no document links, Save and Share ask to sign in. */
  guest?: boolean;
  backHref?: string;
  documentId: string;
  title: string;
  versionNumber: number;
  tab: RibbonTab;
  onTab: (tab: RibbonTab) => void;
  collapsed: boolean;
  onCollapsedChange: (collapsed: boolean) => void;
  state: RibbonState;
  commands: StudioCommands;
}) {
  const { tool, ready, busy, currentPage, pageCount } = state;
  const off = !ready || busy;
  const page = `page ${currentPage}`;
  const { paths } = useStudioHost();
  const back = guest ? backHref ?? "/tools/document-editor" : paths.document(documentId);
  const redactHint = state.windowed ? `${STUDIO_TOOLS.redact.hint} ${REDACT_REWRITE_NOTE}` : STUDIO_TOOLS.redact.hint;

  const groups = React.useMemo(() => {
    const toolCommand = (id: EditorTool, overrides?: { hint?: string; label?: string }): RibbonCommand => {
      const definition = STUDIO_TOOLS[id];
      return { id, icon: definition.icon, label: overrides?.label ?? definition.label, hint: overrides?.hint ?? definition.hint, pressed: tool === id, disabled: !ready, onClick: () => commands.setTool(id) };
    };
    const shapeCommand = (shape: RibbonState["shape"], icon: LucideIcon, label: string, hint: string): RibbonCommand => ({
      id: `shape-${shape}`,
      icon,
      label,
      hint,
      pressed: tool === "shape" && state.shape === shape,
      disabled: !ready,
      onClick: () => {
        commands.setShape(shape);
        commands.setTool("shape");
      },
    });
    const group = (id: string, label: string, list: RibbonCommand[]): RibbonGroup => ({ id, label, tier: "primary", commands: list });
    const structure = structureCommands(guest, ready, commands);
    // Persistent on every tab: the two editing modes first, Find and View last.
    const select = group("select", "Select and edit", [toolCommand("editText"), toolCommand("editObject"), toolCommand("hand")]);
    const find: RibbonGroup = {
      id: "find",
      label: "Find",
      tier: "secondary",
      commands: [
        { id: "find", icon: Search, label: "Find", hint: "Find text in the document", shortcut: "Control+F", disabled: !ready, onClick: () => commands.find(false) },
        { id: "replace", icon: Replace, label: "Replace", hint: "Find and replace text", shortcut: "Control+H", disabled: !ready, onClick: () => commands.find(true) },
      ],
    };
    const view: RibbonGroup = {
      id: "view",
      label: "View",
      tier: "secondary",
      commands: [
        { id: "zoomOut", icon: ZoomOut, label: "Zoom out", hint: "Zoom out", shortcut: "Control+-", disabled: !ready, onClick: commands.zoomOut },
        { id: "zoomIn", icon: ZoomIn, label: "Zoom in", hint: "Zoom in", shortcut: "Control+=", disabled: !ready, onClick: commands.zoomIn },
        { id: "fitWidth", icon: MoveHorizontal, label: "Fit width", hint: "Fit the page width to the window", shortcut: "Control+2", disabled: !ready, onClick: commands.fitWidth },
        { id: "fitPage", icon: Expand, label: "Fit page", hint: "Show the whole page", shortcut: "Control+0", disabled: !ready, onClick: commands.fitPage },
        { id: "actualSize", icon: Square, label: "Actual size", hint: "Show the page at 100%", shortcut: "Control+1", disabled: !ready, onClick: commands.actualSize },
      ],
    };
    const rotateRight: RibbonCommand = { id: "rotateRight", icon: RotateCw, label: "Rotate right", hint: `Rotate ${page} a quarter turn clockwise.`, disabled: off, onClick: () => commands.rotatePage(currentPage, 90) };
    const blankPage: RibbonCommand = { id: "blankPage", icon: FilePlus2, label: "Blank page", hint: `Insert a blank page after ${page}, the same size.`, disabled: off, onClick: () => commands.insertBlank(currentPage) };
    const extractPage: RibbonCommand = { id: "extractPage", icon: FileDown, label: "Extract page", hint: `Download ${page} as its own PDF.`, disabled: off, onClick: () => commands.extractPage(currentPage) };

    const tabs: Record<RibbonTab, RibbonGroup[]> = {
      home: [
        group("add", "Add", [toolCommand("addText"), toolCommand("image"), toolCommand("link")]),
        group("comment", "Comment", [toolCommand("highlight"), toolCommand("note")]),
        group("pages", "Pages", [{ ...rotateRight, label: "Rotate" }, blankPage]),
      ],
      edit: [
        group("insert", "Insert", [toolCommand("addText"), toolCommand("image"), toolCommand("link")]),
        group("draw", "Draw shapes", [
          shapeCommand("rectangle", Square, "Rectangle", "Drag on the page to draw a rectangle."),
          shapeCommand("ellipse", Circle, "Ellipse", "Drag on the page to draw an ellipse."),
          shapeCommand("line", Minus, "Line", "Drag on the page to draw a straight line."),
        ]),
        group("cover", "Cover", [toolCommand("whiteout")]), group("arrange", "Select", [{ id: "selectGroup", icon: Group, label: "Select group", hint: "Select the group the selected object is part of (Edit Object). Shift+click or drag a box to select several.", disabled: !ready || !commands.selectGroup, onClick: commands.selectGroup }]),
      ],
      comment: [
        group("markup", "Text markup", [toolCommand("highlight"), toolCommand("underline"), toolCommand("strikeout"), toolCommand("eraser")]),
        group("annotate", "Annotate", [toolCommand("note"), toolCommand("ink"), toolCommand("stamp")]),
        group("review", "Review", [{ id: "comments", icon: MessageSquareText, label: "Comments", hint: "List the document's comments", disabled: !ready, onClick: () => commands.openRail("comments") }]),
      ],
      organize: [
        group("page", `Page ${currentPage}`, [
          { id: "rotateLeft", icon: RotateCcw, label: "Rotate left", hint: `Rotate ${page} a quarter turn anticlockwise.`, disabled: off, onClick: () => commands.rotatePage(currentPage, -90) },
          rotateRight,
          { id: "moveUp", icon: ArrowUp, label: "Move up", hint: `Move ${page} one place earlier.`, disabled: off || currentPage <= 1, onClick: () => commands.movePage(currentPage, currentPage - 1) },
          { id: "moveDown", icon: ArrowDown, label: "Move down", hint: `Move ${page} one place later.`, disabled: off || currentPage >= pageCount, onClick: () => commands.movePage(currentPage, currentPage + 1) },
        ]),
        group("insert", "Insert", [blankPage, { id: "insertPdf", icon: FileUp, label: "Insert PDF", hint: `Insert every page of another PDF after ${page}.`, disabled: off, onClick: () => commands.insertPdf(currentPage) }]),
        group("pages", "Pages", [{ ...extractPage, label: "Extract" }, { id: "deletePage", icon: Trash2, label: "Delete", hint: `Delete ${page}.`, disabled: off || pageCount <= 1, onClick: () => commands.deletePage(currentPage) }]),
      ],
      forms: [
        group("fill", "Fill", [toolCommand("form")]),
        group("fields", "Fields", [structure.fields]),
        group("structure", "Document", structure.document),
      ],
      protect: [group("redaction", "Redaction", [toolCommand("redact", { hint: redactHint })]), group("cover", "Cover", [toolCommand("whiteout")])],
      fill: [
        group("fill", "Fill", [toolCommand("form"), toolCommand("addText")]),
        group("sign", "Sign", [toolCommand("sign"), { id: "newSignature", icon: PenLine, label: "New signature", hint: "Draw or type a signature and save it to your account", disabled: !ready, onClick: commands.newSignature }]), group("certify", "Certificate", [{ ...toolCommand("signDigital"), onClick: commands.signDigitally }, { id: "requestSignatures", icon: Users, label: "Request", hint: guest ? "Send this PDF to others to sign. Sign in to use it." : "Send this PDF to others to sign, from its saved version", disabled: !ready, onClick: commands.requestSignatures }, { id: "signaturePanel", icon: BadgeCheck, label: "Signatures", hint: "List and validate the PDF's digital signatures", disabled: !ready, onClick: () => commands.openRail("signatures") }]),
        group("prefill", "Prefill", [{ id: "prefill", icon: UserRound, label: "Your details", hint: "Insert your name, address, organisation or today's date", disabled: !ready, onClick: () => commands.openPanel("prefill") }]),
      ],
      convert: [
        group("recognise", "Recognise text", [
          {
            id: "makeEditable",
            icon: ScanText,
            label: "Make editable",
            hint: state.scanned ? `Read scanned ${page} with Wellfriend OCR and turn it into text.` : `${page[0].toUpperCase()}${page.slice(1)} already has text; OCR is for scanned pages.`,
            disabled: off || !state.scanned,
            onClick: commands.makeEditable,
          },
        ]),
        group("allPages", "All pages", ALL_PAGES_COMMANDS.map(({ mode, ...entry }) => ({ ...entry, hint: state.windowed ? ALL_PAGES_WINDOWED : entry.hint, disabled: off || state.windowed, onClick: () => commands.readAllPages(mode) }))),
        group("export", "Export", [extractPage]),
      ],
    };
    return Object.fromEntries(RIBBON_TABS.map((entry) => [entry.id, withoutPdfOnly([select, ...tabs[entry.id], find, view], state.image)])) as Record<RibbonTab, RibbonGroup[]>;
  }, [commands, currentPage, guest, off, page, pageCount, ready, redactHint, state.scanned, state.image, state.shape, tool]);

  return (
    <div className="shrink-0 border-b border-[var(--border-default)] bg-[var(--bg-elevated)]">
      <Tabs
        value={tab}
        onValueChange={(value) => {
          onTab(value as RibbonTab);
          onCollapsedChange(false);
        }}
      >
        {/* QF-3021: one row from lg: the document on the left, the tabs centred, the actions on the right; below lg the tabs take their own full-width row (QF-2816). */}
        <div className={cn("flex flex-wrap items-center gap-x-1 border-b border-[var(--border-subtle)] pl-1.5 pr-2 lg:flex-nowrap", STUDIO_LAYOUT.commandBar)}>
          <div className="flex min-w-0 flex-1 basis-0 items-center gap-1.5">
            <Tooltip>
              <TooltipTrigger asChild>
                <Link href={back} aria-label={guest ? "Back to the Document editor page" : "Back to document"} className={cn(buttonVariants({ variant: "ghost", size: "icon" }), "shrink-0")}>
                  <ArrowLeft className="size-[18px]" strokeWidth={1.75} />
                </Link>
              </TooltipTrigger>
              <TooltipContent>{guest ? "Back to the Document editor page" : "Back to document"}</TooltipContent>
            </Tooltip>
            <FileText className="hidden size-[18px] shrink-0 text-[var(--text-brand)] xl:block" strokeWidth={1.75} aria-hidden="true" />
            <div className="flex min-w-0 items-center gap-2">
              <h1 className="truncate font-ui text-[14px] font-semibold text-[var(--text-primary)]" title={title}>{title}</h1>
              {guest ? <span className="shrink-0 rounded-md border border-[var(--border-default)] px-1.5 max-[359.98px]:hidden py-0.5 font-ui text-[11px] font-semibold leading-none text-[var(--text-secondary)]">In this browser</span> : <span className="shrink-0 rounded-md border border-[var(--border-default)] px-1.5 max-[359.98px]:hidden py-0.5 font-ui text-[11px] font-semibold leading-none tabular-nums text-[var(--text-secondary)]">v{versionNumber}</span>}
            </div>
          </div>
          <TabsList aria-label="Ribbon" className="order-last h-11 w-full min-w-0 justify-start gap-0 overflow-x-auto border-t border-[var(--border-subtle)] [scrollbar-width:none] md:justify-center lg:order-none lg:h-full lg:w-auto lg:shrink-0 lg:border-t-0">
            {RIBBON_TABS.map((entry) => (
              <TabsTrigger
                key={entry.id}
                value={entry.id}
                variant="underline"
                className="2xl:px-5 2xl:text-[14px]"
                onClick={() => {
                  if (collapsed && entry.id === tab) onCollapsedChange(false);
                }}
                onDoubleClick={() => onCollapsedChange(!collapsed)}
              >
                {entry.label}
              </TabsTrigger>
            ))}
          </TabsList>
          <div className="flex shrink-0 items-center justify-end gap-0.5 lg:flex-1 lg:basis-0">
            <BarButton label="Undo" tip="Undo (Ctrl+Z)" icon={Undo2} shortcut="Control+Z" onClick={commands.undo} disabled={!state.canUndo || busy} />
            <BarButton label="Redo" tip="Redo (Ctrl+Y)" icon={Redo2} shortcut="Control+Y" onClick={commands.redo} disabled={!state.canRedo || busy} />
            {/* QF-3021: below a desktop window Find and the panel toggles move into More, so the title keeps its room. */}
            <span className="mx-1 hidden h-5 w-px bg-[var(--border-default)] xl:block" aria-hidden="true" />
            <BarButton label="Find" tip="Find (Ctrl+F)" icon={Search} shortcut="Control+F" className="hidden xl:inline-flex" onClick={() => commands.find(false)} disabled={!ready} />
            <BarButton label="Side panel" tip={`${state.railOpen ? "Hide" : "Show"} the pages panel`} icon={PanelLeft} className="hidden xl:inline-flex" pressed={state.railOpen} onClick={commands.toggleRail} />
            <BarButton label="Properties panel" tip={`${state.propertiesOpen ? "Hide" : "Show"} the properties panel`} icon={PanelRight} className="hidden xl:inline-flex" pressed={state.propertiesOpen} onClick={commands.toggleProperties} />
            <BarButton
              label={collapsed ? "Show the ribbon" : "Collapse the ribbon"}
              tip={collapsed ? "Show the ribbon" : "Collapse the ribbon (double-click a tab to show it again)"}
              icon={collapsed ? ChevronDown : ChevronUp}
              expanded={!collapsed}
              className="hidden sm:inline-flex"
              onClick={() => onCollapsedChange(!collapsed)}
            />
            <Dropdown>
              <Tooltip>
                <TooltipTrigger asChild>
                  <DropdownTrigger asChild>
                    <Button type="button" variant="ghost" size="icon" className="shrink-0" aria-label="More document actions">
                      <MoreHorizontal className="size-[18px]" strokeWidth={1.75} />
                    </Button>
                  </DropdownTrigger>
                </TooltipTrigger>
                <TooltipContent>More</TooltipContent>
              </Tooltip>
              <DropdownContent align="end">
                <div className="xl:hidden">
                  <DropdownItem disabled={!ready} onSelect={() => commands.find(false)} className="data-[disabled]:opacity-50">
                    <Search className="size-4" /> Find <span className="ml-auto text-[11px] text-[var(--text-tertiary)]">Ctrl+F</span>
                  </DropdownItem>
                  <DropdownItem onSelect={commands.toggleRail}>
                    <PanelLeft className="size-4" /> {state.railOpen ? "Hide" : "Show"} the pages panel
                  </DropdownItem>
                  <DropdownItem onSelect={commands.toggleProperties}>
                    <PanelRight className="size-4" /> {state.propertiesOpen ? "Hide" : "Show"} the properties panel
                  </DropdownItem>
                  <DropdownItem className="sm:hidden" onSelect={() => onCollapsedChange(!collapsed)}>
                    {collapsed ? <ChevronDown className="size-4" /> : <ChevronUp className="size-4" />} {collapsed ? "Show" : "Collapse"} the ribbon
                  </DropdownItem>
                  <DropdownSeparator />
                </div>
                <DropdownItem disabled={!ready} onSelect={commands.download} className="data-[disabled]:opacity-50">
                  <Download className="size-4" /> {state.image ? "Download the edited image" : "Download the edited PDF"}
                </DropdownItem>
                <DropdownItem disabled={!ready} onSelect={commands.share} className="data-[disabled]:opacity-50">
                  <Share2 className="size-4" /> Share for 24 hours
                </DropdownItem>
                <DropdownSeparator />
                {guest ? null : (
                  <DropdownItem asChild>
                    <Link href={`${paths.document(documentId)}/versions`}>
                      <History className="size-4" /> Versions
                    </Link>
                  </DropdownItem>
                )}
                <DropdownItem onSelect={() => commands.openPanel("history")}>
                  <ListTree className="size-4" /> Edit history
                </DropdownItem>
                <DropdownSeparator />
                {guest ? null : (
                  <DropdownItem disabled={!ready} onSelect={() => commands.openStructure("fields")} className="data-[disabled]:opacity-50">
                    <FileUp className="size-4" /> Document structure (forms, bookmarks, properties)
                  </DropdownItem>
                )}
                <DropdownItem asChild>
                  <Link href={back}>
                    <ArrowLeft className="size-4" /> {guest ? "Back to the Document editor page" : "Back to document"}
                  </Link>
                </DropdownItem>
              </DropdownContent>
            </Dropdown>
            <Button type="button" size="sm" variant="secondary" className="ml-1 shrink-0 gap-1.5 px-2.5 max-sm:w-9 max-sm:px-0" onMouseDown={preserveInlineEditFocus} onClick={commands.download} disabled={!ready || busy} aria-label={state.image ? "Download the edited image" : "Download the edited PDF"} data-ui="pdf-studio-download">
              <Download className="size-4" />
              <span className="max-sm:hidden">Download</span>
            </Button>
            <Button type="button" size="sm" variant="secondary" className={cn("ml-1 shrink-0 gap-1.5 px-2.5 max-sm:w-9 max-sm:px-0", guest && state.image && "hidden")} onClick={commands.share} disabled={!ready || busy || state.saving} aria-label={guest ? "Share: sign in to make a 24-hour link" : "Share for 24 hours"} data-ui="pdf-studio-share-open">
              <Share2 className="size-4" />
              <span className="max-sm:hidden">Share</span>
            </Button>
            {guest ? null : (
              <Button type="button" size="sm" className="ml-1.5 shrink-0 gap-1.5 px-3.5" aria-keyshortcuts="Control+S" onMouseDown={preserveInlineEditFocus} onClick={commands.save} disabled={state.saving || busy || (state.unsaved === 0 && !state.inlineEditFocused)}>
                <Save className="size-4" />
                {state.saving ? "Saving…" : "Save"}
                {state.unsaved && !state.saving ? <span className="rounded-full bg-[color-mix(in_srgb,var(--button-primary-fg)_22%,transparent)] px-1.5 text-[11px] tabular-nums">{state.unsaved}</span> : null}
              </Button>
            )}
          </div>
        </div>
        {collapsed
          ? null
          : RIBBON_TABS.map((entry) => (
              <TabsContent key={entry.id} value={entry.id} className={cn("outline-none", STUDIO_LAYOUT.ribbon)}>
                <RibbonToolRow tab={entry.id} label={`${entry.label} tools`} groups={groups[entry.id]} zoomLabel={state.zoomLabel} />
              </TabsContent>
            ))}
      </Tabs>
    </div>
  );
}
