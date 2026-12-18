import { useCallback, useEffect, useMemo, useState } from "react";
import type { CalendarInfo } from "../ipc/CalendarInfo";
import type { ContactInfo } from "../ipc/ContactInfo";
import type { EventOccurrence } from "../ipc/EventOccurrence";
import type { ParsedEventPreview } from "../ipc/ParsedEventPreview";
import {
  deleteCalendarEvent,
  deleteContactEntry,
  loadCalendars,
  loadContacts,
  loadOccurrences,
  parseNaturalEventText,
  saveCalendarEvent,
  saveContactEntry,
  setCalendarVisible,
} from "../lib/store";
import { Icon } from "./Icon";

type ViewSpan = "day" | "week" | "month" | "year";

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

interface ContactDraft {
  id: number | null;
  displayName: string;
  email: string;
  phone: string;
  organization: string;
  birthday: string;
  isVip: boolean;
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

function computeWindow(anchor: Date, span: ViewSpan): { start: Date; end: Date } {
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
  initialRailTab = "calendars",
}: {
  readonly initialRailTab?: "calendars" | "contacts";
} = {}) {
  const [span, setSpan] = useState<ViewSpan>("month");
  const [anchor, setAnchor] = useState<Date>(() => startOfDay(new Date()));
  const [calendars, setCalendars] = useState<readonly CalendarInfo[]>([]);
  const [occurrences, setOccurrences] = useState<readonly EventOccurrence[]>([]);
  const [contacts, setContacts] = useState<readonly ContactInfo[]>([]);
  const [railTab, setRailTab] = useState<"calendars" | "contacts">(initialRailTab);
  useEffect(() => {
    setRailTab(initialRailTab);
  }, [initialRailTab]);
  const [nlText, setNlText] = useState("");
  const [nlPreview, setNlPreview] = useState<ParsedEventPreview | null>(null);
  const [eventDraft, setEventDraft] = useState<EventDraft | null>(null);
  const [contactDraft, setContactDraft] = useState<ContactDraft | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);

  const win = useMemo(() => computeWindow(anchor, span), [anchor, span]);

  const reload = useCallback(async () => {
    const startSec = Math.floor(win.start.getTime() / 1000);
    const endSec = Math.floor(win.end.getTime() / 1000);
    const [cals, occs, cts] = await Promise.all([
      loadCalendars(),
      loadOccurrences(startSec, endSec),
      loadContacts(),
    ]);
    if (cals) setCalendars(cals);
    if (occs) setOccurrences(occs);
    if (cts) setContacts(cts);
  }, [win]);

  useEffect(() => {
    void reload();
  }, [reload]);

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
        const c = contacts.find((x) => Number(x.id) === Number(occ.contactId));
        if (c) {
          setRailTab("contacts");
          setContactDraft({
            id: Number(c.id),
            displayName: c.displayName,
            email: c.emails[0] ?? "",
            phone: c.phones[0] ?? "",
            organization: c.organization ?? "",
            birthday: c.birthday ?? "",
            isVip: c.isVip,
          });
        }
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
    [contacts],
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

  const commitContactDraft = useCallback(async () => {
    if (!contactDraft) return;
    setStatusError(null);
    try {
      await saveContactEntry({
        id: contactDraft.id,
        displayName: contactDraft.displayName,
        givenName: null,
        familyName: null,
        organization: contactDraft.organization.trim() || null,
        title: null,
        birthday: contactDraft.birthday.trim() || null,
        isVip: contactDraft.isVip,
        emails: contactDraft.email.trim() ? [contactDraft.email.trim()] : [],
        phones: contactDraft.phone.trim() ? [contactDraft.phone.trim()] : [],
      });
      setContactDraft(null);
      await reload();
    } catch (e) {
      setStatusError(String(e));
    }
  }, [contactDraft, reload]);

  const stepPeriod = (dir: -1 | 1) => {
    if (span === "day") setAnchor((d) => addDays(d, dir));
    else if (span === "week") setAnchor((d) => addDays(d, dir * 7));
    else if (span === "month")
      setAnchor((d) => new Date(d.getFullYear(), d.getMonth() + dir, 1));
    else setAnchor((d) => new Date(d.getFullYear() + dir, d.getMonth(), 1));
  };

  const monthDays = useMemo(() => {
    const first = new Date(anchor.getFullYear(), anchor.getMonth(), 1);
    const gridStart = addDays(first, -first.getDay());
    return Array.from({ length: 42 }, (_, i) => addDays(gridStart, i));
  }, [anchor]);

  const occsForDay = useCallback(
    (day: Date) => {
      const dStart = Math.floor(startOfDay(day).getTime() / 1000);
      const dEnd = Math.floor(addDays(startOfDay(day), 1).getTime() / 1000);
      return occurrences.filter(
        (o) => Number(o.startUtc) < dEnd && Number(o.endUtc) > dStart,
      );
    },
    [occurrences],
  );

  const weekDays = useMemo(() => {
    const dow = anchor.getDay();
    const start = addDays(startOfDay(anchor), -dow);
    return Array.from({ length: 7 }, (_, i) => addDays(start, i));
  }, [anchor]);

  const headingLabel = useMemo(() => {
    if (span === "year") return String(anchor.getFullYear());
    if (span === "day") {
      return anchor.toLocaleDateString([], { weekday: "short", month: "short", day: "numeric", year: "numeric" });
    }
    return anchor.toLocaleDateString([], { month: "long", year: "numeric" });
  }, [anchor, span]);

  return (
    <div className="cal-shell">
      <aside className="cal-rail">
        <div className="cal-rail-tabs">
          <button
            type="button"
            className={`cal-tab${railTab === "calendars" ? " active" : ""}`}
            onClick={() => setRailTab("calendars")}
          >
            <Icon name="calendar" size={14} /> Calendars
          </button>
          <button
            type="button"
            className={`cal-tab${railTab === "contacts" ? " active" : ""}`}
            onClick={() => setRailTab("contacts")}
          >
            <Icon name="contacts" size={14} /> Contacts
          </button>
        </div>

        {railTab === "calendars" ? (
          <>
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
              <div className="s-label">Calendars</div>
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
          </>
        ) : (
          <div className="cal-contacts">
            <div className="cal-contacts-head">
              <span className="s-label">Contacts ({contacts.length})</span>
              <button
                type="button"
                className="btn"
                onClick={() =>
                  setContactDraft({
                    id: null,
                    displayName: "",
                    email: "",
                    phone: "",
                    organization: "",
                    birthday: "",
                    isVip: false,
                  })
                }
              >
                + New
              </button>
            </div>
            {contactDraft && (
              <div className="cal-contact-form">
                <input
                  type="text"
                  placeholder="Full name"
                  value={contactDraft.displayName}
                  onChange={(e) =>
                    setContactDraft({ ...contactDraft, displayName: e.target.value })
                  }
                />
                <input
                  type="email"
                  placeholder="Email"
                  value={contactDraft.email}
                  onChange={(e) => setContactDraft({ ...contactDraft, email: e.target.value })}
                />
                <input
                  type="text"
                  placeholder="Organization"
                  value={contactDraft.organization}
                  onChange={(e) =>
                    setContactDraft({ ...contactDraft, organization: e.target.value })
                  }
                />
                <input
                  type="text"
                  placeholder="Birthday (YYYY-MM-DD or --MM-DD)"
                  value={contactDraft.birthday}
                  onChange={(e) =>
                    setContactDraft({ ...contactDraft, birthday: e.target.value })
                  }
                />
                <label className="cal-vip-chk">
                  <input
                    type="checkbox"
                    checked={contactDraft.isVip}
                    onChange={(e) =>
                      setContactDraft({ ...contactDraft, isVip: e.target.checked })
                    }
                  />
                  VIP
                </label>
                <div className="cal-form-actions">
                  <button type="button" className="btn" onClick={() => void commitContactDraft()}>
                    Save
                  </button>
                  {contactDraft.id !== null && (
                    <button
                      type="button"
                      className="btn danger"
                      onClick={() => {
                        void deleteContactEntry(contactDraft.id!).then(() => {
                          setContactDraft(null);
                          void reload();
                        });
                      }}
                    >
                      Delete
                    </button>
                  )}
                  <button type="button" className="btn" onClick={() => setContactDraft(null)}>
                    Cancel
                  </button>
                </div>
              </div>
            )}
            <ul className="cal-contact-list">
              {contacts.map((c) => (
                <li
                  key={String(c.id)}
                  className="cal-contact-row"
                  onClick={() =>
                    setContactDraft({
                      id: Number(c.id),
                      displayName: c.displayName,
                      email: c.emails[0] ?? "",
                      phone: c.phones[0] ?? "",
                      organization: c.organization ?? "",
                      birthday: c.birthday ?? "",
                      isVip: c.isVip,
                    })
                  }
                >
                  <strong>
                    {c.displayName} {c.isVip ? "★" : ""}
                  </strong>
                  <span>{c.emails[0] ?? "No email"}</span>
                </li>
              ))}
            </ul>
          </div>
        )}
      </aside>

      <main className="cal-main">
        <div className="cal-header-bar">
          <div className="cal-top">
            <div className="cal-nav">
              <button
                type="button"
                className="btn"
                aria-label="Previous period"
                onClick={() => stepPeriod(-1)}
              >
                ◀
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => setAnchor(startOfDay(new Date()))}
              >
                Today
              </button>
              <button
                type="button"
                className="btn"
                aria-label="Next period"
                onClick={() => stepPeriod(1)}
              >
                ▶
              </button>
              <h2 className="cal-heading">{headingLabel}</h2>
            </div>

            <div className="cal-actions">
              <div className="cal-views" role="tablist" aria-label="Calendar span">
                {(["day", "week", "month", "year"] as const).map((v) => (
                  <button
                    key={v}
                    type="button"
                    role="tab"
                    aria-selected={span === v}
                    className={`cal-view-btn${span === v ? " active" : ""}`}
                    onClick={() => setSpan(v)}
                  >
                    {v[0]?.toUpperCase() + v.slice(1)}
                  </button>
                ))}
              </div>
              <button type="button" className="btn primary" onClick={() => openNewEvent()}>
                + New Event
              </button>
            </div>
          </div>

          <div className="cal-nl">
            <input
              type="text"
              className="cal-nl-input"
              aria-label="Quick event entry"
              placeholder="Quick add: e.g. lunch with Sam Thursday 1pm at Blue Bottle"
              value={nlText}
              onChange={(e) => setNlText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && nlPreview) {
                  e.preventDefault();
                  void createFromNl();
                } else if (e.key === "Escape") {
                  setNlText("");
                  setNlPreview(null);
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
                {nlPreview.rrule && <span className="cal-chip">{nlPreview.rrule}</span>}
                {nlPreview.attendees.length > 0 && (
                  <span className="cal-chip">{nlPreview.attendees.join(", ")}</span>
                )}
                <button type="button" className="btn" onClick={() => void createFromNl()}>
                  Add Event
                </button>
              </div>
            )}
          </div>
        </div>

        <div className="cal-content-area">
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
              {Array.from({ length: 15 }, (_, i) => i + 7).map((hr) => {
                const now = new Date();
                const nowHr = now.getHours();
                const nowPct = (now.getMinutes() / 60) * 100;
                const hrLabel = new Date(2000, 0, 1, hr, 0).toLocaleTimeString([], {
                  hour: "numeric",
                });
                return (
                  <div
                    key={hr}
                    className="cal-hour-row"
                    style={{
                      gridTemplateColumns: `58px repeat(${span === "day" ? 1 : 7}, minmax(0, 1fr))`,
                    }}
                  >
                    <div className="cal-hour-gutter">{hrLabel}</div>
                    {(span === "day" ? [anchor] : weekDays).map((d, idx) => {
                      const isTodayHr = sameDay(d, now) && nowHr === hr;
                      const slotOccs = occsForDay(d).filter((o) => {
                        if (o.isAllDay) return false;
                        const h = new Date(Number(o.startUtc) * 1000).getHours();
                        if (hr === 7) return h <= 7;
                        if (hr === 21) return h >= 21;
                        return h === hr;
                      });
                      return (
                        <div
                          key={idx}
                          className={`cal-hour-slot${sameDay(d, now) ? " today-col" : ""}`}
                          onClick={() => openNewEvent(d, hr)}
                        >
                          {isTodayHr && (
                            <div
                              className="cal-now-line"
                              style={{ top: `${String(nowPct)}%` }}
                              aria-hidden="true"
                            />
                          )}
                          {slotOccs.map((o) => (
                            <div
                              key={`${o.eventId}:${o.startUtc}`}
                              className="cal-ev-pill"
                              style={{ borderLeftColor: o.calendarColour }}
                              onClick={(e) => {
                                e.stopPropagation();
                                openOccurrence(o);
                              }}
                            >
                              <span className="cal-ev-time">
                                {formatTimeShort(Number(o.startUtc))}
                              </span>{" "}
                              <strong>{o.summary}</strong>
                            </div>
                          ))}
                        </div>
                      );
                    })}
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {span === "year" && (
          <div className="cal-year-grid">
            {Array.from({ length: 12 }, (_, m) => {
              const mDate = new Date(anchor.getFullYear(), m, 1);
              const count = occurrences.filter((o) => {
                const d = new Date(Number(o.startUtc) * 1000);
                return d.getFullYear() === anchor.getFullYear() && d.getMonth() === m;
              }).length;
              return (
                <button
                  key={m}
                  type="button"
                  className="cal-year-card"
                  onClick={() => {
                    setAnchor(mDate);
                    setSpan("month");
                  }}
                >
                  <strong>{mDate.toLocaleDateString([], { month: "long" })}</strong>
                  <span>{count} events</span>
                </button>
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
            <label className="cal-f">
              <span>Title</span>
              <input
                type="text"
                autoFocus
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
