/**
 * The OCR language hints (QF-3061, E14): the Tier 1 list wf-ocr accepts,
 * from shared/contracts/ocr/languages.json. A hint may add a region or script
 * subtag (`pt-BR`); its primary subtag must be listed.
 */
import contract from "../../../shared/contracts/ocr/languages.json" with { type: "json" };

export const OCR_LANGUAGES: ReadonlyArray<{ code: string; name: string }> = contract.languages;

const ALIASES: Readonly<Record<string, string>> = { iw: "he", in: "id", tl: "fil", zsm: "ms", swh: "sw" };

/** Whether wf-ocr accepts a language hint. */
export function ocrLanguageSupported(tag: string): boolean {
  if (!/^[A-Za-z]{2,3}(?:-[A-Za-z0-9]{2,8})*$/.test(tag)) return false;
  const [primary, ...rest] = tag.toLowerCase().split("-");
  const code = ALIASES[primary] ?? primary;
  if (!OCR_LANGUAGES.some((language) => language.code === code)) return false;
  return !(code === "pa" && rest.some((part) => part === "arab" || part === "pk"));
}

export function ocrLanguageName(code: string): string {
  const [primary] = code.toLowerCase().split("-");
  return OCR_LANGUAGES.find((language) => language.code === (ALIASES[primary] ?? primary))?.name ?? code;
}
