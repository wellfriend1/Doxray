/**
 * QF-6201: the one address of a secure link's viewer. The API, the dashboard's copy and open actions, e-mails
 * and the SDK all hand out `/view/<lookup>`; the Rust and Go link stores build the same path. `/s/<lookup>` was
 * the address the API returned before and never had a page, so any such link moves for good (308) to the viewer
 * with its query (src/proxy.ts).
 */

/** A secure link lookup id: URL-safe characters only (43 from the link stores; shorter ids in older rows). */
const LOOKUP = /^[A-Za-z0-9_-]{8,128}$/;

/** The viewer path of a secure link. */
export function secureLinkViewerPath(publicLookupId: string) {
  return `/view/${encodeURIComponent(publicLookupId)}`;
}

/** The viewer path an old `/s/<lookup>` address moves to, or null for any other path. */
export function legacySecureLinkDestination(pathname: string) {
  const match = /^\/s\/([^/]+)\/?$/.exec(pathname);
  if (!match) return null;
  let lookup: string;
  try {
    lookup = decodeURIComponent(match[1]);
  } catch {
    return null;
  }
  return LOOKUP.test(lookup) ? secureLinkViewerPath(lookup) : null;
}
