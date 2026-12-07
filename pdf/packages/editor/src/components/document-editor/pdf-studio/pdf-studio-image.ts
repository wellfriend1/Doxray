/**
 * QF-9082: images open in the document editor. An image file becomes a one-page document of its pixel size
 * (1 px = 1 pt, the engine's `imageDocument`), is edited like any page, and leaves the editor in its own format:
 * the page rendered at 72 dpi (exactly the image's pixel size) and encoded back to the image's type. Nothing here
 * is shown to the person: the title stays `photo.png`, Download gives `photo (edited).png`.
 *
 * Encoding: PNG, JPEG and WebP through the browser's canvas; BMP, TIFF and GIF with the small encoders below
 * (uncompressed 24-bit BMP, uncompressed RGB TIFF, GIF when the edited image still has at most 256 colours, else
 * PNG). HEIC and HEIF open where the browser decodes them and leave as JPEG; AVIF leaves as PNG unless the browser
 * encodes AVIF.
 */
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";

/** Every image type the editor opens, by extension. */
const IMAGE_EXTENSIONS: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  jfif: "image/jpeg",
  webp: "image/webp",
  gif: "image/gif",
  bmp: "image/bmp",
  tif: "image/tiff",
  tiff: "image/tiff",
  heic: "image/heic",
  heif: "image/heif",
  avif: "image/avif",
};

/** The editor's file pickers and drop zones: documents and images. */
export const EDITOR_ACCEPT = "application/pdf,.pdf,image/png,image/jpeg,image/webp,image/gif,image/bmp,image/tiff,image/heic,image/heif,image/avif,.png,.jpg,.jpeg,.webp,.gif,.bmp,.tif,.tiff,.heic,.heif,.avif";

/** Types the engine reads directly; others (HEIC, HEIF, AVIF) are decoded by the browser first. */
const ENGINE_TYPES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp", "image/tiff"]);

/** The image type of a file (by its type, else its extension), or null for anything else. */
export function editorImageType(file: { name?: string | null; type?: string | null }): string | null {
  const type = (file.type ?? "").toLowerCase();
  if (type === "image/jpg" || type === "image/pjpeg") return "image/jpeg";
  if (type === "image/x-ms-bmp") return "image/bmp";
  if (Object.values(IMAGE_EXTENSIONS).includes(type)) return type;
  const extension = /\.([a-z0-9]+)$/i.exec(file.name ?? "")?.[1]?.toLowerCase();
  return extension ? IMAGE_EXTENSIONS[extension] ?? null : null;
}

export function isEditorImageType(mimeType: string | null | undefined): boolean {
  return Boolean(mimeType && Object.values(IMAGE_EXTENSIONS).includes(mimeType.toLowerCase()));
}

/** The type an edited image is written back as (the same type when this browser can write it). */
export function exportType(sourceType: string): string {
  if (sourceType === "image/heic" || sourceType === "image/heif") return "image/jpeg";
  return sourceType;
}

const EXTENSION_OF: Record<string, string> = { "image/png": "png", "image/jpeg": "jpg", "image/webp": "webp", "image/gif": "gif", "image/bmp": "bmp", "image/tiff": "tiff", "image/avif": "avif" };

/** `photo.png` edited and written as `type`: `photo (edited).png`. */
export function editedImageName(title: string, type: string, edited: boolean): string {
  const match = /^(.*?)(\.[a-z0-9]{2,5})?$/i.exec(title.trim()) ?? [title, title, ""];
  const stem = match[1] || "image";
  const sameType = editorImageType({ name: title }) === type || (type === "image/jpeg" && /\.jpe?g$/i.test(title));
  const extension = sameType && match[2] ? match[2] : `.${EXTENSION_OF[type] ?? "png"}`;
  return `${stem}${edited ? " (edited)" : ""}${extension}`;
}

async function decodeToPng(bytes: ArrayBuffer, type: string): Promise<ArrayBuffer> {
  const bitmap = await createImageBitmap(new Blob([bytes], { type }));
  const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
  const context = canvas.getContext("2d");
  if (!context) throw new Error("This image could not be opened in this browser.");
  context.drawImage(bitmap, 0, 0);
  bitmap.close();
  return (await canvas.convertToBlob({ type: "image/png" })).arrayBuffer();
}

