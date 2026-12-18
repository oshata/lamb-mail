import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ContactInfo } from "../ipc/ContactInfo";
import {
  deleteContactEntry,
  exportContactsVcard,
  importContactsVcard,
  loadContacts,
  saveContactEntry,
} from "../lib/store";
import { Icon } from "./Icon";

interface Draft {
  id: number | null;
  displayName: string;
  givenName: string;
  familyName: string;
  organization: string;
  title: string;
  email: string;
  phone: string;
  birthday: string;
  isVip: boolean;
}

function emptyDraft(): Draft {
  return {
    id: null,
    displayName: "",
    givenName: "",
    familyName: "",
    organization: "",
    title: "",
    email: "",
    phone: "",
    birthday: "",
    isVip: false,
  };
}

function draftFromContact(c: ContactInfo): Draft {
  return {
    id: Number(c.id),
    displayName: c.displayName,
    givenName: c.givenName ?? "",
    familyName: c.familyName ?? "",
    organization: c.organization ?? "",
    title: c.title ?? "",
    email: c.emails.join(", "),
    phone: c.phones.join(", "),
    birthday: c.birthday ?? "",
    isVip: c.isVip,
  };
}

function initialsOf(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return "?";
  if (parts.length === 1) return parts[0]!.slice(0, 2).toUpperCase();
  return `${parts[0]![0] ?? ""}${parts[parts.length - 1]![0] ?? ""}`.toUpperCase();
}

