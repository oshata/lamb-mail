import { useCallback, useEffect, useMemo, useState } from "react";
import type { CalendarInfo } from "../ipc/CalendarInfo";
import type { EventOccurrence } from "../ipc/EventOccurrence";
import type { ParsedEventPreview } from "../ipc/ParsedEventPreview";
import {
  createCalendar,
  deleteCalendarEvent,
  loadCalendars,
  loadOccurrences,
  parseNaturalEventText,
  saveCalendarEvent,
  setCalendarVisible,
} from "../lib/store";
import { Icon } from "./Icon";

const CAL_COLOURS = ["#3478F6", "#AF52DE", "#FF2D55", "#FF9500", "#28CD41"] as const;
const HOUR_START = 7;
const HOUR_COUNT = 16; // 07:00 .. 22:00
const HOUR_PX = 44;

export type CalendarSpan = "day" | "week" | "month" | "year";

interface EventDraft {
  id: number | null;
  calendarId: number;
  summary: string;
  location: string;
  description: string;
  startLocal: string;
  endLocal: string;
  isAllDay: boolean;
  rrule: string;
  readOnly: boolean;
}

function toLocalInputValue(unixSecs: number): string {
  const d = new Date(unixSecs * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function fromLocalInputValue(val: string): number {
  const ms = Date.parse(val);
  return Number.isFinite(ms) ? Math.floor(ms / 1000) : Math.floor(Date.now() / 1000);
}

function startOfDay(d: Date): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate(), 0, 0, 0, 0);
}

function addDays(d: Date, n: number): Date {
  const copy = new Date(d.getTime());
  copy.setDate(copy.getDate() + n);
  return copy;
}

function computeWindow(anchor: Date, span: CalendarSpan): { start: Date; end: Date } {
  const base = startOfDay(anchor);
  if (span === "day") {
    return { start: base, end: addDays(base, 1) };
  }
  if (span === "week") {
    const dow = base.getDay();
    const start = addDays(base, -dow);
    return { start, end: addDays(start, 7) };
  }
  if (span === "month") {
    const first = new Date(base.getFullYear(), base.getMonth(), 1);
    const start = addDays(first, -first.getDay());
    return { start, end: addDays(start, 42) };
  }
  const yStart = new Date(base.getFullYear(), 0, 1);
  const yEnd = new Date(base.getFullYear() + 1, 0, 1);
  return { start: yStart, end: yEnd };
}

function sameDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

