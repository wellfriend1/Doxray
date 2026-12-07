"use client";

import * as React from "react";
import { createPortal } from "react-dom";

import { controlGeometry } from "@/components/ui/control-geometry";
import { floatingTriggerVisible, floatingViewport, placeFloating, useFloatingScrollLock } from "@/components/ui/floating-layer";
import { cn } from "@/lib/utils";

type PickerMode = "date" | "time" | "datetime";
type ConstraintValue = string | number | Date | null | undefined;
type PickerValue = string | number | readonly string[] | null | undefined;
type DisabledDateMatcher =
  | string
  | Date
  | Array<string | Date>
  | ((date: Date) => boolean)
  | null
  | undefined;

const MONTH_NAMES = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
];
const DOW_LABELS = ["S", "M", "T", "W", "T", "F", "S"];
const SUMMARY_DOW_LABELS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const PICKER_OPEN_EVENT = "wellfriend-date-time-picker:open";
/** The shared control geometry; the right padding keeps text clear of the calendar button. */
const DEFAULT_INPUT_CLASS = cn(
  controlGeometry("default"),
  "w-full bg-[var(--bg-elevated)] pl-3 pr-11 font-ui text-field text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)] focus:border-[var(--border-brand)] focus:outline-none focus:ring-2 focus:ring-[var(--border-brand)]/25",
);

type DayCell = {
  key: string;
  date: Date;
  label: number;
  outside: boolean;
};

type WellfriendDateTimePickerProps = Omit<
  React.InputHTMLAttributes<HTMLInputElement>,
  "type" | "defaultValue" | "value" | "onChange" | "min" | "max"
> & {
  mode?: PickerMode;
  value?: PickerValue;
  defaultValue?: PickerValue;
  inputClassName?: string;
  /** Scoped workspace typography/theme for the portaled calendar; default remains unchanged. */
  portalClassName?: string;
  min?: string | number;
  max?: string | number;
  minDate?: ConstraintValue;
  maxDate?: ConstraintValue;
  disabledDates?: DisabledDateMatcher;
  format24h?: boolean;
  minuteStep?: number;
  defaultTimeFormat?: "12" | "24";
  onChange?: (isoValue: string) => void;
  onValueChange?: (isoValue: string) => void;
  onPickerValueChange?: (isoValue: string) => void;
};

function pad(value: number) {
  return String(value).padStart(2, "0");
}

function localDate(year: number, month: number, day: number) {
  return new Date(year, month, day, 12, 0, 0, 0);
}

function startOfLocalDay(date: Date) {
  return localDate(date.getFullYear(), date.getMonth(), date.getDate());
}

