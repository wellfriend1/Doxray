export const NATIVE_PDF_EDIT_FONTS = [
  "LiberationSans-Regular", "LiberationSans-Bold", "LiberationSans-Italic", "LiberationSans-BoldItalic",
  "LiberationSerif-Regular", "LiberationSerif-Bold", "LiberationSerif-Italic", "LiberationSerif-BoldItalic",
  "LiberationMono-Regular", "LiberationMono-Bold", "LiberationMono-Italic", "LiberationMono-BoldItalic",
] as const;

export type NativePdfTextStyle = { font: typeof NATIVE_PDF_EDIT_FONTS[number]; fontSize: number; color: string };

export const NATIVE_PDF_FONT_OPTIONS = NATIVE_PDF_EDIT_FONTS.map((font) => ({
  value: font,
  label: font.replace("LiberationSans", "Sans").replace("LiberationSerif", "Serif").replace("LiberationMono", "Mono").replace("-Regular", "").replace("-BoldItalic", " · Bold italic").replace("-Bold", " · Bold").replace("-Italic", " · Italic"),
}));
