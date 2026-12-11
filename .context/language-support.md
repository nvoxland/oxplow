# Language support — a language is an extension's

Core names no language. Everything oxplow knows about one lives in the
extension that declares it: a `languages:` entry of its manifest and its
data files. oxplow's own are its **language packs**, shipped extensions that
turn themselves on when the project has their files (`enabled_when: { files }`; extensions-activation.md "Turning on by itself") (`extensions/oxplow-rust`, `oxplow-typescript` (TypeScript,
TSX, JavaScript), `oxplow-python`, `oxplow-go`, `oxplow-java`, `oxplow-c` (C,
C++), `oxplow-csharp`, `oxplow-clojure`); a project can switch one either way
(`oxplow.extensions.oxplow-rust.enabled`), and a switch set is never
overridden. Everything about a language
lives in its pack: **foundation declares no language** (a test holds it). The
languages oxplow knows only by their language servers have packs too, with no
grammar, so nothing parses them: `oxplow-lua`, `oxplow-ruby`, `oxplow-bash`
(Bash, `shell`), `oxplow-zig`, `oxplow-json`, `oxplow-yaml` and `oxplow-web`
(HTML and CSS). Each declares its files and the Mason package of its server
(`lsp:`), nothing else; `oxplow-ruby` also holds its `rspec` run pattern, its
Gemfile, lockfile, RuboCop and RSpec file kinds and its spec-file test
conventions. `oxplow-json`, `oxplow-yaml` and `oxplow-web` declare `enabled_when: always`,
since nearly every project has those files; a project turns one off like any
extension. The other packs turn on when the project has files in their
languages, before the first sweep (`v_language` lists packs on or off).

## What a pack holds