/** An image file as the document the editor opens. */
export async function imageAsDocument(engine: PdfEngineClient, bytes: ArrayBuffer, type: string): Promise<ArrayBuffer> {
  let source = bytes;
  let sourceType = type;
  if (!ENGINE_TYPES.has(type)) {
    try {
      source = await decodeToPng(bytes, type);
      sourceType = "image/png";
    } catch {
      throw new Error("This browser cannot open this image. Save it as PNG or JPEG and open it again.");
    }
  }
  try {
    const pdf = await engine.imageDocument(source, sourceType);
    return pdf.buffer.slice(pdf.byteOffset, pdf.byteOffset + pdf.byteLength) as ArrayBuffer;
  } catch (error) {
    // A file the engine cannot read directly (an unusual TIFF or BMP) is decoded by the browser instead.
    if (sourceType === "image/png" && !ENGINE_TYPES.has(type)) throw error;
    const png = await decodeToPng(bytes, type).catch(() => null);
    if (!png) throw new Error("This image could not be opened. Save it as PNG or JPEG and open it again.");
    const pdf = await engine.imageDocument(png, "image/png");
    return pdf.buffer.slice(pdf.byteOffset, pdf.byteOffset + pdf.byteLength) as ArrayBuffer;
  }
}

/** The page as the image file it was opened from: same type where the browser can write it, same pixel size. */
/** QF-9089: the types that keep transparency (rendered with a transparent page background). */
const ALPHA_TYPES = new Set(["image/png", "image/webp", "image/gif", "image/tiff", "image/avif"]);

export async function pageAsImage(engine: PdfEngineClient, page: number, sourceType: string): Promise<{ blob: Blob; type: string; width: number; height: number }> {
  const { bitmap, width, height } = await engine.render(page, 72, ALPHA_TYPES.has(exportType(sourceType)));
  const canvas = new OffscreenCanvas(width, height);
  const context = canvas.getContext("2d");
  if (!context) throw new Error("The image could not be prepared in this browser.");
  context.drawImage(bitmap, 0, 0);
  bitmap.close();
  const wanted = exportType(sourceType);
  const pixels = () => context.getImageData(0, 0, width, height);
  if (wanted === "image/bmp") return { blob: new Blob([encodeBmp(pixels()) as BlobPart], { type: "image/bmp" }), type: "image/bmp", width, height };
  if (wanted === "image/tiff") return { blob: new Blob([encodeTiff(pixels()) as BlobPart], { type: "image/tiff" }), type: "image/tiff", width, height };
  if (wanted === "image/gif") return { blob: new Blob([encodeGif(pixels()) as BlobPart], { type: "image/gif" }), type: "image/gif", width, height };
  if (wanted === "image/jpeg" || wanted === "image/webp" || wanted === "image/avif") {
    const blob = await canvas.convertToBlob({ type: wanted, quality: 0.92 }).catch(() => null);
    if (blob && blob.type === wanted) return { blob, type: wanted, width, height };
  }
  return { blob: await canvas.convertToBlob({ type: "image/png" }), type: "image/png", width, height };
}

// ---- encoders ----

function writeU16(view: DataView, at: number, value: number) {
  view.setUint16(at, value, true);
}
function writeU32(view: DataView, at: number, value: number) {
  view.setUint32(at, value, true);
}

/** An uncompressed 24-bit BMP (bottom-up rows, BGR, rows padded to 4 bytes). */
export function encodeBmp({ width, height, data }: { width: number; height: number; data: Uint8ClampedArray }): Uint8Array {
  const row = Math.ceil((width * 3) / 4) * 4;
  const size = 54 + row * height;
  const out = new Uint8Array(size);
  const view = new DataView(out.buffer);
  out[0] = 0x42;
  out[1] = 0x4d;
  writeU32(view, 2, size);
  writeU32(view, 10, 54);
  writeU32(view, 14, 40);
  view.setInt32(18, width, true);
  view.setInt32(22, height, true);
  writeU16(view, 26, 1);
  writeU16(view, 28, 24);
  writeU32(view, 34, row * height);
  writeU32(view, 38, 2835);
  writeU32(view, 42, 2835);
  for (let y = 0; y < height; y += 1) {
    const target = 54 + (height - 1 - y) * row;
    for (let x = 0; x < width; x += 1) {
      const source = (y * width + x) * 4;
      out[target + x * 3] = data[source + 2];
      out[target + x * 3 + 1] = data[source + 1];
      out[target + x * 3 + 2] = data[source];
    }
  }
  return out;
}

