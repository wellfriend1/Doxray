/**
 * Same-origin redirect sanitizer (audit finding M-11).
 *
 * Only allows return URLs that are relative paths beginning with a single
 * forward slash. Anything else (absolute URL, protocol-relative `//host`,
 * path-traversal attempts) falls back to /dashboard.
 *
 * QF-4505: browsers drop tabs and other control characters while parsing a
 * URL (`/\t/evil.example` becomes `//evil.example`), so every character at or
 * below space, and DEL, is refused, and the value must still resolve to the
 * same origin.
 *
 * Usable from both client and server contexts — pure function, no imports.
 */
export const DEFAULT_RETURN_URL = "/dashboard";

const PLACEHOLDER_ORIGIN = "https://x.invalid";

export function safeReturnUrl(raw: string | null | undefined): string {
  if (!raw) return DEFAULT_RETURN_URL;
  if (typeof raw !== "string") return DEFAULT_RETURN_URL;
  if (!raw.startsWith("/")) return DEFAULT_RETURN_URL;
  if (raw.startsWith("//")) return DEFAULT_RETURN_URL;
  // Reject backslash tricks, control characters, spaces and DEL.
  for (let index = 0; index < raw.length; index += 1) {
    const code = raw.charCodeAt(index);
    if (code <= 0x20 || code === 0x7f || code === 0x5c) return DEFAULT_RETURN_URL;
  }
  try {
    if (new URL(raw, PLACEHOLDER_ORIGIN).origin !== PLACEHOLDER_ORIGIN) return DEFAULT_RETURN_URL;
  } catch {
    return DEFAULT_RETURN_URL;
  }
  return raw;
}

/** Keep the requested destination when moving between public auth screens. */
export function authPageHref(path: "/sign-in" | "/sign-up" | "/forgot-password", returnUrl: string) {
  return `${path}?callbackUrl=${encodeURIComponent(safeReturnUrl(returnUrl))}`;
}