function formatTimeShort(unixSecs: number): string {
  const d = new Date(unixSecs * 1000);
  return d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

export function CalendarView({
  span,
  onSpanChange,
  anchor,
  onAnchorChange,
  searchQuery = "",
  newEventTick = 0,
  showRail = true,
  onOpenContacts,
  refreshTick,
}: {
  readonly span: CalendarSpan;
  readonly onSpanChange: (span: CalendarSpan) => void;
  readonly anchor: Date;
  readonly onAnchorChange: (d: Date) => void;
  readonly searchQuery?: string;
  readonly newEventTick?: number;
  readonly showRail?: boolean;
  readonly onOpenContacts?: () => void;
  readonly refreshTick?: number;
}) {
  const setSpan = onSpanChange;
  const setAnchor = onAnchorChange;
  const [calendars, setCalendars] = useState<readonly CalendarInfo[]>([]);
  const [occurrences, setOccurrences] = useState<readonly EventOccurrence[]>([]);
  const [addingCal, setAddingCal] = useState(false);
  const [newCalName, setNewCalName] = useState("");
  const [newCalColour, setNewCalColour] = useState<string>(CAL_COLOURS[0]);
  const [nlText, setNlText] = useState("");
  const [nlPreview, setNlPreview] = useState<ParsedEventPreview | null>(null);
  const [eventDraft, setEventDraft] = useState<EventDraft | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);

  const win = useMemo(() => computeWindow(anchor, span), [anchor, span]);

  const reload = useCallback(async () => {
    const startSec = Math.floor(win.start.getTime() / 1000);
    const endSec = Math.floor(win.end.getTime() / 1000);
    const [cals, occs] = await Promise.all([
      loadCalendars(),
      loadOccurrences(startSec, endSec),
    ]);
    if (cals) setCalendars(cals);
    if (occs) setOccurrences(occs);
  }, [win]);

  useEffect(() => {
    void reload();
  }, [reload, refreshTick]);

  useEffect(() => {
    const q = nlText.trim();
    if (!q) {
      setNlPreview(null);
      return;
    }
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
    const t = setTimeout(() => {
      void parseNaturalEventText(q, tz).then((p) => setNlPreview(p));
    }, 180);
    return () => clearTimeout(t);
  }, [nlText]);

  const defaultWritableCalId = useMemo(
    () => Number(calendars.find((c) => !c.readOnly)?.id ?? calendars[0]?.id ?? 1),
    [calendars],
  );

  const visibleOccurrences = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return occurrences;
    const calNameById = new Map(calendars.map((c) => [Number(c.id), c.name.toLowerCase()]));
    return occurrences.filter(
      (o) =>
        o.summary.toLowerCase().includes(q) ||
        (o.location ?? "").toLowerCase().includes(q) ||
        (calNameById.get(Number(o.calendarId)) ?? "").includes(q),
    );
  }, [occurrences, calendars, searchQuery]);

  const yearDayEvents = useMemo(() => {
    const map = new Map<string, { colours: string[]; titles: string[] }>();
    if (span !== "year") return map;
    const yr = anchor.getFullYear();
    for (const o of visibleOccurrences) {
      const s = new Date(Number(o.startUtc) * 1000);
      const rawEnd = new Date(Number(o.endUtc) * 1000);
      const startDay = startOfDay(s);
      const endDay = o.isAllDay
        ? new Date(rawEnd.getFullYear(), rawEnd.getMonth(), rawEnd.getDate() - 1)
        : startOfDay(rawEnd);
      const lastDay = endDay.getTime() >= startDay.getTime() ? endDay : startDay;
      for (
        let cur = new Date(Math.max(startDay.getTime(), new Date(yr, 0, 1).getTime()));
        cur.getTime() <= Math.min(lastDay.getTime(), new Date(yr, 11, 31).getTime());
        cur = addDays(cur, 1)
      ) {
        const key = `${cur.getFullYear()}-${cur.getMonth()}-${cur.getDate()}`;
        let entry = map.get(key);
        if (!entry) {
          entry = { colours: [], titles: [] };
          map.set(key, entry);
        }
        if (!entry.colours.includes(o.calendarColour) && entry.colours.length < 3) {
          entry.colours.push(o.calendarColour);
        }
        entry.titles.push(o.summary);
      }
    }
    return map;
  }, [visibleOccurrences, span, anchor]);

  const createFromNl = useCallback(async () => {
    if (!nlPreview) return;
    setStatusError(null);
    try {
      await saveCalendarEvent({
        id: null,
        calendarId: defaultWritableCalId,
        summary: nlPreview.title,
        description: null,
        location: nlPreview.location,
        startUtc: Number(nlPreview.startUtc),
        endUtc: Number(nlPreview.endUtc),
        tzid: Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC",
        isAllDay: nlPreview.isAllDay,
        rrule: nlPreview.rrule,
      });
      setNlText("");
      setNlPreview(null);
      await reload();
    } catch (e) {
      setStatusError(String(e));
    }
  }, [nlPreview, defaultWritableCalId, reload]);

  const openNewEvent = useCallback(
    (day?: Date, hour = 9) => {
      const base = day ?? anchor;
      const startSec = Math.floor(
        new Date(base.getFullYear(), base.getMonth(), base.getDate(), hour, 0, 0).getTime() / 1000,
      );
      setEventDraft({
        id: null,
        calendarId: defaultWritableCalId,
        summary: "",
        location: "",
        description: "",
        startLocal: toLocalInputValue(startSec),
        endLocal: toLocalInputValue(startSec + 3600),
        isAllDay: false,
        rrule: "",
        readOnly: false,
      });
    },
    [anchor, defaultWritableCalId],
  );

  const openOccurrence = useCallback(
    (occ: EventOccurrence) => {
      if (occ.contactId !== null) {
        onOpenContacts?.();
        return;
      }
      setEventDraft({
        id: Number(occ.eventId),
        calendarId: Number(occ.calendarId),
        summary: occ.summary,
        location: occ.location ?? "",
        description: occ.description ?? "",
        startLocal: toLocalInputValue(Number(occ.startUtc)),
        endLocal: toLocalInputValue(Number(occ.endUtc)),
        isAllDay: occ.isAllDay,
        rrule: occ.rrule ?? "",
        readOnly: occ.readOnly,
      });
    },
    [onOpenContacts],
  );

  const commitEventDraft = useCallback(async () => {
    if (!eventDraft || eventDraft.readOnly) return;
    setStatusError(null);
    try {
      await saveCalendarEvent({
        id: eventDraft.id,
        calendarId: eventDraft.calendarId,
        summary: eventDraft.summary,
        description: eventDraft.description.trim() || null,
        location: eventDraft.location.trim() || null,
        startUtc: fromLocalInputValue(eventDraft.startLocal),
        endUtc: fromLocalInputValue(eventDraft.endLocal),
        tzid: Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC",
        isAllDay: eventDraft.isAllDay,
        rrule: eventDraft.rrule.trim() || null,
      });
      setEventDraft(null);
      await reload();
    } catch (e) {
      setStatusError(String(e));
    }
  }, [eventDraft, reload]);

  const removeEventDraft = useCallback(async () => {
    if (!eventDraft?.id || eventDraft.readOnly) return;
    setStatusError(null);
    try {
      await deleteCalendarEvent(eventDraft.id);
      setEventDraft(null);
      await reload();
    } catch (e) {
      setStatusError(String(e));
    }
  }, [eventDraft, reload]);

  const createNewCalendar = useCallback(async () => {
    const trimmed = newCalName.trim();
    if (!trimmed) return;
    setStatusError(null);
    try {
      await createCalendar(trimmed, newCalColour);
      setNewCalName("");
      setAddingCal(false);
      await reload();
    } catch (e) {
      setStatusError(String(e));
    }
  }, [newCalName, newCalColour, reload]);

  const applyNlPreview = useCallback(() => {
    if (!nlPreview || !eventDraft) return;
    setEventDraft({
      ...eventDraft,
      summary: nlPreview.title,
      location: nlPreview.location ?? "",
      startLocal: toLocalInputValue(Number(nlPreview.startUtc)),
      endLocal: toLocalInputValue(Number(nlPreview.endUtc)),
      isAllDay: nlPreview.isAllDay,
      rrule: nlPreview.rrule ?? "",
    });
    setNlText("");
    setNlPreview(null);
  }, [nlPreview, eventDraft]);

  useEffect(() => {
    if (newEventTick <= 0) return;
    setNlText("");
    setNlPreview(null);
    openNewEvent();
  }, [newEventTick, openNewEvent]);

  const occsForDay = useCallback(
    (day: Date) => {
      const dStart = Math.floor(startOfDay(day).getTime() / 1000);
      const dEnd = Math.floor(addDays(startOfDay(day), 1).getTime() / 1000);
      return visibleOccurrences.filter(
        (o) => Number(o.startUtc) < dEnd && Number(o.endUtc) > dStart,
      );
    },
    [visibleOccurrences],
  );

  const weekDays = useMemo(() => {
    const dow = anchor.getDay();
    const start = addDays(startOfDay(anchor), -dow);
    return Array.from({ length: 7 }, (_, i) => addDays(start, i));
  }, [anchor]);

  const monthDays = useMemo(() => {
    const first = new Date(anchor.getFullYear(), anchor.getMonth(), 1);
    const gridStart = addDays(first, -first.getDay());
    return Array.from({ length: 42 }, (_, i) => addDays(gridStart, i));
  }, [anchor]);

  return (
    <div className="cal-shell">
      {showRail && (
      <aside className="cal-rail">
        <div className="cal-mini">
          <div className="cal-mini-head">
            {anchor.toLocaleDateString([], { month: "short", year: "numeric" })}
          </div>
          <div className="cal-mini-grid">
            {["S", "M", "T", "W", "T", "F", "S"].map((w, i) => (
              <span key={i} className="cal-mini-w">
                {w}
              </span>
            ))}
            {monthDays.map((d, i) => (
              <button
                key={i}
                type="button"
                className={`cal-mini-day${sameDay(d, anchor) ? " sel" : ""}${
                  sameDay(d, new Date()) ? " today" : ""
                }${d.getMonth() !== anchor.getMonth() ? " dim" : ""}`}
                onClick={() => setAnchor(d)}
              >
                {d.getDate()}
              </button>
            ))}
          </div>
        </div>

        <div className="cal-list-section">
          <div className="cal-list-head">
            <div className="s-label">Calendars</div>
            <button
              type="button"
              className="cal-add-btn"
              title="New Calendar"
              aria-label="New Calendar"
              onClick={() => setAddingCal((v) => !v)}
            >
              +
            </button>
          </div>
          {addingCal && (
            <div className="cal-new-form">
              <input
                type="text"
                placeholder="Calendar name"
                aria-label="New calendar name"
                autoFocus
                value={newCalName}
                onChange={(e) => setNewCalName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void createNewCalendar();
                  } else if (e.key === "Escape") {
                    setAddingCal(false);
                  }
                }}
              />
              <div className="cal-colour-row">
                {CAL_COLOURS.map((hex) => (
                  <button
                    key={hex}
                    type="button"
                    aria-label={hex}
                    className={`cal-colour-dot${newCalColour === hex ? " active" : ""}`}
                    style={{ background: hex }}
                    onClick={() => setNewCalColour(hex)}
                  />
                ))}
              </div>
              <div className="cal-new-actions">
                <button type="button" className="btn" onClick={() => setAddingCal(false)}>
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={!newCalName.trim()}
                  onClick={() => void createNewCalendar()}
                >
                  Add
                </button>
              </div>
            </div>
          )}
          {calendars.map((c) => (
            <label key={String(c.id)} className="cal-item">
              <input
                type="checkbox"
                checked={c.visible}
                onChange={(e) => {
                  void setCalendarVisible(Number(c.id), e.target.checked).then(reload);
                }}
              />
              <span className="cal-dot" style={{ background: c.colour }} />
              <span className="cal-name">{c.name}</span>
            </label>
          ))}
        </div>
      </aside>
      )}

      <main className="cal-main">
        <div className="cal-content-area">
          {searchQuery.trim() && (
            <div className="cal-search-bar" role="status">
              <span className="cal-search-lbl">
                {visibleOccurrences.length} matching {visibleOccurrences.length === 1 ? "event" : "events"}
              </span>
              <div className="cal-search-chips">
                {visibleOccurrences.slice(0, 6).map((o) => (
                  <button
                    key={`${o.eventId}:${o.startUtc}`}
                    type="button"
                    className="cal-chip"
                    onClick={() => openOccurrence(o)}
                  >
                    {o.summary}
                  </button>
                ))}
              </div>
            </div>
          )}
          {statusError && (
          <div className="linkbar" role="alert">
            <span className="linkbar-note">{statusError}</span>
            <button type="button" className="linkbar-x" onClick={() => setStatusError(null)}>
              <Icon name="close" size={12} />
            </button>
          </div>
        )}

        {span === "month" && (
          <div className="cal-month-grid">
            {["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].map((d) => (
              <div key={d} className="cal-dow">
                {d}
              </div>
            ))}
            {monthDays.map((d, idx) => {
              const dayOccs = occsForDay(d);
              return (
                <div
                  key={idx}
                  className={`cal-cell${sameDay(d, anchor) ? " sel" : ""}${
                    sameDay(d, new Date()) ? " today" : ""
                  }${d.getDay() === 0 || d.getDay() === 6 ? " weekend" : ""}${
                    d.getMonth() !== anchor.getMonth() ? " dim" : ""
                  }`}
                  onClick={() => openNewEvent(d)}
                >
                  <div className="cal-cell-num">{d.getDate()}</div>
                  <div className="cal-cell-events">
                    {dayOccs.slice(0, 4).map((o) => (
                      <div
                        key={`${o.eventId}:${o.startUtc}`}
                        className="cal-ev-pill"
                        style={{ borderLeftColor: o.calendarColour }}
                        onClick={(e) => {
                          e.stopPropagation();
                          openOccurrence(o);
                        }}
                      >
                        {o.isAllDay ? "" : `${formatTimeShort(Number(o.startUtc))} `}
                        {o.summary}
                      </div>
                    ))}
                  </div>
                </div>
              );
            })}
          </div>
        )}

        {(span === "week" || span === "day") && (
          <div className="cal-hour-grid-wrap">
            <div
              className="cal-hour-cols-hdr"
              style={{
                gridTemplateColumns: `58px repeat(${span === "day" ? 1 : 7}, minmax(0, 1fr))`,
              }}
            >
              <div className="cal-hour-corner">Time</div>
              {(span === "day" ? [anchor] : weekDays).map((d, idx) => {
                const isToday = sameDay(d, new Date());
                return (
                  <div key={idx} className={`cal-day-hdr${isToday ? " today" : ""}`}>
                    {d.toLocaleDateString([], {
                      weekday: "short",
                      month: "short",
                      day: "numeric",
                    })}
                  </div>
                );
              })}
            </div>
            <div
              className="cal-allday-row"
              style={{
                gridTemplateColumns: `58px repeat(${span === "day" ? 1 : 7}, minmax(0, 1fr))`,
              }}
            >
              <div className="cal-hour-gutter">All day</div>
              {(span === "day" ? [anchor] : weekDays).map((d, idx) => {
                const allDayOccs = occsForDay(d).filter((o) => o.isAllDay);
                return (
                  <div
                    key={idx}
                    className="cal-allday-cell"
                    onClick={() => openNewEvent(d, 9)}
                  >
                    {allDayOccs.map((o) => (
                      <div
                        key={`${o.eventId}:${o.startUtc}`}
                        className="cal-ev-pill"
                        style={{ borderLeftColor: o.calendarColour }}
                        onClick={(e) => {
                          e.stopPropagation();
                          openOccurrence(o);
                        }}
                      >
                        {o.summary}
                      </div>
                    ))}
                  </div>
                );
              })}
            </div>
            <div className="cal-hour-body">
              <div
                className="cal-hour-canvas"
                style={{
                  gridTemplateColumns: `58px repeat(${span === "day" ? 1 : 7}, minmax(0, 1fr))`,
                  height: `${String(HOUR_COUNT * HOUR_PX)}px`,
                }}
              >
                <div className="cal-hour-gutter-col">
                  {Array.from({ length: HOUR_COUNT }, (_, i) => i + HOUR_START).map((hr) => (
                    <div
                      key={hr}
                      className="cal-hour-gutter-cell"
                      style={{ height: `${String(HOUR_PX)}px` }}
                    >
                      {new Date(2000, 0, 1, hr, 0).toLocaleTimeString([], {
                        hour: "numeric",
                      })}
                    </div>
                  ))}
                </div>
                {(span === "day" ? [anchor] : weekDays).map((d, idx) => {
                  const now = new Date();
                  const isToday = sameDay(d, now);
                  const nowMins = now.getHours() * 60 + now.getMinutes();
                  const showNow =
                    isToday && nowMins >= HOUR_START * 60 && nowMins < (HOUR_START + HOUR_COUNT) * 60;
                  const nowTop = ((nowMins - HOUR_START * 60) / 60) * HOUR_PX;
                  const timedOccs = occsForDay(d).filter((o) => !o.isAllDay);
                  return (
                    <div
                      key={idx}
                      className={`cal-day-canvas-col${isToday ? " today-col" : ""}`}
                    >
                      {Array.from({ length: HOUR_COUNT }, (_, i) => i + HOUR_START).map((hr) => (
                        <div
                          key={hr}
                          className="cal-hour-bg-slot"
                          style={{ height: `${String(HOUR_PX)}px` }}
                          onClick={() => openNewEvent(d, hr)}
                        />
                      ))}
                      {showNow && (
                        <div
                          className="cal-now-line"
                          style={{ top: `${String(nowTop)}px` }}
                          aria-hidden="true"
                        />
                      )}
                      {timedOccs.map((o) => {
                        const sd = new Date(Number(o.startUtc) * 1000);
                        const ed = new Date(Number(o.endUtc) * 1000);
                        const startMins = sd.getHours() * 60 + sd.getMinutes();
                        const rawEndMins = ed.getHours() * 60 + ed.getMinutes();
                        const endMins =
                          Number(o.endUtc) > Number(o.startUtc) && rawEndMins > startMins
                            ? rawEndMins
                            : startMins + 60;
                        const clampedStart = Math.max(HOUR_START * 60, Math.min((HOUR_START + HOUR_COUNT) * 60 - 30, startMins));
                        const clampedEnd = Math.min((HOUR_START + HOUR_COUNT) * 60, Math.max(clampedStart + 30, endMins));
                        const top = ((clampedStart - HOUR_START * 60) / 60) * HOUR_PX;
                        const height = Math.max(22, ((clampedEnd - clampedStart) / 60) * HOUR_PX - 2);
                        return (
                          <div
                            key={`${o.eventId}:${o.startUtc}`}
                            className="cal-event-block"
                            style={{
                              top: `${String(top)}px`,
                              height: `${String(height)}px`,
                              borderLeftColor: o.calendarColour,
                              background: `color-mix(in srgb, ${o.calendarColour} 20%, var(--bg-raised))`,
                            }}
                            onClick={(e) => {
                              e.stopPropagation();
                              openOccurrence(o);
                            }}
                          >
                            <span className="cal-ev-time">
                              {formatTimeShort(Number(o.startUtc))}
                            </span>
                            <strong>{o.summary}</strong>
                          </div>
                        );
                      })}
                    </div>
                  );
                })}
              </div>
            </div>
          </div>
        )}

        {span === "year" && (
          <div className="cal-year-grid">
            {Array.from({ length: 12 }, (_, m) => {
              const yr = anchor.getFullYear();
              const mDate = new Date(yr, m, 1);
              const firstDow = mDate.getDay();
              const daysInMonth = new Date(yr, m + 1, 0).getDate();
              const today = new Date();
              const count = visibleOccurrences.filter((o) => {
                const d = new Date(Number(o.startUtc) * 1000);
                return d.getFullYear() === yr && d.getMonth() === m;
              }).length;
              return (
                <div key={m} className="cal-year-card">
                  <button
                    type="button"
                    className="cal-year-month-btn"
                    onClick={() => {
                      setAnchor(mDate);
                      setSpan("month");
                    }}
                  >
                    <strong>{mDate.toLocaleDateString([], { month: "long" })}</strong>
                    {count > 0 && <span className="cal-year-count">{count}</span>}
                  </button>
                  <div className="cal-year-wdays" aria-hidden="true">
                    {["S", "M", "T", "W", "T", "F", "S"].map((w, i) => (
                      <span key={i}>{w}</span>
                    ))}
                  </div>
                  <div className="cal-year-days">
                    {Array.from({ length: firstDow }, (_, idx) => (
                      <span key={`blank-${idx}`} className="cal-year-blank" />
                    ))}
                    {Array.from({ length: daysInMonth }, (_, idx) => {
                      const dayNum = idx + 1;
                      const dayDate = new Date(yr, m, dayNum);
                      const isToday = sameDay(dayDate, today);
                      const ev = yearDayEvents.get(`${yr}-${m}-${dayNum}`);
                      return (
                        <button
                          key={dayNum}
                          type="button"
                          className={`cal-year-day${isToday ? " is-today" : ""}`}
                          title={ev ? ev.titles.join("\n") : undefined}
                          onClick={() => {
                            setAnchor(dayDate);
                            setSpan("day");
                          }}
                        >
                          <span className="cal-year-num">{dayNum}</span>
                          {ev && (
                            <span className="cal-year-dots" aria-hidden="true">
                              {ev.colours.map((col, ci) => (
                                <i
                                  key={ci}
                                  className="cal-year-dot"
                                  style={{ background: col }}
                                />
                              ))}
                            </span>
                          )}
                        </button>
                      );
                    })}
                  </div>
                </div>
              );
            })}
          </div>
        )}
        </div>

        {eventDraft && (
          <div
            className="cal-popover"
            role="dialog"
            aria-label="Event inspector"
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                setEventDraft(null);
              } else if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void commitEventDraft();
              }
            }}
          >
            <h3>{eventDraft.id === null ? "New Event" : "Edit Event"}</h3>
            {eventDraft.id === null && (
              <div className="cal-nl-inline">
                <input
                  type="text"
                  className="cal-nl-input"
                  aria-label="Quick event entry"
                  autoFocus
                  placeholder="Quick add: e.g. lunch with Sam Thu 1pm at Blue Bottle"
                  value={nlText}
                  onChange={(e) => setNlText(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && nlPreview) {
                      e.preventDefault();
                      e.stopPropagation();
                      void createFromNl().then(() => setEventDraft(null));
                    } else if (e.key === "Escape") {
                      e.stopPropagation();
                      if (nlText) {
                        setNlText("");
                        setNlPreview(null);
                      } else {
                        setEventDraft(null);
                      }
                    }
                  }}
                />
                {nlPreview && (
                  <div className="cal-chips">
                    <span className="cal-chip">{nlPreview.title}</span>
                    <span className="cal-chip">
                      {new Date(Number(nlPreview.startUtc) * 1000).toLocaleString([], {
                        month: "short",
                        day: "numeric",
                        hour: nlPreview.isAllDay ? undefined : "numeric",
                        minute: nlPreview.isAllDay ? undefined : "2-digit",
                      })}
                    </span>
                    {nlPreview.location && <span className="cal-chip">@ {nlPreview.location}</span>}
                    <button type="button" className="btn" onClick={applyNlPreview}>
                      Apply
                    </button>
                    <button
                      type="button"
                      className="btn primary"
                      onClick={() => void createFromNl().then(() => setEventDraft(null))}
                    >
                      Add
                    </button>
                  </div>
                )}
              </div>
            )}
            <label className="cal-f">
              <span>Calendar</span>
              <select
                disabled={eventDraft.readOnly}
                value={String(eventDraft.calendarId)}
                onChange={(e) =>
                  setEventDraft({ ...eventDraft, calendarId: Number(e.target.value) })
                }
              >
                {calendars
                  .filter((c) => !c.readOnly || Number(c.id) === eventDraft.calendarId)
                  .map((c) => (
                    <option key={String(c.id)} value={String(c.id)}>
                      {c.name}
                    </option>
                  ))}
              </select>
            </label>
            <label className="cal-f">
              <span>Title</span>
              <input
                type="text"
                autoFocus={eventDraft.id !== null}
                disabled={eventDraft.readOnly}
                value={eventDraft.summary}
                onChange={(e) => setEventDraft({ ...eventDraft, summary: e.target.value })}
              />
            </label>
            <label className="cal-f">
              <span>Start</span>
              <input
                type="datetime-local"
                disabled={eventDraft.readOnly}
                value={eventDraft.startLocal}
                onChange={(e) => setEventDraft({ ...eventDraft, startLocal: e.target.value })}
              />
            </label>
            <label className="cal-f">
              <span>End</span>
              <input
                type="datetime-local"
                disabled={eventDraft.readOnly}
                value={eventDraft.endLocal}
                onChange={(e) => setEventDraft({ ...eventDraft, endLocal: e.target.value })}
              />
            </label>
            <label className="cal-f">
              <span>Location</span>
              <input
                type="text"
                disabled={eventDraft.readOnly}
                value={eventDraft.location}
                onChange={(e) => setEventDraft({ ...eventDraft, location: e.target.value })}
              />
            </label>
            <label className="cal-f">
              <span>Recurrence (RRULE)</span>
              <input
                type="text"
                disabled={eventDraft.readOnly}
                placeholder="e.g. FREQ=WEEKLY;BYDAY=MO"
                value={eventDraft.rrule}
                onChange={(e) => setEventDraft({ ...eventDraft, rrule: e.target.value })}
              />
            </label>
            <label className="cal-vip-chk">
              <input
                type="checkbox"
                disabled={eventDraft.readOnly}
                checked={eventDraft.isAllDay}
                onChange={(e) => setEventDraft({ ...eventDraft, isAllDay: e.target.checked })}
              />
              All-day event
            </label>
            <div className="cal-form-actions">
              {!eventDraft.readOnly && (
                <button type="button" className="btn" onClick={() => void commitEventDraft()}>
                  Save
                </button>
              )}
              {!eventDraft.readOnly && eventDraft.id !== null && (
                <button
                  type="button"
                  className="btn danger"
                  onClick={() => void removeEventDraft()}
                >
                  Delete
                </button>
              )}
              <button type="button" className="btn" onClick={() => setEventDraft(null)}>
                Close
              </button>
            </div>
          </div>
        )}
      </main>
    </div>
  );
}
