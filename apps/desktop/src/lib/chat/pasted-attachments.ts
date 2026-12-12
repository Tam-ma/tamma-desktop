/**
 * Large-paste-to-file helper for the chat composer (T3 Code parity).
 *
 * When a person pastes a large block of text (long character count or many lines),
 * convert it into a clean attached `.txt` file chip instead of flooding the message box
 * and chat bubble, while still letting the person preview, remove, or accompany it with a prompt.
 */

export const LARGE_PASTE_CHARS = 1_500;
export const LARGE_PASTE_LINES = 15;
export const MAX_PASTED_ATTACHMENTS = 8;
export const MAX_PASTED_ATTACHMENT_BYTES = 256 * 1024;
export const MAX_PASTED_ATTACHMENTS_TOTAL_BYTES = 512 * 1024;
const PREVIEW_CHARS = 400;

export interface DraftAttachment {
  id: string;
  name: string;
  content: string;
  mimeType: string;
  sizeBytes: number;
  lineCount: number;
  preview: string;
}

export function normalizePastedText(raw: string): string {
  return raw.replace(/\r\n?/g, "\n");
}

export function countTextLines(text: string): number {
  if (!text) return 0;
  const trimmedTrailing = text.endsWith("\n") ? text.slice(0, -1) : text;
  if (!trimmedTrailing) return 1;
  return trimmedTrailing.split("\n").length;
}

export function utf8ByteLength(text: string): number {
  if (typeof TextEncoder !== "undefined") {
    return new TextEncoder().encode(text).byteLength;
  }
  return text.length;
}

export function shouldConvertPasteToFile(raw: string): boolean {
  const text = normalizePastedText(raw);
  if (!text.trim()) return false;
  return text.length >= LARGE_PASTE_CHARS || countTextLines(text) >= LARGE_PASTE_LINES;
}

export function nextPastedFileName(existing: readonly Pick<DraftAttachment, "name">[]): string {
  const taken = new Set(existing.map((a) => a.name.toLowerCase()));
  let n = 1;
  while (taken.has(`pasted-${n}.txt`)) {
    n += 1;
  }
  return `pasted-${n}.txt`;
}

export function createPastedAttachment(
  raw: string,
  existing: readonly DraftAttachment[],
  id: string = typeof crypto !== "undefined" && "randomUUID" in crypto
    ? crypto.randomUUID()
    : `paste-${Date.now()}-${existing.length + 1}`,
): DraftAttachment {
  const content = normalizePastedText(raw);
  const name = nextPastedFileName(existing);
  const sizeBytes = utf8ByteLength(content);
  const lineCount = countTextLines(content);
  const preview = content.length > PREVIEW_CHARS ? `${content.slice(0, PREVIEW_CHARS)}…` : content;
  return {
    id,
    name,
    content,
    mimeType: "text/plain",
    sizeBytes,
    lineCount,
    preview,
  };
}

export function formatAttachmentSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 100) return `${kb.toFixed(1)} KB`;
  return `${Math.round(kb)} KB`;
}
