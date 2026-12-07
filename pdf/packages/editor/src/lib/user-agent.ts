/**
 * User-agent parsing for the admin console.
 *
 * We deliberately do not pull in a third-party UA library: the admin only needs a
 * readable browser name + version and an OS label, and the full raw string is
 * always preserved for investigation. This is a structured, ordered rule set (the
 * same technique UA libraries use internally) rather than fragile scattered
 * string matching — order matters because many UA strings contain several tokens
 * (e.g. Edge and Chrome both include "Chrome/", Opera includes both).
 */

export type ParsedUserAgent = {
  /** Human browser + version, e.g. "Chrome 126" or "Safari 17". */
  browser: string;
  /** Human OS label, e.g. "Windows", "macOS", "Android". */
  os: string;
  /** The original, unmodified user-agent string. */
  raw: string;
};

type Rule = {
  label: string;
  /** Regex whose first capture group is the version, if present. */
  test: RegExp;
};

// Ordered most-specific first. A UA that matches Edge must not fall through to
// Chrome, and Chrome must not fall through to Safari.
const BROWSER_RULES: Rule[] = [
  { label: "Edge", test: /\bEdg(?:e|A|iOS)?\/([\d.]+)/ },
  { label: "Opera", test: /\b(?:OPR|Opera)\/([\d.]+)/ },
  { label: "Samsung Internet", test: /\bSamsungBrowser\/([\d.]+)/ },
  { label: "Vivaldi", test: /\bVivaldi\/([\d.]+)/ },
  { label: "Brave", test: /\bBrave\/([\d.]+)/ },
  { label: "Firefox", test: /\b(?:Firefox|FxiOS)\/([\d.]+)/ },
  { label: "Chrome", test: /\b(?:Chrome|CriOS)\/([\d.]+)/ },
  // Safari version lives in a separate "Version/x" token, checked in parseBrowser.
  { label: "Safari", test: /\bVersion\/([\d.]+).*\bSafari\// },
  { label: "Internet Explorer", test: /\b(?:MSIE |Trident.*rv:)([\d.]+)/ },
];

const OS_RULES: Array<{ label: string; test: RegExp }> = [
  { label: "Windows", test: /Windows NT/ },
  { label: "Android", test: /Android/ },
  { label: "iOS", test: /(iPhone|iPad|iPod)/ },
  { label: "macOS", test: /Mac OS X|Macintosh/ },
  { label: "Chrome OS", test: /CrOS/ },
  { label: "Linux", test: /Linux/ },
];

function majorVersion(version: string | undefined): string {
  if (!version) return "";
  const major = version.split(".")[0];
  return major ? ` ${major}` : "";
}

export function parseBrowser(userAgent: string): string {
  for (const rule of BROWSER_RULES) {
    const match = rule.test.exec(userAgent);
    if (match) return `${rule.label}${majorVersion(match[1])}`;
  }
  // Common non-browser agents that still show up in session rows.
  if (/bot|crawler|spider|curl|wget|python-requests|okhttp/i.test(userAgent)) return "Automated client";
  return "Unknown browser";
}

export function parseOs(userAgent: string): string {
  for (const rule of OS_RULES) {
    if (rule.test.test(userAgent)) return rule.label;
  }
  return "Unknown OS";
}

export function formatUserAgent(userAgent: string | null | undefined): ParsedUserAgent {
  const raw = (userAgent ?? "").trim();
  if (!raw) return { browser: "Unknown", os: "Unknown", raw: "No user-agent recorded" };
  return { browser: parseBrowser(raw), os: parseOs(raw), raw };
}