/** An uncompressed baseline TIFF (little-endian, one strip, 72 dpi): RGB, or RGBA with unassociated alpha when any pixel is not opaque. */
export function encodeTiff({ width, height, data }: { width: number; height: number; data: Uint8ClampedArray }): Uint8Array {
  let alpha = false;
  for (let index = 3; index < data.length; index += 4) if (data[index] < 255) { alpha = true; break; }
  const samples = alpha ? 4 : 3;
  const entries = alpha ? 13 : 12;
  const ifd = 8;
  const extra = ifd + 2 + entries * 12 + 4;
  const bitsAt = extra;
  const xResAt = bitsAt + samples * 2;
  const yResAt = xResAt + 8;
  const pixelsAt = yResAt + 8;
  const pixelBytes = width * height * samples;
  const out = new Uint8Array(pixelsAt + pixelBytes);
  const view = new DataView(out.buffer);
  out[0] = 0x49;
  out[1] = 0x49;
  writeU16(view, 2, 42);
  writeU32(view, 4, ifd);
  writeU16(view, ifd, entries);
  let at = ifd + 2;
  const entry = (tag: number, type: number, count: number, value: number) => {
    writeU16(view, at, tag);
    writeU16(view, at + 2, type);
    writeU32(view, at + 4, count);
    if (type === 3 && count === 1) writeU16(view, at + 8, value);
    else writeU32(view, at + 8, value);
    at += 12;
  };
  entry(256, 4, 1, width);
  entry(257, 4, 1, height);
  entry(258, 3, samples, bitsAt);
  entry(259, 3, 1, 1);
  entry(262, 3, 1, 2);
  entry(273, 4, 1, pixelsAt);
  entry(277, 3, 1, samples);
  entry(278, 4, 1, height);
  entry(279, 4, 1, pixelBytes);
  entry(282, 5, 1, xResAt);
  entry(283, 5, 1, yResAt);
  entry(296, 3, 1, 2);
  if (alpha) entry(338, 3, 1, 2);
  writeU32(view, at, 0);
  for (let sample = 0; sample < samples; sample += 1) writeU16(view, bitsAt + sample * 2, 8);
  writeU32(view, xResAt, 72);
  writeU32(view, xResAt + 4, 1);
  writeU32(view, yResAt, 72);
  writeU32(view, yResAt + 4, 1);
  for (let index = 0, target = pixelsAt; index < width * height; index += 1, target += samples) {
    out[target] = data[index * 4];
    out[target + 1] = data[index * 4 + 1];
    out[target + 2] = data[index * 4 + 2];
    if (alpha) out[target + 3] = data[index * 4 + 3];
  }
  return out;
}

/** A GIF of the image: exact when it has at most 256 colours, else mapped to a 6x7x6 colour cube (as the server writes it). */
export function encodeGif({ width, height, data }: { width: number; height: number; data: Uint8ClampedArray }): Uint8Array {
  let palette = new Map<number, number>();
  const indices = new Uint8Array(width * height);
  // QF-9089: pixels under half opacity use one transparent entry (GIF has no partial transparency).
  const TRANSPARENT = 0x1000000;
  for (let index = 0; index < width * height; index += 1) {
    const colour = data[index * 4 + 3] < 128 ? TRANSPARENT : (data[index * 4] << 16) | (data[index * 4 + 1] << 8) | data[index * 4 + 2];
    let entry = palette.get(colour);
    if (entry === undefined) {
      if (palette.size === 256) {
        palette = cubePalette();
        palette.set(TRANSPARENT, 252);
        for (let pixel = 0; pixel < width * height; pixel += 1) {
          const [r, g, b] = [data[pixel * 4], data[pixel * 4 + 1], data[pixel * 4 + 2]];
          indices[pixel] = data[pixel * 4 + 3] < 128 ? 252 : Math.floor((r * 5 + 127) / 255) * 42 + Math.floor((g * 6 + 127) / 255) * 6 + Math.floor((b * 5 + 127) / 255);
        }
        break;
      }
      entry = palette.size;
      palette.set(colour, entry);
    }
    indices[index] = entry;
  }
  let bits = 1;
  while (1 << bits < palette.size) bits += 1;
  const tableSize = 1 << bits;
  const minCode = Math.max(2, bits);
  const bytes: number[] = [];
  const push = (...values: number[]) => bytes.push(...values);
  const u16 = (value: number) => push(value & 0xff, (value >> 8) & 0xff);
  push(0x47, 0x49, 0x46, 0x38, 0x39, 0x61);
  u16(width);
  u16(height);
  push(0x80 | 0x70 | (bits - 1), 0, 0);
  const colours = [...palette.keys()];
  for (let index = 0; index < tableSize; index += 1) {
    const colour = colours[index] === TRANSPARENT ? 0xffffff : colours[index] ?? 0;
    push((colour >> 16) & 0xff, (colour >> 8) & 0xff, colour & 0xff);
  }
  const transparentIndex = palette.get(TRANSPARENT);
  if (transparentIndex !== undefined) push(0x21, 0xf9, 0x04, 0x01, 0, 0, transparentIndex, 0);
  push(0x2c);
  u16(0);
  u16(0);
  u16(width);
  u16(height);
  push(0);
  push(minCode);
  const packed = lzw(indices, minCode);
  for (let offset = 0; offset < packed.length; offset += 255) {
    const chunk = packed.subarray(offset, offset + 255);
    push(chunk.length);
    for (const value of chunk) bytes.push(value);
  }
  push(0, 0x3b);
  return Uint8Array.from(bytes);
}

