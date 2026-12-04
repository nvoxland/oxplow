/// What a macOS terminal (Terminal.app, iTerm2) sends for an Option key that
/// edits by word, or `null` for a key xterm's own mapping keeps.
///
/// xterm 6 sends Option+Left as `ESC [1;3D`, which zsh and bash don't bind
/// and Claude Code doesn't read as a word move; `ESC b` / `ESC f` / `ESC d`
/// are readline's and emacs's word keys. Option+Backspace is already
/// `ESC DEL` in xterm.
export function optionKeySequence(
  event: { key: string; altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean },
  mac: boolean,
): string | null {
  if (!mac || !event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return null;
  switch (event.key) {
    case "ArrowLeft":
      return "\x1bb";
    case "ArrowRight":
      return "\x1bf";
    case "Delete":
      return "\x1bd";
    default:
      return null;
  }
}
