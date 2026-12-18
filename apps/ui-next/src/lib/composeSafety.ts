const CONSUMER_DOMAINS = new Set([
  "gmail.com",
  "googlemail.com",
  "icloud.com",
  "me.com",
  "mac.com",
  "outlook.com",
  "hotmail.com",
  "live.com",
  "yahoo.com",
  "proton.me",
  "protonmail.com",
  "fastmail.com",
]);

function extractDomain(addr: string): string | null {
  const trimmed = addr.trim().replace(/^.*<([^>]+)>.*$/, "$1");
  const at = trimmed.lastIndexOf("@");
  if (at < 0) return null;
  const dom = trimmed.slice(at + 1).trim().toLowerCase();
  return dom.includes(".") ? dom : null;
}

export function detectMissingAttachment(
  plainBody: string,
  attachmentCount: number,
): boolean {
  if (attachmentCount > 0) return false;
  const unquoted = plainBody
    .split(/\r?\n/)
    .filter((line) => !line.trimStart().startsWith(">"))
    .join("\n");
  return /\b(attach(ed|ing|ment|ments)?|enclosed|enclosure)\b/i.test(unquoted);
}

export function detectExternalDomains(
  fromEmail: string,
  recipients: readonly string[],
): string[] {
  const selfDomain = extractDomain(fromEmail);
  if (!selfDomain || CONSUMER_DOMAINS.has(selfDomain)) {
    return [];
  }
  const external = new Set<string>();
  for (const r of recipients) {
    const dom = extractDomain(r);
    if (dom && dom !== selfDomain) {
      external.add(dom);
    }
  }
  return [...external].sort();
}

export function detectLargeRecipientList(count: number, threshold = 10): boolean {
  return count >= threshold;
}

export function evaluateComposeSafety(opts: {
  readonly fromEmail: string;
  readonly recipients: readonly string[];
  readonly plainBody: string;
  readonly attachmentCount: number;
}): string[] {
  const warnings: string[] = [];
  if (detectMissingAttachment(opts.plainBody, opts.attachmentCount)) {
    warnings.push("Message mentions an attachment, but none is attached");
  }
  const external = detectExternalDomains(opts.fromEmail, opts.recipients);
  if (external.length > 0) {
    warnings.push(`External domain${external.length > 1 ? "s" : ""}: ${external.join(", ")}`);
  }
  if (detectLargeRecipientList(opts.recipients.length)) {
    warnings.push(`Large recipient count (${opts.recipients.length})`);
  }
  return warnings;
}
