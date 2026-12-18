# Legal & Trademark Compliance Review — 1.0 (00 §6)

Verified against the five binding rules in [`docs/00-overview.md#6`](00-overview.md#6-legal-and-trademark-constraints):

| Rule | Check | Result |
| --- | --- | --- |
| **1. No Apple assets** | Custom SVG icons (`apps/ui-next/src/components/Icon.tsx`) and bespoke app icon (`packaging/make-icon.py`, `packaging/icon.png`); zero extracted macOS images, cursors, sounds, or artwork. | PASS |
| **2. No Apple fonts** | Automated grep gate (`packaging/check-legal.sh`) confirms zero references to `SF Pro`, `SF Symbols`, or `New York` in UI sources or packaging metadata. Typography uses Inter / Inter Display with `system-ui, sans-serif` fallback. | PASS |
| **3. No decompilation** | Implemented solely from documented public RFC/protocol specs (RFC 5322, 9051, 5545, 6047, 6350, 4791, 6352, 9728, 8707) and original design specs in `docs/`. | PASS |
| **4. No trademark misuse** | `packaging/lm-mail.desktop` updated to remove `Apple Mail Box` from `Comment=`. Product identity is consistently `Lamb Mail` (`io.lambmail.LambMail`); `"Apple Mail"` appears only nominatively in the FR-1.7 `.mbox` importer UI label. Enforced automatically by `packaging/check-legal.sh`. | PASS |
| **5. Interaction design, not trade dress** | UI follows Big Sur–Sequoia era functional ergonomics (translucent sidebar, toolbar alignment, popover inspector, tokens) using Lamb Mail's own icon geometry and colour tokens (`tokens.css`). | PASS |
