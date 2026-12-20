/**
 * Bidi isolation for text that can't sit in a `<bdi>`: `title` and `aria-label` attributes,
 * and names interpolated into a translated sentence. A mixed-direction title ("D15-26 · خطة")
 * keeps its own order in an Arabic sentence, and the sentence keeps its order around it.
 */
const FSI = "⁨";
const PDI = "⁩";

/** Wraps `text` in First Strong Isolate … Pop Directional Isolate (once). */
export function isolate(text: string): string {
  if (!text) return text;
  if (text.startsWith(FSI) && text.endsWith(PDI)) return text;
  return `${FSI}${text}${PDI}`;
}
