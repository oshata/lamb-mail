# Orca Screen Reader Release Checklist (03 §15 & 12 §7)

Run this scripted AT-SPI / Orca manual verification on a desktop session with Orca enabled (`orca --replace &`) before tagging any release:

## Flow 1 — Triage Messages
1. Launch Lamb Mail (`Lamb-Mail-*.AppImage`).
2. Tab into the message list (`role="grid"`, `aria-rowcount` matches total rows).
3. Move with `Up` / `Down` arrows; confirm Orca announces sender, subject, unread state, and date without reading raw HTML.
4. Press `Shift+U` / `Star` shortcut; verify Orca announces state change.
5. Open Assistant (`Tab` -> `Assistant`), switch to `Triage`, activate `Classify Selected Message`; confirm urgency badge and reason are spoken via the `aria-live="polite"` region.

## Flow 2 — Read Message
1. Select a message with attachments and press `Enter` or `Tab` to focus the Reading Pane.
2. Verify header fields (`From`, `To`, `Subject`, `Date`) and attachment buttons have distinct accessible names.
3. Read message body frame; verify links present clear labels and blocked remote images announce the `Load Remote Content` control.

## Flow 3 — Compose & Reply
1. Trigger Reply (`Ctrl+R`) to open the Compose window.
2. Verify initial focus lands on the recipient input (`To`), followed by `Cc`, `Subject`, and Editor in logical `Tab` order.
3. Verify Recipient autocomplete list announces highlighted suggestion cleanly.
4. Activate `Send` and verify the Undo Send hold control (`Cancel`) is reachable and clearly labelled.

## Flow 4 — Accept Calendar Invitation (iMIP)
1. Open a message containing an inline/attached `.ics` invite.
2. Verify Orca announces organizer alignment warning (if unaligned) plus `Accept`, `Tentative`, and `Decline` controls in the `.imip-card`.
3. Activate `Accept`; verify RSVP confirmation is spoken and Calendar view (`Ctrl+2`) announces the added event.
