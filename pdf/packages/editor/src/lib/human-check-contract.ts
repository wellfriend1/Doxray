/**
 * Layer-neutral security check contract shared by the browser primitive, the
 * browser API wrappers and the server policy. Keep this module free of imports
 * and runtime dependencies: client and server graphs both include it.
 */

/** Request header that carries the single-use security check token. */
export const HUMAN_CHECK_HEADER = "X-Wellfriend-Human-Check";

/** Longest token the server forwards for verification. */
export const HUMAN_CHECK_TOKEN_MAX_LENGTH = 2048;

/**
 * Each protected endpoint expects exactly one action name. The provider signs
 * the action into the token, so a token solved for one form cannot be replayed
 * against another endpoint.
 */
export const HUMAN_CHECK_ACTIONS = [
  "signup",
  "otp",
  "contact",
  "recruitment_lead",
  "recruitment_otp",
  // A guest's run in the public Studio tools and OCR (`/tools`): POST /api/studio/v1/runs and /api/ocr/v1/jobs.
  "studio_run",
] as const;

export type HumanCheckAction = (typeof HUMAN_CHECK_ACTIONS)[number];

export const HUMAN_CHECK_MODES = ["off", "monitor", "enforce"] as const;

export type HumanCheckMode = (typeof HUMAN_CHECK_MODES)[number];

/** Delivered at runtime through GET /api/auth/public-config as `humanCheck`. */
export type PublicHumanCheckConfig = {
  siteKey: string | null;
  mode: HumanCheckMode;
};

export const HUMAN_CHECK_FAILED_CODE = "HUMAN_CHECK_FAILED";
export const HUMAN_CHECK_UNAVAILABLE_CODE = "HUMAN_CHECK_UNAVAILABLE";

export function isHumanCheckErrorCode(code: unknown): boolean {
  return code === HUMAN_CHECK_FAILED_CODE || code === HUMAN_CHECK_UNAVAILABLE_CODE;
}
