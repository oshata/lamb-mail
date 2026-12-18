import type { LayoutMode, SortKey } from "../lib/types";
import type { Query } from "../lib/query";

export interface CheckResult {
  readonly name: string;
  readonly required: boolean;
  readonly passed: boolean;
  readonly detail: string;
}

/**
 * The handles the self-test needs to drive the app.
 *
 * These exist because several checks assert that state CHANGES something —
 * a layout mode that renders identically to another is not a layout mode. Each
 * returns a promise that settles after React has re-rendered: a probe that
 * mutates state and reads the DOM synchronously sees the previous render, which
 * produced a convincing "nothing works" during the port.
 */
export interface Controls {
  setLayout(mode: LayoutMode): Promise<void>;
  setSidebar(on: boolean): Promise<void>;
  setAddresses(on: boolean): Promise<void>;
  setMenubar(on: boolean): Promise<void>;
  setTheme(mode: "light" | "dark" | "oled"): Promise<void>;
  setQuery(q: string | Query): Promise<void>;
  setSort(k: SortKey): Promise<void>;
  setGrouped(on: boolean): Promise<void>;
  setSelection(ids: readonly number[]): Promise<void>;
  toggleThread(id: number): Promise<void>;
  toggleDisclosure(label: string): Promise<void>;
  toggleSection(account: string): Promise<void>;
  setHeaderOpen(on: boolean): Promise<void>;
  setSortbar(on: boolean): Promise<void>;
  snapshot(): AppSnapshot;
}

export interface AppSnapshot {
  readonly layout: LayoutMode;
  readonly sidebar: boolean;
  readonly addresses: boolean;
  readonly menubar: boolean;
  readonly theme: "light" | "dark" | "oled";
  readonly query: Query;
  readonly sort: SortKey;
  readonly grouped: boolean;
  readonly selection: readonly number[];
  readonly headerOpen: boolean;
  readonly sortbar: boolean;
}