export function ContactsView({
  onComposeTo,
  onOpenSync,
  refreshTick,
}: {
  readonly onComposeTo: (email: string) => void;
  readonly onOpenSync?: () => void;
  readonly refreshTick?: number;
}) {
  const [contacts, setContacts] = useState<readonly ContactInfo[]>([]);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<"all" | "vip">("all");
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState<Draft>(emptyDraft);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [statusInfo, setStatusInfo] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const vcardInputRef = useRef<HTMLInputElement | null>(null);

  const reload = useCallback(async () => {
    const list = await loadContacts();
    if (list) {
      setContacts(list);
      setSelectedId((prev) => {
        if (prev !== null && list.some((c) => Number(c.id) === prev)) return prev;
        return list[0] ? Number(list[0].id) : null;
      });
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload, refreshTick]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return contacts.filter((c) => {
      if (filter === "vip" && !c.isVip) return false;
      if (!q) return true;
      const hay = [
        c.displayName,
        c.organization ?? "",
        c.title ?? "",
        ...c.emails,
        ...c.phones,
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(q);
    });
  }, [contacts, query, filter]);

  const selected = useMemo(
    () => contacts.find((c) => Number(c.id) === selectedId) ?? null,
    [contacts, selectedId],
  );

  const startNew = () => {
    setDraft(emptyDraft());
    setEditing(true);
    setStatusError(null);
  };

  const startEdit = (c: ContactInfo) => {
    setDraft(draftFromContact(c));
    setEditing(true);
    setStatusError(null);
  };

  const save = async () => {
    const name = draft.displayName.trim();
    if (!name) {
      setStatusError("Display name is required.");
      return;
    }
    const splitCsv = (s: string) =>
      s
        .split(",")
        .map((x) => x.trim())
        .filter(Boolean);
    setBusy(true);
    setStatusError(null);
    try {
      const saved = await saveContactEntry({
        id: draft.id,
        displayName: name,
        givenName: draft.givenName.trim() || null,
        familyName: draft.familyName.trim() || null,
        organization: draft.organization.trim() || null,
        title: draft.title.trim() || null,
        birthday: draft.birthday.trim() || null,
        isVip: draft.isVip,
        emails: splitCsv(draft.email),
        phones: splitCsv(draft.phone),
      });
      await reload();
      setSelectedId(Number(saved.id));
      setEditing(false);
    } catch (e) {
      setStatusError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const removeSelected = async () => {
    if (!selected) return;
    setBusy(true);
    setStatusError(null);
    try {
      await deleteContactEntry(Number(selected.id));
      setEditing(false);
      await reload();
    } catch (e) {
      setStatusError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const toggleVipQuick = async (c: ContactInfo) => {
    try {
      await saveContactEntry({
        id: Number(c.id),
        displayName: c.displayName,
        givenName: c.givenName,
        familyName: c.familyName,
        organization: c.organization,
        title: c.title,
        birthday: c.birthday,
        isVip: !c.isVip,
        emails: c.emails,
        phones: c.phones,
      });
      await reload();
    } catch (e) {
      setStatusError(String(e));
    }
  };

  return (
    <div className="contacts-shell">
      <aside className="contacts-rail">
        <div className="contacts-rail-top">
          <div className="contacts-rail-hdr">
            <span>Contacts</span>
            <div className="contacts-hdr-btns">
              {onOpenSync && (
                <button type="button" className="btn" onClick={onOpenSync}>
                  Sync
                </button>
              )}
              <button type="button" className="btn" onClick={startNew}>
                + New
              </button>
            </div>
          </div>
          <div className="contacts-search">
            <Icon name="search" size={13} />
            <input
              type="search"
              placeholder="Search contacts…"
              aria-label="Search contacts"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
          <div className="cal-rail-tabs" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={filter === "all"}
              className={`cal-rail-tab${filter === "all" ? " active" : ""}`}
              onClick={() => setFilter("all")}
            >
              All ({contacts.length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={filter === "vip"}
              className={`cal-rail-tab${filter === "vip" ? " active" : ""}`}
              onClick={() => setFilter("vip")}
            >
              VIP ({contacts.filter((c) => c.isVip).length})
            </button>
          </div>
        </div>

        <div className="contacts-list" role="listbox" aria-label="Contacts list">
          {filtered.length === 0 ? (
            <div className="contacts-empty-rail">
              {contacts.length === 0 ? "No contacts yet." : "No matching contacts."}
            </div>
          ) : (
            filtered.map((c) => {
              const id = Number(c.id);
              const active = id === selectedId && !editing;
              return (
                <button
                  key={id}
                  type="button"
                  role="option"
                  aria-selected={active}
                  className={`contacts-row${active ? " active" : ""}`}
                  onClick={() => {
                    setSelectedId(id);
                    setEditing(false);
                    setStatusError(null);
                  }}
                >
                  <span className="contact-avatar-sm">{initialsOf(c.displayName)}</span>
                  <span className="contacts-row-meta">
                    <span className="contacts-row-name">
                      {c.displayName}
                      {c.isVip ? " ★" : ""}
                    </span>
                    <span className="contacts-row-sub">
                      {c.emails[0] ?? c.organization ?? c.phones[0] ?? "No email"}
                    </span>
                  </span>
                </button>
              );
            })
          )}
        </div>

        <div className="contacts-rail-foot">
          <input
            ref={vcardInputRef}
            type="file"
            accept=".vcf,.vcard,text/vcard"
            style={{ display: "none" }}
            onChange={(e) => {
              const f = e.target.files?.[0];
              e.target.value = "";
              if (!f) return;
              setStatusError(null);
              setStatusInfo(null);
              void f
                .text()
                .then((txt) => importContactsVcard(txt))
                .then(async (n) => {
                  setStatusInfo(`Imported ${String(n)} contact(s).`);
                  await reload();
                })
                .catch((err) => setStatusError(String(err)));
            }}
          />
          <button
            type="button"
            className="btn"
            onClick={() => vcardInputRef.current?.click()}
          >
            Import vCard
          </button>
          <button
            type="button"
            className="btn"
            disabled={contacts.length === 0}
            onClick={() => {
              setStatusError(null);
              setStatusInfo(null);
              void exportContactsVcard()
                .then((vc) => {
                  const blob = new Blob([vc], { type: "text/vcard;charset=utf-8" });
                  const url = URL.createObjectURL(blob);
                  const a = document.createElement("a");
                  a.href = url;
                  a.download = "lamb-mail-contacts.vcf";
                  a.click();
                  URL.revokeObjectURL(url);
                  setStatusInfo(`Exported ${String(contacts.length)} contact(s).`);
                })
                .catch((err) => setStatusError(String(err)));
            }}
          >
            Export vCard
          </button>
        </div>
        {statusInfo && (
          <div className="contacts-rail-note" role="status">
            {statusInfo}
          </div>
        )}
      </aside>

      <main className="contacts-main">
        {statusError && (
          <div className="cal-err" role="alert">
            <span>{statusError}</span>
            <button type="button" onClick={() => setStatusError(null)}>
              ×
            </button>
          </div>
        )}

        {editing ? (
          <div className="contact-card">
            <div className="contact-card-hdr">
              <h2>{draft.id === null ? "New Contact" : "Edit Contact"}</h2>
              <div className="contact-card-actions">
                <button type="button" className="btn" onClick={() => setEditing(false)}>
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy}
                  onClick={() => void save()}
                >
                  Save
                </button>
              </div>
            </div>
            <div className="contact-form-grid">
              <label className="cal-f">
                <span>Display name</span>
                <input
                  type="text"
                  autoFocus
                  value={draft.displayName}
                  onChange={(e) => setDraft({ ...draft, displayName: e.target.value })}
                />
              </label>
              <label className="cal-f">
                <span>Organization</span>
                <input
                  type="text"
                  value={draft.organization}
                  onChange={(e) => setDraft({ ...draft, organization: e.target.value })}
                />
              </label>
              <label className="cal-f">
                <span>First name</span>
                <input
                  type="text"
                  value={draft.givenName}
                  onChange={(e) => setDraft({ ...draft, givenName: e.target.value })}
                />
              </label>
              <label className="cal-f">
                <span>Last name</span>
                <input
                  type="text"
                  value={draft.familyName}
                  onChange={(e) => setDraft({ ...draft, familyName: e.target.value })}
                />
              </label>
              <label className="cal-f">
                <span>Title</span>
                <input
                  type="text"
                  value={draft.title}
                  onChange={(e) => setDraft({ ...draft, title: e.target.value })}
                />
              </label>
              <label className="cal-f">
                <span>Birthday</span>
                <input
                  type="date"
                  value={draft.birthday}
                  onChange={(e) => setDraft({ ...draft, birthday: e.target.value })}
                />
              </label>
              <label className="cal-f contact-span-2">
                <span>Email (comma-separated)</span>
                <input
                  type="text"
                  placeholder="name@example.com"
                  value={draft.email}
                  onChange={(e) => setDraft({ ...draft, email: e.target.value })}
                />
              </label>
              <label className="cal-f contact-span-2">
                <span>Phone (comma-separated)</span>
                <input
                  type="text"
                  placeholder="+1 555-0100"
                  value={draft.phone}
                  onChange={(e) => setDraft({ ...draft, phone: e.target.value })}
                />
              </label>
              <label className="cal-vip-chk contact-span-2">
                <input
                  type="checkbox"
                  checked={draft.isVip}
                  onChange={(e) => setDraft({ ...draft, isVip: e.target.checked })}
                />
                VIP sender
              </label>
            </div>
          </div>
        ) : selected ? (
          <div className="contact-card">
            <div className="contact-card-hdr">
              <div className="contact-hero">
                <div className="contact-avatar-lg">{initialsOf(selected.displayName)}</div>
                <div>
                  <h2>
                    {selected.displayName}
                    {selected.isVip ? " ★" : ""}
                  </h2>
                  {(selected.title || selected.organization) && (
                    <p className="contact-sub">
                      {[selected.title, selected.organization].filter(Boolean).join(" · ")}
                    </p>
                  )}
                </div>
              </div>
              <div className="contact-card-actions">
                {selected.emails[0] && (
                  <button
                    type="button"
                    className="btn primary"
                    onClick={() => onComposeTo(selected.emails[0]!)}
                  >
                    <Icon name="compose" size={14} />
                    <span>Send Email</span>
                  </button>
                )}
                <button
                  type="button"
                  className="btn"
                  onClick={() => void toggleVipQuick(selected)}
                >
                  {selected.isVip ? "Remove VIP" : "Mark VIP"}
                </button>
                <button type="button" className="btn" onClick={() => startEdit(selected)}>
                  Edit
                </button>
                <button
                  type="button"
                  className="btn danger"
                  disabled={busy}
                  onClick={() => void removeSelected()}
                >
                  Delete
                </button>
              </div>
            </div>

            <dl className="contact-fields">
              <dt>Email</dt>
              <dd>
                {selected.emails.length > 0 ? (
                  selected.emails.map((em) => (
                    <button
                      key={em}
                      type="button"
                      className="linklike contact-email-link"
                      onClick={() => onComposeTo(em)}
                    >
                      {em}
                    </button>
                  ))
                ) : (
                  <span className="contact-muted">None</span>
                )}
              </dd>
              <dt>Phone</dt>
              <dd>
                {selected.phones.length > 0 ? (
                  selected.phones.join(", ")
                ) : (
                  <span className="contact-muted">None</span>
                )}
              </dd>
              <dt>Birthday</dt>
              <dd>
                {selected.birthday || <span className="contact-muted">None</span>}
              </dd>
              <dt>Organization</dt>
              <dd>
                {selected.organization || <span className="contact-muted">None</span>}
              </dd>
            </dl>
          </div>
        ) : (
          <div className="contact-empty-main">
            <Icon name="contacts" size={32} />
            <p>Select a contact or create a new one.</p>
            <button type="button" className="btn primary" onClick={startNew}>
              + New Contact
            </button>
          </div>
        )}
      </main>
    </div>
  );
}
