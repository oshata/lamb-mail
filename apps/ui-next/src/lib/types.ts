/** A named party on a message. Display name and address are separate fields
 *  because the whole point of showing addresses (§6) is that the two can
 *  disagree — a convincing display name is the cheapest part of a phishing
 *  message. */
export interface Party {
  readonly name: string;
  readonly addr: string;
}

export interface Attachment {
  readonly name: string;
  readonly size: string;
}

export interface Message {
  readonly id: number;
  readonly from: Party;
  readonly initials: string;
  readonly ts: number;
  readonly subject: string;
  readonly preview: string;
  readonly to: readonly Party[];
  readonly cc?: readonly Party[];
  readonly date: string;
  readonly body: string;
  readonly unread: boolean;
  readonly flagged?: boolean;
  readonly files?: readonly Attachment[];
  /** Thread size when this row stands for a conversation (§5). */
  readonly thread?: number;
  /** Set on replies; they render under their parent when grouping is on. */
  readonly parent?: number;
  /**
   * How many messages this row stands for, when the STORE collapsed it —
   * 03 §5's count chevron.
   *
   * ⚠ Optional, and absent is not 1. A flat row has not been counted at all,
   * and printing "1" on it would claim we looked. Only rows from
   * `list_threads` carry this.
   */
  readonly threadCount?: number;
  readonly security?: string;
}

export type ViewMode = "light" | "dark" | "oled";
export type LayoutMode = "classic" | "wide" | "list";
export type SortKey = "date" | "from" | "subject";

export interface Settings {
  readonly appearance: "light" | "dark" | "system";
  readonly variant: "dark" | "oled";
  readonly menubar: boolean;
  readonly layout: LayoutMode;
  readonly addresses: boolean;
  readonly sidebar: boolean;
}
