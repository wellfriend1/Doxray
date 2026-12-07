import {
  HUMAN_CHECK_HEADER,
  HUMAN_CHECK_MODES,
  isHumanCheckErrorCode,
  type HumanCheckMode,
  type PublicHumanCheckConfig,
} from "@/lib/human-check-contract";

const OFF: PublicHumanCheckConfig = { siteKey: null, mode: "off" };
let pendingConfig: Promise<PublicHumanCheckConfig> | null = null;

function normalizeConfig(value: unknown): PublicHumanCheckConfig {
  if (!value || typeof value !== "object") return OFF;
  const candidate = value as { siteKey?: unknown; mode?: unknown };
  const mode = (HUMAN_CHECK_MODES as readonly unknown[]).includes(candidate.mode)
    ? (candidate.mode as HumanCheckMode)
    : "off";
  const siteKey = typeof candidate.siteKey === "string" && candidate.siteKey.trim()
    ? candidate.siteKey.trim()
    : null;
  return mode === "off" ? OFF : { siteKey, mode };
}

/** Runtime public configuration, fetched once per page. */
export function loadHumanCheckConfig(): Promise<PublicHumanCheckConfig> {
  if (!pendingConfig) {
    pendingConfig = fetch("/api/auth/public-config", { cache: "no-store", credentials: "same-origin" })
      .then((response) => (response.ok ? response.json() : null))
      .then((payload: { humanCheck?: unknown } | null) => normalizeConfig(payload?.humanCheck))
      .catch(() => {
        // A later mount may retry; this page falls back to the no-check form.
        pendingConfig = null;
        return OFF;
      });
  }
  return pendingConfig;
}

/** Header for the API wrappers; empty when no token was produced. */
export function humanCheckHeaders(token: string | null | undefined): Record<string, string> {
  return token ? { [HUMAN_CHECK_HEADER]: token } : {};
}

/** True when a thrown wrapper error or response body carries a security check code. */
export function isHumanCheckError(value: unknown): boolean {
  return Boolean(value && typeof value === "object" && isHumanCheckErrorCode((value as { code?: unknown }).code));
}