/** The 6x7x6 colour cube (252 colours) as a palette, in index order. */
function cubePalette(): Map<number, number> {
  const palette = new Map<number, number>();
  for (let index = 0; index < 252; index += 1) {
    const [r, g, b] = [Math.floor(index / 42), Math.floor(index / 6) % 7, index % 6];
    palette.set((Math.floor((r * 255) / 5) << 16) | (Math.floor((g * 255) / 6) << 8) | Math.floor((b * 255) / 5), index);
  }
  return palette;
}

/** GIF's variable-length LZW (codes written least significant bit first). */
function lzw(indices: Uint8Array, minCode: number): Uint8Array {
  const out: number[] = [];
  let buffer = 0;
  let filled = 0;
  const clear = 1 << minCode;
  const end = clear + 1;
  let size = minCode + 1;
  let next = end + 1;
  let table = new Map<number, number>();
  const emit = (code: number) => {
    buffer |= code << filled;
    filled += size;
    while (filled >= 8) {
      out.push(buffer & 0xff);
      buffer >>>= 8;
      filled -= 8;
    }
  };
  emit(clear);
  if (!indices.length) {
    emit(end);
    if (filled > 0) out.push(buffer & 0xff);
    return Uint8Array.from(out);
  }
  let prefix = indices[0];
  for (let index = 1; index < indices.length; index += 1) {
    const value = indices[index];
    const key = (prefix << 8) | value;
    const known = table.get(key);
    if (known !== undefined) {
      prefix = known;
      continue;
    }
    emit(prefix);
    if (next === 4096) {
      emit(clear);
      table = new Map();
      next = end + 1;
      size = minCode + 1;
    } else {
      if (next >= 1 << size) size += 1;
      table.set(key, next);
      next += 1;
    }
    prefix = value;
  }
  emit(prefix);
  emit(end);
  if (filled > 0) out.push(buffer & 0xff);
  return Uint8Array.from(out);
}

/**
 * QF-9082: a HEIC, HEIF or AVIF photo as an image Documents takes (JPEG for HEIC and HEIF, PNG for AVIF), decoded by
 * this browser; any other file as it is.
 */
export async function documentsImage(file: File): Promise<File> {
  const type = editorImageType(file);
  if (!type || ENGINE_TYPES.has(type)) return file;
  const target = type === "image/avif" ? "image/png" : "image/jpeg";
  const bitmap = await createImageBitmap(file);
  const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
  const context = canvas.getContext("2d");
  if (!context) throw new Error("This browser cannot open this image. Save it as PNG or JPEG and open it again.");
  context.drawImage(bitmap, 0, 0);
  bitmap.close();
  const blob = await canvas.convertToBlob(target === "image/jpeg" ? { type: target, quality: 0.92 } : { type: target });
  return new File([blob], file.name.replace(/\.(heic|heif|avif)$/i, target === "image/jpeg" ? ".jpg" : ".png"), { type: target });
}
