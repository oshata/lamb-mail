/**
 * Icons are inline SVG, never a glyph font (03 §3.3).
 *
 * A missing icon font renders as tofu rather than degrading, and an AppImage
 * cannot assume host fonts — that is not hypothetical, it is what the first
 * spike screenshot showed.
 */
const PATHS = {
  sidebar: "M2.5 3.5h11v9h-11zM6.5 3.5v9",
  inbox: "M2.5 9.5h3l1 2h3l1-2h3M2.5 9.5l1.6-6h7.8l1.6 6v3h-11z",
  star: "M8 2.6l1.7 3.5 3.8.5-2.8 2.7.7 3.8L8 11.3l-3.4 1.8.7-3.8L2.5 6.6l3.8-.5z",
  flag: "M4 13.5v-11M4 3.2h8l-1.6 2.6L12 8.4H4",
  envelope: "M2.5 4.5h11v7h-11zM2.5 5l5.5 4 5.5-4",
  clock: "M8 3.2a4.8 4.8 0 100 9.6 4.8 4.8 0 000-9.6zM8 5.6v2.9l2 1.2",
  compose: "M12.6 2.9l1.5 1.5-8 8-2.3.8.8-2.3zM2.5 13.5h11",
  reply: "M6 4.5L2.5 7.7 6 10.9M2.9 7.7h5.4a4.2 4.2 0 014.2 4.2v.6",
  forward: "M10 4.5l3.5 3.2L10 10.9M13.1 7.7H7.7a4.2 4.2 0 00-4.2 4.2v.6",
  archive: "M2 3.5h12v2.5H2zM3 6v7.5h10V6M6.3 8.6h3.4",
  trash: "M3 4.6h10M6.4 4.6V3h3.2v1.6M4.3 4.6l.7 8.9h6l.7-8.9M6.7 7v4M9.3 7v4",
  search: "M7.2 2.8a4.4 4.4 0 100 8.8 4.4 4.4 0 000-8.8zM10.5 10.5l3 3",
  gear:
    "M8 5.9a2.1 2.1 0 100 4.2 2.1 2.1 0 000-4.2zM8 1.9l.8 1.7 1.9-.4.5 1.8 1.8.5-.4 1.9 1.7.8" +
    "-1.7.8.4 1.9-1.8.5-.5 1.8-1.9-.4L8 14.1l-.8-1.7-1.9.4-.5-1.8-1.8-.5.4-1.9L1.7 8l1.7-.8" +
    "-.4-1.9 1.8-.5.5-1.8 1.9.4z",
  paperclip: "M11.4 7.3l-4.2 4.2a2.3 2.3 0 01-3.3-3.3l4.6-4.6a1.5 1.5 0 012.2 2.2l-4.6 4.6a.7.7 0 01-1-1l4.2-4.2",
  chevron: "M6 4.5L9.5 8 6 11.5",
  close: "M4 4l8 8M12 4l-8 8",
  minimise: "M3.6 5.8L8 10.2l4.4-4.4",
  maximise: "M3.6 10.2L8 5.8l4.4 4.4",
  calendar: "M2.5 4h11v9.5h-11zM2.5 6.8h11M5.5 2.5v2.5M10.5 2.5v2.5",
  contacts: "M8 7.5a2.3 2.3 0 100-4.6 2.3 2.3 0 000 4.6zM3.2 13.5a4.8 4.8 0 019.6 0",
  sparkles: "M8 2.2l1.1 3.4L12.5 6.7 9.1 7.8 8 11.2 6.9 7.8 3.5 6.7 6.9 5.6zM12.5 10.5l.6 1.5 1.4.6-1.4.6-.6 1.4-.6-1.4-1.4-.6 1.4-.6z",
  download: "M8 2.5v8M5 7.5l3 3 3-3M2.8 11.8v1.5h10.4v-1.5",
  refresh: "M13 8a5 5 0 11-1.3-3.4M13 2.8v2.7h-2.7",
  phone: "M4.2 2.8h2.3l.9 2.4-1.3 1a8 8 0 003.7 3.7l1-1.3 2.4.9v2.3a1.3 1.3 0 01-1.4 1.3A9.5 9.5 0 012.9 4.2 1.3 1.3 0 014.2 2.8z",
  sent: "M2.4 7.8l11.2-5-3.2 10.8-2.8-3.6-5.2-2.2zM13.6 2.8L7.6 10",
  drafts: "M3.2 2.5h6.6l3 3v8H3.2zM9.8 2.5v3h3M5.5 8h5M5.5 10.6h3.4",
  junk: "M5.5 2.5h5l3 3v5l-3 3h-5l-3-3v-5zM8 5.4v3.2M8 10.7h.01",
  folder: "M2.2 4.2h4.2l1.4 1.5h6v7.3H2.2z",
  smile: "M8 2.2a5.8 5.8 0 100 11.6 5.8 5.8 0 000-11.6zM6 6.7h.01M10 6.7h.01M5.6 9.6a2.8 2.8 0 004.8 0",
  sliders: "M2.5 4.5h11M2.5 8h11M2.5 11.5h11M5.5 3.1v2.8M10.5 6.6v2.8M7 10.1v2.8",
  link: "M6.6 9.4l2.8-2.8M5.2 7.2L3.6 8.8a2.3 2.3 0 003.3 3.3l1.6-1.6M10.8 8.8l1.6-1.6a2.3 2.3 0 00-3.3-3.3L7.5 5.5",
  listBulleted: "M5.5 4.5h8M5.5 8h8M5.5 11.5h8M2.8 4.5h.01M2.8 8h.01M2.8 11.5h.01",
  listNumbered: "M6 4.5h7.5M6 8h7.5M6 11.5h7.5M2.6 4.5h1.2M2.6 8h1.2M2.6 11.5h1.2",
} as const;

export type IconName = keyof typeof PATHS;

export function Icon({ name, size = 16 }: { name: IconName; size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.3}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d={PATHS[name]} />
    </svg>
  );
}