Beside its `languages:` (below), a pack holds everything about its stack:
its idiom metrics and their collectors (`oxplow.rust.*`, `oxplow.ts.*`,
`oxplow.csharp.*`, `oxplow.clojure.*`, on with the pack; the shared measure
`oxplow.ast_hit` and dimension `oxplow.rule` are foundation's), its
`test_conventions:`, its `file_kinds:` (dependency manifests, lockfiles,
lint and test-harness config, and the folders its tools write as kind
`build-output` — `**/node_modules/**`, Rust's `**/target/**` (beside a `Cargo.toml`), Python's caches
and environments — so no watch, snapshot or tree has them, only while the pack is
on; Go and C declare none), its `run_patterns:` (foundation keeps only
`phpunit`, which no pack covers yet), report collectors with a
bundled parser (Rust's clippy, TypeScript's eslint; each path a setting
with a default), and a setup skill saying how to make the stack write the
reports oxplow reads. Its `run_patterns:` and `file_kinds:` entries carry
ids (`rust-test`, `ts-lockfile`): every shipped pack shares the `oxplow`
namespace. The packs are `oxplow-rust`, `oxplow-typescript`, `oxplow-python`,
`oxplow-go`, `oxplow-java`, `oxplow-c`, `oxplow-csharp`, `oxplow-clojure` and
`oxplow-starlark` (Starlark, for extension authors' `.star` files).

## A language's declaration

```yaml
languages:
  - id: rust                      # the stored name: symbol.language, the oxplow.language dimension
    title: Rust
    extensions: [rs]
    aliases: ["rs"]               # other names a script may pass (`ast_query(text, "rs", q)`)
    lsp_ids: [typescriptreact]    # LSP languageIds that are this language
    grammar: { native: rust }     # or { wasm: grammars/x.wasm }; leave it out for a language known only by its server
    analysis: languages/rust/analysis.yaml
    symbols: languages/rust/symbols.scm   # + symbols.yaml beside it
    lsp: { package: rust-analyzer }       # the Mason package to suggest
    units: [class, module]                # code units beyond functions
    comments: { line: ["//"], block: [["/*", "*/"]] }   # what counting assertions skips (a path in no language: none stripped)
    keywords: [if, for, match, Some]      # words that look like a call (`name(`) and aren't: `language_keywords(lang)`
    editor: { monaco: rust }              # the editor's (Monaco's) id for its files: v_language.monaco
    starter:                              # how the metric scaffold writes a sample function
      function: "fn {name}(x: i32) -> i32 {"
      branch: ["    if x == {n} { return {n}; }"]
      tail: ["    0", "}"]
```

- **Parsed** by `extension/extensions/languages.rs` at load: the files are
  read, the language is built and checked (`Language::check`: grammar loaded,
  every node kind `analysis.yaml` names checked against the grammar, the symbol
  query compiled), and a wrong one is the extension's error at its line. An id is
  lowercase letters, digits and `_`.
- **`grammar: { native: <name> }`** is for the extensions that ship with
  oxplow only (`oxplow_code_metrics::native_grammar`, the one place in core
  that names grammar crates). A third party brings a WebAssembly grammar
  (`wasm: grammars/x.wasm`), and so does the Clojure pack, to keep that path
  exercised by a shipped language. `grammar.source: { repository, rev, path? }` says where
  the `wasm` was built from (`path`: the folder whose `src/` holds
  `parser.c`; `abi`: the parser ABI to generate when the repository commits no
  `parser.c`, default 14); only `oxplow extension grammar build` reads it
  ([extensions-sdk.md](./extensions-sdk.md) "extension grammar build").
- **Loading a wasm grammar** (`oxplow_code_metrics::load_wasm`, `grammar.rs`):
  one wasmtime engine per process (tree-sitter's `wasm` feature, which builds
  the wasmtime C API with `cmake`), and the grammar's name read from its own
  `tree_sitter_<name>` export, so the file says what it is. Three rules
  come from tree-sitter's store, which adds each load's memory to a 128 MB
  budget and never gives it back:
  - **Memoised by content** for the life of the process: the set is built
    again at every activation, and a grammar loaded each time would, after
    about a hundred loads of a large one (Elixir's is 1.3 MB), be refused
    ("invalid memory size") and hold its extension until a restart.
  - **Loaded in a store of its own, dropped after the load**; the language
    instantiates in whichever store parses with it.
  - **Lazy**: `Language::build` only checks that the file is a grammar
    module; the first parse (`grammar()`, `parser()`) compiles it and checks
    the node kinds `analysis.yaml` names against it. `Language::check()`
    forces that, and the extension loader calls it, so a grammar that won't
    load is still the extension's error at its line, saying why. A script
    worker receives the bytes base64 in its languages message but compiles
    only a grammar its script parses with (a fresh process per run, so
    compiling every one was the per-run cost). The bytes are part of the
    language's fingerprint. Only lexing runs in wasm; a parse costs about
    1.8× a native one (performance.md).
- **Known limit: a third-party scanner has no time limit.** A grammar's
  external scanner (wasm) runs in-process, in tree-sitter's store. Its memory
  is bounded by the store's 128 MB, and it can import nothing the host
  doesn't give it, but nothing bounds its time: a scanner that never returns
  hangs the parse that hit it (symbols, change analysis). tree-sitter 0.27
  exposes no epoch or fuel on its store, so oxplow can't interrupt it, and a
  grammar is not "safe because it is sandboxed": enabling an extension that
  brings one trusts its scanner to return. Revisit if upstream adds a
  limit or a real case appears (the way out would be to parse third-party
  languages in the script worker, which is budgeted and killable).
- **Every parse goes through `Language::parser()`** (`LangParser`): a wasm
  language's parser needs a `WasmStore`, and making one costs ~4 ms, so each
  thread keeps one and lends it to the parsers it makes. A thread's store
  is dropped, not lent again, when it fails to set a language (it may be full)
  or when another grammar has loaded since it was made. Never call
  `tree_sitter::Parser::new()` for a language.
- **`analysis.yaml`** is the data the walkers read
  (`oxplow_code_metrics::LanguageSpec::parse`):
  `functions { kinds, param_list_fields, parameter_kinds, form_heads }`,
  `decisions { kinds, form_heads }`, `forms { list, symbol, name }` (a grammar
  of generic forms, Clojure's `list_lit`), `visibility { strategy }`,
  `doc { strategy, prefixes }`, and optional facets `imports { strategy }`,
  `duplication { skip_kinds, skip_form_heads }`,
  `merge { key, import_kinds, transparent_kinds, inner_decl_fields, name_fields, def_heads }`.
  A language without a facet lacks it (C# has no merge).
- **Strategies** are behavior data can't say, chosen by name, each named for
  what it looks at: visibility `visibility_modifier | accessibility_modifier
  | modifiers_keyword | access_specifier | capitalized_name |
  underscore_prefix | static_storage | form_meta | unknown`; doc
  `preceding_comment | first_string_statement | form_string | none`; imports
  `rust_use | es_import | python_import | go_import | java_import | c_include
  | cpp_include | clojure_ns | csharp_using` (`oxplow-code-deps`), with an
  optional `resolve: relative_file | rust_module | dotted_path` (how an
  import names a workspace file, `oxplow_code_deps::resolve`); merge key
  `named | c_declarator | form_head` (`oxplow-git`). A language needing a new
  one is a core change.

## The set

- **`oxplow_code_metrics::Languages`** is the set the enabled extensions
  declare; a `Language` is a cheap handle into it (equal by id). `for_path`
  gives a parseable language, `declared_for_path` any (a server-only one
  too), `by_name` resolves ids and aliases, `by_lsp_id` LSP ids. A
  language's symbol query compiles on first use; `tag()` (FNV-1a of its id)
  salts the duplicate detector's hashes, `fingerprint()` (of its
  declaration and files) keys the script host's parse memo, so a changed
  definition is never served stale.
- **Built** by `extension::language_set::of(extensions)` (foundation, then
  the shipped extensions in their order, then the rest by name; the first to
  claim a name, alias, LSP id or file extension keeps it, the later one is
  left out) and
  **swapped** at each activation beside the
  model registry (`extension_activation`), into `svc.languages`
  (`LanguagesHandle`). Readers: change analysis, the symbol collector and
  resolver, the duplicate scan, the metrics service and collector runs, the
  LSP session manager (an installed server covers its language's files,
  read when files are matched; the no-server error names the language's
  `lsp.package`), and `GitProvider` (the structural merge).
- **A conflict holds the later extension.** Each activation checks the
  enabled extensions' languages in the set's order
  (`language_set::conflicts`, from `ExtensionCatalog::admitted`); a language
  whose name, alias, LSP id or file extension an earlier extension's holds
  is a `language.conflict` error of its extension, naming the earlier, and
  the extension is held and listed with why like any cross-extension
  conflict. A language turned off on this machine
  (`oxplow.contribution.disable`) holds nothing, so turning it off frees its
  names at the next activation; turning off its whole extension does too.
  The packs are no exception: a pack whose id, alias or file extension
  another enabled language holds (`oxplow-yaml` and another pack claiming
  `.yml`, two packs that both want `.h`) is held until the person turns one
  of them off. The check reads this machine's switches, so whether an
  extension is held can differ between machines; `oxplow-dev extension
  status` reads the same switches (`language_set::turned_off`).
- **The script worker** gets the set's sources in a `{"languages": …}`
  message before its run and builds its own (`oxplow-script` `ToWorker::Languages`);
  `ast_query`, `code_metrics`, `markers`, `source_files` and
  `duplicate_blocks` parse with it. Every script run is given it, not as a
  permission: `Sources::new(languages)` takes the set in its constructor
  (collector, fact-collector, effect, provider-implementation and review
  dry runs) and `Calls::with_languages` gives a command script its own
  (`Wanted::scopes_only(languages)`); a command's composer and a provider
  endpoint hold the `LanguagesHandle`, so a run reads the set active now,
  and the gateway (`SqlGateway::languages`) carries it for `extension
  check` examples.
- **Every shipped language, on or off**: `language_set::shipped()` /
  `shipped_once()` read them from the embedded files. The metric scaffold
  offers them (online and in the SDK; the extension it writes `requires:`
  its language's pack), and an installed language server covers its
  language's files and keeps its Mason suggestion while the pack is off.
- **A language is tested by its pack's fixtures**: `when: { language: <id>, path, body }`
  → `expect: { symbols, functions, imports }` (the file's definitions, its
  functions' complexity, length, parameter count, visibility and doc, its
  imports), run on the fixture's oxplow with the pack on. Each pack's
  `fixtures/` holds the cases the per-language Rust tests used to; the
  crates keep only engine tests (and the cases a fixture can't say yet:
  markers, `list_units`, `ast_query`).
- **Core names no language**: `source_guards::core_names_no_language` fails
  on a quoted language id in production code outside `native_grammar` and
  the editor's Monaco id table (`oxplow-domain/src/language_id.rs`).
- **Rust tests** read the checkout's packs:
  `oxplow_code_metrics::for_tests::{shipped, lang}`; an oxplow-app test that
  parses code turns the packs on with
  `test_fixtures::enable_language_packs(dir)` (`services_with_thread` does).
  An extension fixture that parses code names its packs in its own
  `requires:`.

## Symbols

A symbol is a definition in a file. Oxplow extracts them itself with
tree-sitter, in every parseable language of the enabled packs; the language servers are not
involved (see "Language servers" below).

### The data files

Per language, files of the pack that declares it (`languages/<id>/`):

- `symbols.scm` — a tree-sitter query whose captures mark definitions.
- `symbols.yaml` (optional) — Rust: `trait_container` (how a trait impl's
  container is spelled, `<{type} as {trait}>`); Java, C++, C#: `signature:`
  knobs `name_fields` and `name_kinds` (where a parameter's name sits, so the
  signature keeps only types).

The loader (`SymbolSpec::compile`) refuses a
capture outside this vocabulary and an unknown yaml key.

| capture | meaning |
|---|---|
| `@definition.<kind>` | the definition (its extent; a callable's metrics run on it); `<kind>` is a `SymbolKind` |
| `@name` | its name (several spell one name in source order); a name spelled with `::` (C++ `geo::area`) puts the leading parts in its container |
| `@scope` | a container named outside the nesting (Go's receiver type) |
| `@parameters` | the parameter list whose types make the signature (overloading languages) |
| `@signature` | a node whose text is the signature as written (a Clojure dispatch value) |
| `@container` + `@container.name` (+ `@container.trait`) | a node that only nests definitions (a Rust `impl`) |
| `@_…` | used by predicates only |

Kinds (`SymbolKind`, one vocabulary for every language): function, method,
constructor, class, struct, enum, enum_member, interface, trait, type,
field, constant, variable, module, namespace, macro.

`oxplow_code_metrics::extract(languages, path, source) -> Vec<Definition>`; a
`Definition` is `{ kind, name, container, signature, id, name_line/col,
start/end line/col }`. The symbol tests are in
`crates/oxplow-code-metrics/src/symbols/tests.rs`; each language pack's own fixtures cover its language.

### Ids

A definition's id is its containers' names and its own joined by `::`; then
`(param types)` in languages that overload by parameters (Java, C#, C++:
always present on callables, defaults dropped) or a Clojure defmethod
dispatch value, `area(:circle)`; then `~n` for the nth definition with that
same id in the file, in position order. The URI is `oxplow:oxplow/symbol?path=<path>&symbol=<id>`
(resources.md); no revision is part of the identity.

- `crates/oxplow-app/src/lib.rs/Services::boot`
- `src/parse.rs/<Parser as Display>::fmt` (Rust trait impl)
- `src/stack.rs/Stack::push` (generics stripped from container types)
- `src/main/java/com/acme/Parser.java/Parser::parse(String,int)`
- `src/geo.cpp/geo::area(const Shape&)`
- `src/acme/core.clj/area(:circle)` (a Clojure `ns` is not a container)
- `scripts/build.py/main~2`

Anonymous closures and lambdas are not symbols. Function metrics
(`analyze_with_language`) and `list_units` are projections of the same
extraction: metrics exist for callable definitions (function, method,
constructor) only, and a closure's decisions count toward its enclosing
named function. `FunctionMetrics` carries the definition's `id`.

### The index

`v_symbol` / `v_code_relation` / `v_symbol_capture` come from
`crates/oxplow-app/src/symbol_collector.rs`, the `symbols.collect` pump
consumer on `snapshot.taken` (after `search.index`). The index is stored
**once per file version** — a path and the xxh3 content hash its snapshot
row already carries — and read per stream through the stream's current
tree (`recorded_file`; tables in `data-model.md` "Code structure by
file version"). Streams that are worktrees of the same code share every
version they agree on, and a new worktree parses nothing it shares.

For each changed file of a supported language the collector keys the
version by the row's hash (a git-backed row not hashed yet is hashed once,
from its object, and the hash saved on every row of that object:
`SqliteSnapshotStore::git_content_hashes`). A version already stored is
neither read nor parsed. Otherwise it reads the file by the row's storage
and address (`SnapshotFiles::read_bytes`; the working tree when snapshots
keep no contents, "Track changes only" — and only when those bytes still
hash to the row's, else the file counts as failed and its next snapshot
has it) and parses it in `spawn_blocking`. Then it prunes the versions of
the snapshot's paths that no live tree names. A stream's HEAD moving
(`stream.head_tree_changed`) parses what its new HEAD files have no
version for and prunes the whole index. A collect holds the backfill's
lock, so it never stores a version under a language set a backfill
already replaced. Between a file's snapshot
and its parse the stream shows no symbols for it. There is no server and
no budget.

`symbol_collector::backfill` brings the index in line with the language
set and the trees: it drops the versions of languages no longer in the set
or parsed with another `language_fp` (a pack edited, turned off or on —
only that pack's files; `INDEX_READS` is part of it, so a pass that reads
more restates every version once), parses every file a live stream's tree
names that has no version (`unparsed_files`), and prunes. Nothing marks
the index current: what is missing is computed each run, so an error or a
quit leaves it for the next. The first activation at boot and each one
that changes the set run it (`extension_activation`).

A stream's index covers its whole recorded tree (`v_recorded_file`): what its
snapshots recorded and every other file as its HEAD has it (`data-model.md`
"A stream's recorded tree"). A moved HEAD part (`stream.head_tree_changed`) has
the collector parse what it brings with no version; a worktree near another
stream's code parses almost nothing.

### What oxplow reads from code itself, and what it leaves to the language servers

oxplow provides one standard shape for code data and joins it with what
only oxplow has (worktree state, changes, metrics, tests, tasks, agent
work). It fills that data itself only where nothing better exists cheaply
or oxplow needs it: **symbols** (anchors, pins, sizes, per-function
metrics) and **import edges** (whole-repo graphs at file and folder level,
which a language server can't serve cheaply and manifests give only per
package; each language's import rules stay in its pack's data). Language
meaning that a language server knows — calls, implementations,
references, an import's exact target — oxplow does not guess by name: the
server answers it on request (the `oxplow_code_*` tools today; read models
filled by the servers later). Extensions and the person's own tools can
fill the same relations model with what only they know. Don't add
by-name extraction of calls, implements or extends to a pack or to core.

### Relations

`v_code_relation` (`code_ref`, V98) is what each stream's files import,
read by the symbol collector in the same pass and parse as their
definitions (`symbol_collector::file_version`) and stored with them, once
per file version. Its one kind is `import`, from
`oxplow_code_deps::extract_with_language` (the pack's `imports`
strategy), each attributed to the innermost definition whose lines hold
it (`from_symbol`, NULL at file level). A pack whose `imports` says
`resolve:` gets each import's candidate files stored with it
(`resolve::candidates`): `relative_file` for `./x` beside the importer
with the script extensions and `index` files (`.`, `..` and `./x/` are a
folder: its `index` only); `rust_module` for
`crate::`/`self::`/`super::` module files under the crate's `src/` (each
`super` one module up; a `self` or `super` in an inline `mod x { … }` is read
from the file's own module first, so `mod tests`'s `use super::*` is the file
itself), and
for another name first a module of the importer's own crate, then a crate
folder of exactly that name (`candidate_suffix` `/<name>/src/lib.rs`, a
whole folder name: `time` is never `oxplow-runtime`; the first by path
when two folders share a name). Only the importer's own module is in
scope (never the crate root's from a submodule), `::name` is always
another crate, an item of a module file itself (`crate::Services` in
`lib.rs` or `main.rs`, `super::Handler` in the parent module's file) is
the last candidate, and a file is never its own candidate; `dotted_path` for
`a/b.py` or `a/b/__init__.py`, relative dots from the importer's folder,
else from the root. One with nothing to look for (`std::fs`, `react`) is
`external`; a pack with no `resolve:` leaves its imports `unresolved`.
A pack's `symbols.scm` captures definitions only: a `@relation.*` capture
is refused like any unknown one.

An import's target is resolved **when it is read**, in the dataset
(`crates/oxplow-db/datasets/code_relation.sql`), against the reading
stream's recorded tree: an import is `exact` (its first candidate the
stream has — any file, not only one with definitions — else the crate root
its suffix names), `external` (nothing to look for, or a Rust name that is
no local module and no workspace crate: a dependency) or `unresolved`
(candidates, none there). An import with nothing to look for keeps what
collection decided.
So the same stored version resolves differently in two worktrees, and a
target added or removed shows at once. A file the snapshot doesn't keep
(generated, ignored) is never a target. A lookup seeks the stream's tree
rows (`recorded_file`) by key, or by name for a crate root. Each lookup is a join condition,
so it runs once per row; a stream's whole relation set reads in tens of
milliseconds (`performance.md` "Code structure by file version"). Stored,
not live: a page draws a graph from these rows in the reader's stream; the
language servers' answers stay live for the agent. A change to
`resolve.rs`'s rules changes what collection stores: bump `INDEX_READS`.

### Resolving a ref

`crates/oxplow-app/src/symbol_resolve.rs`, RPC `resolve_symbol { stream_id,
symbol } -> Option<SymbolLocation { path, line, col, revision, versionGone }>`:

- A current ref is its `v_symbol` row.
- A pinned URI (`rev=snap:<id>`, `rev=git:<sha>`) re-extracts the file at that
  revision, reading `path` and the `symbol` id as the URI gives them.
- A pin whose version is gone, or no longer holds the symbol, falls back to
  the current symbol with `versionGone`.

`symbol_resolve::anchor` is the read for a page that explains code (a
loader's `anchors:`): where a symbol URI's definition is now in the
stream's worktree, or a file URI's `#lines=`, and an `AnchorState`. Both
sides are read the same way — the file as the worktree has it now, and as
it was at the pin, each parsed and the definition found by its id — never
the index, which lags the worktree until a snapshot. The text is compared
line by line without trailing spaces: `current` or `changed`; `pin_gone`
when the pinned version or the symbol in it is gone, `missing` when the
symbol or file isn't there, `unpinned` with no `rev=`. A path that leaves
the worktree, or a URI that isn't a symbol or a file range, is refused (the
loader marks that row `invalid`). `AnchorReads` keeps each file's text and
parse for one page run, and parses in `spawn_blocking`.

The desktop's `openSymbol` (`window/useWindowOpeners.ts`) opens a current symbol in the editor at
its line, a pinned one in the file viewer at that revision (no line jump
there), and on `versionGone` shows an error notice and then the current one.
`ref_resolver` titles a pinned ref from its current row.

### Language servers

Live only: definition, references, hover, call hierarchy, document and
workspace symbols (the editor outline and the MCP `code_*` tools). None of
them read `v_symbol`. See `.context/lsp.md`.

## Listing units (the generic structure surface)

"List the functions / classes / modules / packages that make sense for a
language":

- **Tree-sitter (deterministic, offline)** — `oxplow_code_metrics::list_units(languages, path, source)`
  returns `Vec<CodeUnit>` (`kind` ∈ function/class/module/package, `name`,
  `container_path`, line span). It is a projection of `extract`: the
  function-like, class-like and module definitions, with the definition's
  container as `container_path`. The **package** is path-derived and only
  emitted when the language declares `UnitKind::Package` (Go, Java). Exposed
  to the agent as the fallback of the **`oxplow_code_symbols`** MCP tool (a file no
  language server serves is read live, uncommitted edits included, and the
  answer says `source: tree_sitter`); `v_symbol` holds the captured ones. Works
  for every parseable language of the enabled packs.
- **LSP (any server-backed language)** — the `oxplow_code_symbols` (a file, preferred
  over the tree-sitter fallback when a server runs) and `oxplow_code_workspace_symbols`
  MCP tools, and definition, references, hover and call hierarchy, answer for
  *any* configured LSP language, not just the tree-sitter set. See
  `.context/lsp.md`.

These are the substrate the Metrics package/dimension roll-up builds on:
`SqliteMetricStore::dimension_rollup_for_metric` sums a per-file metric's
latest values by **package** (directory) or any per-file `dims_json` key
(e.g. **language**) — the `metric_subject` package grain made concrete. A
slice by dimension is `metric_grid(…, dim)` in SQL; a per-package or
per-language view is page or agent work.

## `v_language`

`v_language` (`language_decl`, V56) lists every language every *loaded*
extension declares, on or off: `id`, `title`, `extension`, `enabled` (the
declaring extension is on), `analyzable` (it has a grammar), `extensions`,
`aliases`, `lsp_ids` (JSON arrays), `lsp_package`, `monaco` and `facets` (JSON:
`imports`, `merge`, `duplication`, `starter`, each 0 or 1, read from its
`analysis.yaml`). It is restated whole with each activated generation
(`extension_generation.rs`, from the catalog snapshot, which holds the
disabled extensions' declarations too), so a pack that is off is listed.

- The desktop's Mason suggestion (`apps/desktop/src/lspSuggestions.ts`)
  and Settings → Extensions' suggested servers read `lsp_package` there;
  the hand-made mirrors are gone.

## Test conventions

What makes a test is data, not core's code: an extension's
`test_conventions:` (`{ id, languages?, paths?, containers?, functions?,
assertions?, skips? }`; `extension/extensions/test_conventions.rs`).
oxplow-foundation declares the rules that hold in any language (`*.test.*`
and `*.spec.*` files, `test/` and `tests/` folders, `Test*` / `*Test` /
`*-test` containers, `test_*` / `Test*` / `Benchmark*` / `Example*`
functions, `assert*` and `expect(` assertions, `.skip` / `.todo` / `xit(`
skips); each pack declares its own (Rust `test_*.rs` and `#[ignore`, Python
`test_*.py`, Go `*_test.go` with `t.Error*`, `t.Fatal*`, `require.<Name>`
and `t.Skip*`, Clojure `*_test.clj[c]`, Java `@Disabled` / `@Ignore`).

- `languages` limits a convention to files of those language ids (a file's
  language is the one `languages:` gives its path); absent, any file. An id
  nobody declares is a warning at the entry's line (the pack may be off).
- `paths` are globs, as `oxplow.testing.testPaths` (`*` stays in a folder,
  `**` crosses). `containers` and `functions` are name patterns matched
  against a whole name: `*`, `?` and `[A-Z]`, so `Test*`'s "followed by an
  uppercase letter, `_` or nothing" is `Test`, `Test_*`, `Test[A-Z]*`.
  `assertions` and `skips` are regular expressions; every match on a code
  line counts once (a span two conventions both match counts once), and the
  comments the path's language declares (`comments:` on its `languages:` entry)
  are left out; a path in no language has none stripped.
- A bad glob, name pattern or regex is an error at the entry's line.
- **The engine is core's** (`crate::test_conventions`): `TestConventions`
  is built from the enabled extensions at each activation, swapped into
  `svc.test_conventions` beside `svc.languages`, and read by change analysis
  (`TestPaths`, which adds `oxplow.testing.testPaths`); a manifest is never
  read per file. A pack that is off contributes nothing.

## Adding a language (the checklist)

1. **A pack**: an extension with a `languages:` entry (a shipped one in
   `extensions/oxplow-<pack>/`, added to `BUNDLED`, `build.rs` and the debug
   `generated` functions in `bundled_extensions.rs`, `namespace: oxplow`).
2. **Its grammar**: a shipped pack's is a workspace crate named in
   `native_grammar` (or a `.wasm`, as Clojure's); anyone else's is a `.wasm`
   built with `oxplow extension grammar build`.
3. **`analysis.yaml`**: the node kinds and strategies above (the load check
   refuses a node kind the grammar doesn't have).
4. **`symbols.scm`** (and `symbols.yaml`): the captures in "Symbols" above.
5. **Its test conventions**: `test_conventions:` (a test-file name, the
   assertion and skip forms), with a fixture in the pack.
5b. **Say how the editor and the checks read its files**: `editor: { monaco }`
   (every pack declares it, even where the fallback would agree, so a pack is
   complete on its own), `comments:` and `keywords:` (they sit on the
   declaration, not in `analysis.yaml`, because a language known only by its
   server has comments and keywords too). Core knows none of them: the
   assertion counter strips the path's language's comments
   (`oxplow_code_metrics::strip_comments`: a language with a grammar drops
   the grammar's comment nodes, kinds containing "comment", so a `/*` or `#`
   inside a string stays code; one without strips its `comments:` markers,
   skipping `"` and `'` strings, a string left open ending at its line), `unused.star`
   skips its keywords, the editor reads its Monaco id. The one table core
   keeps is `oxplow_domain::language_id` — the editor's highlighting for
   extensions *no enabled pack declares* (Monaco's own ids: kotlin, sql, …);
   a declared `editor.monaco` always wins, and no oxplow analysis language
   relies on it. A third party needs no core edit.
6. **Optional**: `starter:` (the metric scaffold's sample), `lsp:`, the merge
   and import facets, its idiom metrics (fact collectors), and the Monaco id /
   icon in `apps/desktop/src/editor-language.ts`.

## Status

Live: languages from extensions, the shipped packs with native grammars and
Clojure's WebAssembly one, the LSP symbol surface, generic unit listing, and
tree-sitter symbols with their index, and a third-party example pack,
`examples/extensions/elixir-pack/` (its own namespace, a wasm grammar with a
C scanner, `forms:` analysis, symbols, test conventions, fixtures; the SDK's
`every_example` test checks it).

**Known limits of `forms:`** (found writing the Elixir example): the form
strategies are Clojure-shaped. A call-based language gets no parameter count
(it reads Clojure's argument vector), `form_meta` visibility knows only
`defn-` / `^:private` (so Elixir's `defp` is `unknown`), `form_string` docs
read a string literal (not an `@doc` attribute), and a decision kind can't
filter a `binary_operator` by its operator (`and` / `or` add nothing). Each
is a new strategy in core when a pack needs it.