function dateKey(date: Date) {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function sameDay(a: Date, b: Date) {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
}

function dateOrdinal(date: Date) {
  return Number(`${date.getFullYear()}${pad(date.getMonth() + 1)}${pad(date.getDate())}`);
}

function isValidDate(date: Date | null | undefined): date is Date {
  return Boolean(date && Number.isFinite(date.getTime()));
}

function rawValueToString(value: PickerValue) {
  if (value == null) return "";
  return Array.isArray(value) ? String(value[0] ?? "") : String(value);
}

function parseDatePart(value: ConstraintValue) {
  if (value instanceof Date) return isValidDate(value) ? startOfLocalDay(value) : null;
  if (typeof value === "number") {
    const parsed = new Date(value);
    return isValidDate(parsed) ? startOfLocalDay(parsed) : null;
  }
  if (typeof value !== "string" || !value.trim()) return null;
  const match = value.match(/^(\d{4})-(\d{2})-(\d{2})/);
  if (!match) return null;
  const parsed = localDate(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  return isValidDate(parsed) && dateKey(parsed) === `${match[1]}-${match[2]}-${match[3]}` ? parsed : null;
}

function parseTimePart(value: ConstraintValue) {
  if (value instanceof Date && isValidDate(value)) {
    return { hour24: value.getHours(), minute: value.getMinutes() };
  }
  if (typeof value === "number") {
    const parsed = new Date(value);
    return isValidDate(parsed) ? { hour24: parsed.getHours(), minute: parsed.getMinutes() } : null;
  }
  if (typeof value !== "string") return null;
  const match = value.match(/(?:T|\s|^)(\d{1,2}):(\d{2})/);
  if (!match) return null;
  const hour24 = Number(match[1]);
  const minute = Number(match[2]);
  if (!Number.isFinite(hour24) || !Number.isFinite(minute)) return null;
  if (hour24 < 0 || hour24 > 23 || minute < 0 || minute > 59) return null;
  return { hour24, minute };
}

function to12(hour24: number) {
  const hour = hour24 % 12;
  return hour === 0 ? 12 : hour;
}

function normalizeMinuteStep(value: number | undefined) {
  if (typeof value !== "number" || !Number.isFinite(value)) return 1;
  return clampNumber(Math.floor(value), 1, 60);
}

function resolveTimeFormat(format24h: boolean | undefined, defaultTimeFormat: "12" | "24" | undefined) {
  if (format24h !== undefined) return format24h ? "24" : "12";
  return defaultTimeFormat ?? "12";
}

function displayHour(hour24: number, timeFormat: "12" | "24") {
  return timeFormat === "24" ? pad(hour24) : pad(to12(hour24));
}

function snapMinute(minute: number, minuteStep: number) {
  if (minuteStep <= 1) return clampNumber(minute, 0, 59);
  return Math.floor(clampNumber(minute, 0, 59) / minuteStep) * minuteStep;
}

function clampNumber(value: number, min: number, max: number) {
  return Math.max(min, Math.min(max, value));
}

function clamp2(value: string) {
  return value.replace(/[^0-9]/g, "").slice(0, 2);
}

function addMonths(date: Date, months: number) {
  return localDate(date.getFullYear(), date.getMonth() + months, 1);
}

function daysInMonth(year: number, month: number) {
  return new Date(year, month + 1, 0).getDate();
}

function buildCalendarCells(view: Date) {
  const y = view.getFullYear();
  const m = view.getMonth();
  const firstDow = new Date(y, m, 1).getDay();
  const currentDays = daysInMonth(y, m);
  const previousDays = new Date(y, m, 0).getDate();
  const cells: DayCell[] = [];

  for (let i = firstDow - 1; i >= 0; i -= 1) {
    const label = previousDays - i;
    cells.push({
      key: `prev-${label}`,
      date: localDate(y, m - 1, label),
      label,
      outside: true,
    });
  }

  for (let day = 1; day <= currentDays; day += 1) {
    cells.push({
      key: `day-${day}`,
      date: localDate(y, m, day),
      label: day,
      outside: false,
    });
  }

  const trailing = (7 - (cells.length % 7)) % 7;
  for (let day = 1; day <= trailing; day += 1) {
    cells.push({
      key: `next-${day}`,
      date: localDate(y, m + 1, day),
      label: day,
      outside: true,
    });
  }

  return cells;
}

function buildDisabledDateSet(disabledDates: DisabledDateMatcher) {
  if (!disabledDates || typeof disabledDates === "function") return null;
  const items = Array.isArray(disabledDates) ? disabledDates : [disabledDates];
  return new Set(items.map((item) => parseDatePart(item)).filter(isValidDate).map(dateKey));
}

/** The nearest ancestor that scrolls vertically, else the document (r53, QF-4025). */
function scrollParentOf(element: HTMLElement): { scrollBy: (options: ScrollToOptions) => void } {
  for (let node = element.parentElement; node; node = node.parentElement) {
    const overflow = getComputedStyle(node).overflowY;
    if ((overflow === "auto" || overflow === "scroll") && node.scrollHeight > node.clientHeight) return node;
  }
  return window;
}

/** Below this viewport width the picker opens as a bottom sheet (r53, QF-4025). */
const SHEET_BELOW = 640;

function outputValue(mode: PickerMode, date: Date, hour24: number, minute: number) {
  const datePart = dateKey(date);
  const timePart = `${pad(hour24)}:${pad(minute)}`;
  if (mode === "date") return datePart;
  if (mode === "time") return timePart;
  return `${datePart}T${timePart}`;
}

function summaryValue(date: Date, hour24: number, minute: number) {
  const ampm = hour24 >= 12 ? "PM" : "AM";
  return `${SUMMARY_DOW_LABELS[date.getDay()]}, ${MONTH_NAMES[date.getMonth()].slice(0, 3)} ${date.getDate()} · ${to12(hour24)}:${pad(minute)} ${ampm}`;
}

function ChevronIcon({ direction }: { direction: "left" | "right" | "up" | "down" }) {
  const rotation = direction === "right" ? 180 : direction === "up" ? 90 : direction === "down" ? -90 : 0;
  return (
    <svg width="13" height="13" viewBox="0 0 16 16" aria-hidden="true" focusable="false" style={{ transform: `rotate(${rotation}deg)` }}>
      <path d="M10.4 3.2 5.6 8l4.8 4.8" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function CalendarGlyph() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
      <path d="M4.25 1.75v2M11.75 1.75v2M2.75 6.25h10.5M3.5 3.5h9A1.5 1.5 0 0 1 14 5v7.5A1.5 1.5 0 0 1 12.5 14h-9A1.5 1.5 0 0 1 2 12.5V5a1.5 1.5 0 0 1 1.5-1.5Z" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function WellfriendDateTimePicker({
  mode = "datetime",
  value,
  defaultValue,
  inputClassName,
  portalClassName,
  className,
  min,
  max,
  minDate,
  maxDate,
  disabledDates,
  format24h,
  minuteStep,
  defaultTimeFormat,
  onChange,
  onValueChange,
  onPickerValueChange,
  onFocus,
  onBlur,
  placeholder,
  disabled,
  readOnly,
  required,
  "aria-label": ariaLabel,
  ...props
}: WellfriendDateTimePickerProps) {
  const pickerId = React.useId();
  const fieldRef = React.useRef<HTMLDivElement | null>(null);
  const inputRef = React.useRef<HTMLInputElement | null>(null);
  const popoverRef = React.useRef<HTMLDivElement | null>(null);
  const controlled = value != null;
  const valueString = rawValueToString(value);
  const initialString = controlled ? valueString : rawValueToString(defaultValue);
  const timeFormat = resolveTimeFormat(format24h, defaultTimeFormat);
  const normalizedMinuteStep = normalizeMinuteStep(minuteStep);
  const [now] = React.useState(() => new Date());
  const today = React.useMemo(() => startOfLocalDay(now), [now]);
  const initialDate = React.useMemo(() => parseDatePart(initialString) ?? today, [initialString, today]);
  const initialTime = React.useMemo(() => parseTimePart(initialString) ?? { hour24: now.getHours(), minute: now.getMinutes() }, [initialString, now]);
  const [rawValue, setRawValue] = React.useState(initialString);
  const [open, setOpen] = React.useState(false);
  const [position, setPosition] = React.useState<React.CSSProperties>({});
  const [sheet, setSheet] = React.useState(false);
  const [viewMode, setViewMode] = React.useState<"calendar" | "yearmonth">("calendar");
  const [viewDate, setViewDate] = React.useState(initialDate);
  const [selectedDate, setSelectedDate] = React.useState(initialDate);
  const [hour24, setHour24] = React.useState(initialTime.hour24);
  const [minute, setMinute] = React.useState(initialTime.minute);
  const [hourText, setHourText] = React.useState(displayHour(initialTime.hour24, timeFormat));
  const [minuteText, setMinuteText] = React.useState(pad(initialTime.minute));
  const [yearPage, setYearPage] = React.useState(Math.floor(initialDate.getFullYear() / 12) * 12);
  const minConstraint = React.useMemo(() => parseDatePart(minDate ?? min), [min, minDate]);
  const maxConstraint = React.useMemo(() => parseDatePart(maxDate ?? max), [max, maxDate]);
  const minTime = React.useMemo(() => parseTimePart(minDate ?? min), [min, minDate]);
  const maxTime = React.useMemo(() => parseTimePart(maxDate ?? max), [max, maxDate]);
  const disabledDateSet = React.useMemo(() => buildDisabledDateSet(disabledDates), [disabledDates]);

  React.useEffect(() => {
    const handlePickerOpen = (event: Event) => {
      if ((event as CustomEvent<string>).detail !== pickerId) setOpen(false);
    };
    window.addEventListener(PICKER_OPEN_EVENT, handlePickerOpen);
    return () => window.removeEventListener(PICKER_OPEN_EVENT, handlePickerOpen);
  }, [pickerId]);

  const updatePosition = React.useCallback(() => {
    const input = inputRef.current;
    if (!input) return;
    let rect = input.getBoundingClientRect();
    const margin = 14;
    const gap = 8;
    // r53 (QF-4025): on a phone (under 640 px) the picker is a full-width bottom sheet showing the whole month,
    // and the page scrolls the field above the sheet so nothing covers it.
    if (window.innerWidth < SHEET_BELOW) {
      const sheet = popoverRef.current ? popoverRef.current.scrollHeight : 420;
      const room = window.innerHeight - sheet - gap;
      if (rect.bottom > room) {
        // The page may scroll inside a shell container rather than the window: scroll the nearest one that can.
        scrollParentOf(input).scrollBy({ top: rect.bottom - room, behavior: "instant" as ScrollBehavior });
        rect = input.getBoundingClientRect();
      }
      setSheet(true);
      setPosition({ left: 0, right: 0, bottom: 0, top: "auto", width: "100%", maxWidth: "100vw", maxHeight: window.innerHeight, overflowY: "visible" });
      return;
    }
    setSheet(false);
    const viewport = floatingViewport();
    // QF-7171: a field that left the screen closes the picker instead of dragging it off the edge.
    if (!floatingTriggerVisible(rect, viewport)) {
      setOpen(false);
      return;
    }
    const width = Math.min(520, Math.max(300, viewport.width - margin * 2));
    // r53 (QF-4025): the popover's own content height (a date-only picker is shorter; Admin fonts are larger),
    // placed on the side with room; QF-7171: the shared placement flips, shifts and shrinks it so the whole
    // popover is always on screen, scrolling inside when it must.
    const natural = popoverRef.current ? Math.max(popoverRef.current.scrollHeight, 200) : 390;
    const place = placeFloating({ anchor: rect, viewport, contentHeight: natural, maxHeight: natural, width, gap, padding: margin });
    const height = place.maxHeight;
    setPosition({
      left: place.left,
      top: place.top,
      width: place.width,
      maxHeight: height,
      overflowY: "auto",
    });
  }, [setPosition]);

  // QF-7171: nothing behind the open picker scrolls (a panel, a dialog body, the page); the picker itself does.
  useFloatingScrollLock(open, [popoverRef]);

  React.useLayoutEffect(() => {
    if (!open) return;
    updatePosition();
    const handleMove = () => updatePosition();
    window.addEventListener("resize", handleMove);
    window.addEventListener("scroll", handleMove, true);
    window.visualViewport?.addEventListener("resize", handleMove);
    window.visualViewport?.addEventListener("scroll", handleMove);
    return () => {
      window.removeEventListener("resize", handleMove);
      window.removeEventListener("scroll", handleMove, true);
      window.visualViewport?.removeEventListener("resize", handleMove);
      window.visualViewport?.removeEventListener("scroll", handleMove);
    };
  }, [open, updatePosition]);

  React.useEffect(() => {
    if (!open) return;
    const handlePointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (!target) return;
      if (fieldRef.current?.contains(target) || popoverRef.current?.contains(target)) return;
      setOpen(false);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("pointerdown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [open]);

  const disabledDatePredicate = React.useCallback(
    (date: Date) => {
      if (typeof disabledDates === "function") return disabledDates(date);
      return disabledDateSet?.has(dateKey(date)) ?? false;
    },
    [disabledDateSet, disabledDates],
  );

  const isDateAllowed = React.useCallback(
    (date: Date) => {
      const ordinal = dateOrdinal(date);
      if (minConstraint && ordinal < dateOrdinal(minConstraint)) return false;
      if (maxConstraint && ordinal > dateOrdinal(maxConstraint)) return false;
      return !disabledDatePredicate(date);
    },
    [disabledDatePredicate, maxConstraint, minConstraint],
  );

  const isTimeAllowed = React.useCallback(
    (date: Date, nextHour: number, nextMinute: number) => {
      if (minConstraint && minTime && sameDay(date, minConstraint)) {
        if (nextHour * 60 + nextMinute < minTime.hour24 * 60 + minTime.minute) return false;
      }
      if (maxConstraint && maxTime && sameDay(date, maxConstraint)) {
        if (nextHour * 60 + nextMinute > maxTime.hour24 * 60 + maxTime.minute) return false;
      }
      return true;
    },
    [maxConstraint, maxTime, minConstraint, minTime],
  );

  function emit(nextValue: string) {
    if (!controlled) setRawValue(nextValue);
    onChange?.(nextValue);
    onValueChange?.(nextValue);
    onPickerValueChange?.(nextValue);
  }

  function commit(nextDate: Date, nextHour: number, nextMinute: number) {
    const safeMinute = clampNumber(nextMinute, 0, 59);
    const safeHour = ((nextHour % 24) + 24) % 24;
    setSelectedDate(nextDate);
    setViewDate(nextDate);
    setHour24(safeHour);
    setMinute(safeMinute);
    setHourText(displayHour(safeHour, timeFormat));
    setMinuteText(pad(safeMinute));
    emit(outputValue(mode, nextDate, safeHour, safeMinute));
  }

  function chooseDate(date: Date) {
    if (!isDateAllowed(date)) return;
    const nextHour = isTimeAllowed(date, hour24, minute) ? hour24 : minTime?.hour24 ?? hour24;
    const nextMinute = isTimeAllowed(date, nextHour, minute) ? minute : minTime?.minute ?? minute;
    commit(date, nextHour, nextMinute);
    // r53 (QF-4025): picking the day is the whole choice in a date-only picker, so the popover closes.
    if (mode === "date") setOpen(false);
  }

  function chooseHour(nextHour: number) {
    if (!isTimeAllowed(selectedDate, nextHour, minute)) return;
    commit(selectedDate, nextHour, minute);
  }

  function chooseMinute(nextMinute: number) {
    const steppedMinute = snapMinute(nextMinute, normalizedMinuteStep);
    if (!isTimeAllowed(selectedDate, hour24, steppedMinute)) return;
    commit(selectedDate, hour24, steppedMinute);
  }

  function handleInputChange(event: React.ChangeEvent<HTMLInputElement>) {
    const nextValue = event.currentTarget.value;
    if (!controlled) setRawValue(nextValue);
    const nextDate = parseDatePart(nextValue);
    const nextTime = parseTimePart(nextValue);
    if (nextDate && isDateAllowed(nextDate)) {
      setSelectedDate(nextDate);
      setViewDate(nextDate);
      setYearPage(Math.floor(nextDate.getFullYear() / 12) * 12);
    }
    if (nextTime) {
      setHour24(nextTime.hour24);
      setMinute(nextTime.minute);
      setHourText(displayHour(nextTime.hour24, timeFormat));
      setMinuteText(pad(nextTime.minute));
    }
    onChange?.(nextValue);
    onValueChange?.(nextValue);
    onPickerValueChange?.(nextValue);
  }

  function openPicker() {
    if (disabled || readOnly) return;
    if (controlled) {
      const nextDate = parseDatePart(valueString);
      const nextTime = parseTimePart(valueString);
      if (nextDate) {
        setSelectedDate(nextDate);
        setViewDate(nextDate);
        setYearPage(Math.floor(nextDate.getFullYear() / 12) * 12);
      }
      if (nextTime) {
        setHour24(nextTime.hour24);
        setMinute(nextTime.minute);
        setHourText(displayHour(nextTime.hour24, timeFormat));
        setMinuteText(pad(nextTime.minute));
      }
    }
    window.dispatchEvent(new CustomEvent(PICKER_OPEN_EVENT, { detail: pickerId }));
    setOpen(true);
  }

  function toggleYearMonth() {
    setViewMode((current) => {
      const next = current === "calendar" ? "yearmonth" : "calendar";
      if (next === "yearmonth") setYearPage(Math.floor(viewDate.getFullYear() / 12) * 12);
      return next;
    });
  }

  function monthAllowed(year: number, month: number) {
    const count = daysInMonth(year, month);
    for (let day = 1; day <= count; day += 1) {
      if (isDateAllowed(localDate(year, month, day))) return true;
    }
    return false;
  }

  function yearAllowed(year: number) {
    for (let month = 0; month < 12; month += 1) {
      if (monthAllowed(year, month)) return true;
    }
    return false;
  }

  const cells = React.useMemo(() => buildCalendarCells(viewDate), [viewDate]);
  const yearRangeText = `${yearPage}-${yearPage + 11}`;
  // r53 (QF-4025): a date-only picker summarises the day alone; it has no time.
  const summary = mode === "date"
    ? `${SUMMARY_DOW_LABELS[selectedDate.getDay()]}, ${MONTH_NAMES[selectedDate.getMonth()].slice(0, 3)} ${selectedDate.getDate()}, ${selectedDate.getFullYear()}`
    : timeFormat === "24"
    ? `${SUMMARY_DOW_LABELS[selectedDate.getDay()]}, ${MONTH_NAMES[selectedDate.getMonth()].slice(0, 3)} ${selectedDate.getDate()} - ${pad(hour24)}:${pad(minute)}`
    : summaryValue(selectedDate, hour24, minute);
  const inputPlaceholder = placeholder ?? (mode === "date" ? "YYYY-MM-DD" : mode === "time" ? "HH:mm" : "YYYY-MM-DDTHH:mm");

  const popover = open && typeof document !== "undefined"
    ? createPortal(
        <div
          ref={popoverRef}
          id="dtp-root"
          className={cn("wf-dtp-popover", sheet && "wf-dtp-popover--sheet", portalClassName)}
          data-sheet={sheet ? "true" : undefined}
          style={position}
          role="dialog"
          aria-modal="false"
          aria-label={ariaLabel ? `${ariaLabel} picker` : "Date and time picker"}
        >
          <div className="wf-dtp-frame">
            <div className="wf-dtp-calendar">
              <div className="wf-dtp-header">
                <button
                  id="dtp-view-toggle"
                  type="button"
                  aria-haspopup="true"
                  aria-expanded={viewMode === "yearmonth"}
                  onClick={toggleYearMonth}
                >
                  <span id="dtp-month-label">{MONTH_NAMES[viewDate.getMonth()]}</span>
                  <span id="dtp-year-label">{viewDate.getFullYear()}</span>
                  <span className="ti ti-chevron-down dtp-inline-icon" aria-hidden="true">
                    <ChevronIcon direction="down" />
                  </span>
                </button>
                <div className="wf-dtp-header-actions">
                  <button id="dtp-prev" type="button" aria-label="Previous month" onClick={() => setViewDate((current) => addMonths(current, -1))}>
                    <span className="ti ti-chevron-left" aria-hidden="true">
                      <ChevronIcon direction="left" />
                    </span>
                  </button>
                  <button id="dtp-next" type="button" aria-label="Next month" onClick={() => setViewDate((current) => addMonths(current, 1))}>
                    <span className="ti ti-chevron-right" aria-hidden="true">
                      <ChevronIcon direction="right" />
                    </span>
                  </button>
                </div>
              </div>

              <div id="dtp-calendar-view" className={viewMode === "calendar" ? "dtp-view-visible" : "dtp-view-hidden"}>
                <div className="dtp-dow-grid" aria-hidden="true">
                  {DOW_LABELS.map((label, index) => (
                    <span key={`${label}-${index}`} className="dtp-dow">
                      {label}
                    </span>
                  ))}
                </div>
                <div id="dtp-days" role="grid" aria-label="Day grid" className="dtp-days-grid">
                  {cells.map((cell) => {
                    const todayFlag = sameDay(cell.date, today);
                    const selected = sameDay(cell.date, selectedDate);
                    const disabledDay = cell.outside || !isDateAllowed(cell.date);
                    return (
                      <button
                        key={cell.key}
                        type="button"
                        className={cn(
                          "dtp-day",
                          cell.outside && "dtp-outside",
                          todayFlag && "dtp-today",
                          selected && "dtp-selected",
                        )}
                        role="gridcell"
                        disabled={disabledDay}
                        aria-selected={selected}
                        aria-label={`${MONTH_NAMES[cell.date.getMonth()]} ${cell.label}, ${cell.date.getFullYear()}${todayFlag ? ", today" : ""}`}
                        onClick={() => chooseDate(cell.date)}
                      >
                        {cell.label}
                      </button>
                    );
                  })}
                </div>
              </div>

              <div id="dtp-yearmonth-view" className={viewMode === "yearmonth" ? "dtp-view-visible" : "dtp-view-hidden"}>
                <div className="dtp-year-pager">
                  <button id="dtp-year-prev" type="button" aria-label="Previous years" onClick={() => setYearPage((current) => current - 12)}>
                    <span className="ti ti-chevron-left" aria-hidden="true">
                      <ChevronIcon direction="left" />
                    </span>
                  </button>
                  <span id="dtp-year-range">{yearRangeText}</span>
                  <button id="dtp-year-next" type="button" aria-label="Next years" onClick={() => setYearPage((current) => current + 12)}>
                    <span className="ti ti-chevron-right" aria-hidden="true">
                      <ChevronIcon direction="right" />
                    </span>
                  </button>
                </div>
                <div id="dtp-year-grid">
                  {Array.from({ length: 12 }, (_, index) => yearPage + index).map((year) => (
                    <button
                      key={year}
                      type="button"
                      className={cn("dtp-cell", year === viewDate.getFullYear() && "dtp-active")}
                      disabled={!yearAllowed(year)}
                      onClick={() => {
                        setViewDate((current) => localDate(year, current.getMonth(), 1));
                      }}
                    >
                      {year}
                    </button>
                  ))}
                </div>
                <div id="dtp-month-grid">
                  {MONTH_NAMES.map((name, index) => (
                    <button
                      key={name}
                      type="button"
                      className={cn("dtp-cell", index === viewDate.getMonth() && "dtp-active")}
                      disabled={!monthAllowed(viewDate.getFullYear(), index)}
                      onClick={() => {
                        setViewDate(localDate(viewDate.getFullYear(), index, 1));
                        setViewMode("calendar");
                      }}
                    >
                      {name.slice(0, 3)}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            {mode !== "date" ? (
            <div className="wf-dtp-time" data-ui="picker-time">
              <div className="wf-dtp-time-title">Time</div>
              <div className="wf-dtp-time-block">
                <button id="dtp-h-up" type="button" aria-label="Increase hour" onClick={() => chooseHour((hour24 + 1) % 24)}>
                  <span className="ti ti-chevron-up" aria-hidden="true">
                    <ChevronIcon direction="up" />
                  </span>
                </button>
                <input
                  id="dtp-hh"
                  type="text"
                  inputMode="numeric"
                  maxLength={2}
                  value={hourText}
                  aria-label="Hour"
                  onChange={(event) => setHourText(clamp2(event.currentTarget.value))}
                  onBlur={() => {
                    let next = Number.parseInt(hourText || "0", 10);
                    if (timeFormat === "24") {
                      if (!Number.isFinite(next) || next < 0) next = 0;
                      if (next > 23) next = 23;
                      chooseHour(next);
                      return;
                    }
                    if (!Number.isFinite(next) || next < 1) next = 12;
                    if (next > 12) next = 12;
                    const isPM = hour24 >= 12;
                    chooseHour(isPM ? (next % 12) + 12 : next % 12);
                  }}
                />
                <button id="dtp-h-down" type="button" aria-label="Decrease hour" onClick={() => chooseHour((hour24 + 23) % 24)}>
                  <span className="ti ti-chevron-down" aria-hidden="true">
                    <ChevronIcon direction="down" />
                  </span>
                </button>
              </div>
              <div className="wf-dtp-time-block wf-dtp-time-block--minute">
                <button id="dtp-m-up" type="button" aria-label="Increase minute" onClick={() => chooseMinute((minute + normalizedMinuteStep) % 60)}>
                  <span className="ti ti-chevron-up" aria-hidden="true">
                    <ChevronIcon direction="up" />
                  </span>
                </button>
                <input
                  id="dtp-mm"
                  type="text"
                  inputMode="numeric"
                  maxLength={2}
                  value={minuteText}
                  aria-label="Minute"
                  onChange={(event) => setMinuteText(clamp2(event.currentTarget.value))}
                  onBlur={() => {
                    let next = Number.parseInt(minuteText || "0", 10);
                    if (!Number.isFinite(next) || next < 0) next = 0;
                    if (next > 59) next = 59;
                    chooseMinute(next);
                  }}
                />
                <button id="dtp-m-down" type="button" aria-label="Decrease minute" onClick={() => chooseMinute((minute + 60 - normalizedMinuteStep) % 60)}>
                  <span className="ti ti-chevron-down" aria-hidden="true">
                    <ChevronIcon direction="down" />
                  </span>
                </button>
              </div>
              {timeFormat === "12" ? (
                <div className="wf-dtp-ampm">
                  <button
                    id="dtp-am"
                    type="button"
                    className={hour24 < 12 ? "dtp-active" : undefined}
                    onClick={() => {
                      if (hour24 >= 12) chooseHour(hour24 - 12);
                    }}
                  >
                    AM
                  </button>
                  <button
                    id="dtp-pm"
                    type="button"
                    className={hour24 >= 12 ? "dtp-active" : undefined}
                    onClick={() => {
                      if (hour24 < 12) chooseHour(hour24 + 12);
                    }}
                  >
                    PM
                  </button>
                </div>
              ) : null}
            </div>
            ) : null}
          </div>
          <p id="dtp-summary" aria-live="polite">{summary}</p>
        </div>,
        document.body,
      )
    : null;

  return (
    <div ref={fieldRef} className={cn("wf-dtp-field relative min-w-0", className)}>
      <div className="wf-dtp-input-shell">
        <input
          {...props}
          ref={inputRef}
          type="text"
          inputMode={mode === "time" ? "numeric" : "text"}
          autoComplete="off"
          value={controlled ? valueString : rawValue}
          placeholder={inputPlaceholder}
          required={required}
          disabled={disabled}
          readOnly={readOnly}
          aria-label={ariaLabel}
          aria-haspopup="dialog"
          onClick={openPicker}
          onFocus={(event) => {
            onFocus?.(event);
          }}
          onBlur={onBlur}
          onKeyDown={(event) => {
            if (event.key === "ArrowDown" || event.key === "Enter") {
              event.preventDefault();
              openPicker();
            }
            if (event.key === "Escape") setOpen(false);
          }}
          onChange={handleInputChange}
          className={cn(DEFAULT_INPUT_CLASS, inputClassName)}
        />
        <button
          type="button"
          className="wf-dtp-trigger"
          // QF-4312: the calendar button is an adornment inside the field (the input keeps pr-11 free for it), not a
          // second control beside it: the layout check reads it as part of the field.
          data-layout-ok="field-adornment"
          aria-label={ariaLabel ? `Open ${ariaLabel} picker` : "Open date and time picker"}
          aria-expanded={open}
          disabled={disabled || readOnly}
          onClick={openPicker}
          tabIndex={-1}
        >
          <CalendarGlyph />
        </button>
      </div>
      {popover}
    </div>
  );
}
