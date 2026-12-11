/// A working-tree file's bytes as text that is written back: `exact` says
/// whether the text holds every byte. What isn't UTF-8 (Latin-1, say) shows
/// with stand-ins, and a save would write those over the file.

/** Why a file with `exact: false` can't be edited. */
export const NOT_UTF8 = "it isn't UTF-8 text, and saving would damage its characters";

/** `bytes` as UTF-8, a byte order mark kept. */
export function decodeText(bytes: Uint8Array): { text: string; exact: boolean } {
  try {
    return { text: new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes), exact: true };
  } catch {
    return { text: new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes), exact: false };
  }
}
