import type { Message } from "./types";

/** Anchored to the current day so the list reads the same whenever it is
 *  opened, while still going through the real formatter rather than carrying
 *  pre-rendered strings. */
const at = (daysAgo: number, h: number, min: number): number => {
  const d = new Date();
  d.setDate(d.getDate() - daysAgo);
  d.setHours(h, min, 0, 0);
  return d.getTime();
};

const me: Message["to"][number] = { name: "me", addr: "lucas@me.com" };

export const MESSAGES: readonly Message[] = [
  {
    id: 0,
    from: { name: "Alex Rivera", addr: "ar@me.com" },
    initials: "AR",
    ts: at(0, 14, 14),
    unread: true,
    thread: 3,
    subject: "Re: Q3 planning deck",
    preview: "Thanks — I moved the section on retention up front so it reads first.",
    to: [me, { name: "Łukasz Śmigiel", addr: "lukasz.s@me.com" }],
    cc: [{ name: "Dana Whitfield", addr: "dana@example.org" }],
    security: "No signature",
    date: "Today at 2:14 PM",
    body:
      "Thanks — I moved the section on retention up front so it reads first. " +
      "The old ordering buried the only number anyone actually asks about.",
  },
  {
    id: 1,
    from: { name: "Łukasz Śmigiel", addr: "lukasz.s@me.com" },
    initials: "ŁŚ",
    ts: at(0, 11, 2),
    unread: true,
    flagged: true,
    subject: "Availability next week",
    preview: "Tuesday or Thursday both work for me, slight preference for Thursday.",
    to: [me],
    date: "Today at 11:02 AM",
    body: "Tuesday or Thursday both work for me, slight preference for Thursday.",
  },
  {
    id: 2,
    from: { name: "billing@example.com", addr: "billing@example.com" },
    initials: "B",
    ts: at(3, 9, 30),
    unread: false,
    subject: "Invoice INV-4821",
    preview: "Your invoice is attached. Payment is due within 30 days of receipt.",
    to: [me],
    date: "Monday at 9:41 AM",
    files: [
      { name: "INV-4821.pdf", size: "84 KB" },
      { name: "terms.txt", size: "3 KB" },
    ],
    body: "Your invoice is attached. Payment is due within 30 days of receipt.",
  },
  {
    id: 3,
    from: { name: "Alex Rivera", addr: "ar@me.com" },
    initials: "AR",
    ts: at(0, 9, 5),
    unread: false,
    parent: 0,
    subject: "Re: Q3 planning deck",
    preview: "Draft attached — the retention section is still where it was.",
    to: [me],
    date: "Today at 9:05 AM",
    body: "Draft attached. The retention section is still where it was.",
  },
  {
    id: 4,
    from: { name: "me", addr: "lucas@me.com" },
    initials: "ME",
    ts: at(1, 17, 40),
    unread: false,
    parent: 0,
    subject: "Q3 planning deck",
    preview: "Started the deck. Nothing controversial yet.",
    to: [{ name: "Alex Rivera", addr: "ar@me.com" }],
    date: "Yesterday at 5:40 PM",
    body: "Started the deck. Nothing controversial yet.",
  },
];
