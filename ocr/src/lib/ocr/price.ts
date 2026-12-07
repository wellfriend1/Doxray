/**
 * QF-3240, the owner's rule: the plans' credits cover every tool, OCR included. There is no OCR plan, page allowance
 * or page pack, so no OCR screen offers one. The price is the shared `ocr` rule in shared/pricing/credit-prices.json,
 * worded as `OCR_PRICE_SUMMARY` in src/lib/credits/costs.ts (which OCR browser modules may not import).
 */
import creditPrices from "../../../shared/pricing/credit-prices.json" with { type: "json" };

const rule = creditPrices.ocr;
const extraPageCredits = (Math.round(rule.extraPageFactor * 1000) * rule.baseCredits) / 1000;

/** "5 credits for up to 15 pages, then 3.5 credits per additional page, rounded up per job". */
export const OCR_CREDIT_PRICE = `${rule.baseCredits} credits for up to ${rule.includedPages} pages, then ${extraPageCredits} credits per additional page, rounded up per job`;

/** The price of a job in short: "5 credits", for "up to 15 pages, then 3.5 per extra page". */
export const OCR_JOB_PRICE = { value: `${rule.baseCredits} credits`, hint: `Up to ${rule.includedPages} pages, then ${extraPageCredits} per extra page` };

/** The one sentence every OCR screen uses for how OCR is paid for. */
export const OCR_BILLING_SENTENCE = `OCR is billed in credits from your plan, like every tool: ${OCR_CREDIT_PRICE}.`;

/** QF-9083: the credits one job of `pages` pages costs (the shared rule, rounded up once per job). */
export function ocrJobCredits(pages: number): number {
  const extra = Math.max(0, Math.ceil(pages) - rule.includedPages);
  return rule.baseCredits + Math.ceil(Math.round(rule.extraPageFactor * 1000) * rule.baseCredits * extra / 1000);
}

/** QF-9223: the pages one job reads at its base price ("up to 15 pages"); whole-document reading sends jobs of this size. */
export const OCR_JOB_INCLUDED_PAGES: number = rule.includedPages;

/** QF-9223: the credits of jobs of these page counts, each rounded up once (the exact total asked before reading). */
export function ocrJobsCredits(jobPages: readonly number[]): number {
  return jobPages.reduce((total, pages) => total + (pages > 0 ? ocrJobCredits(pages) : 0), 0);
}

/** Where the account's credits and plan are. */
export const OCR_CREDITS_HREF = "/dashboard/billing/buy";
