# code-index

A page of the functions in the project's Rust files, made only of one page
file and a manifest. It shows the `grep` loader:

- `fns` greps `src/**/*.rs` in the stream's latest snapshot for
  `fn (?<name>\w+)`. Each matching line is a row: `path`, `line`, `text`
  and a `name` column for the named capture, in path then line order. `max`
  (1 to 1000) caps the rows.
- `by_file` is a `sql` loader over `fns`: it counts the functions per file.
- The `File` column links to the file at the row's `line`.
- Reading files needs `permissions: [files.read]` in the manifest.

Copy the folder into your project's `.oxplow/extensions/`, deploy it
(`oxplow.extension.deploy { name: code-index }`), then open "Functions"
from the launcher.
