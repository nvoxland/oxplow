# Testing an external provider

An extension with an **external provider** (`providers:` — a program that
   connects an outside system, such as an issue tracker; private
   extensions only) is tested with `$OXPLOW_BIN extension test <name>`:
   `$OXPLOW_BIN extension new provider <name> [--capability <cap>]` scaffolds
   one (its `provider.json` declarations from the capability's contract, a
   stub `bin/provider` to replace, and the fixtures).
   The test runs `check`, then the provider: its `initialize` must equal
   `provider.json`, its `check` must accept `fixtures/provider-<id>.yaml`'s
   `config`, each intent example's fixture (`when: { command, input }`,
   `expect`, `$any` matching anything) is invoked, every message must
   match the protocol, the session must match the golden
   `fixtures/transcripts/<id>.jsonl` (`--bless` writes it when a change is
   intended — commit it), and its capability's conformance suite must pass
   (a `filesystem`'s reads files it already holds, so give
   `provider-<id>.yaml` a `config` that lists at least one; a `writable` one
   is left with an `oxplow-conformance.txt`, so test on a scratch place).
   A `resources:` entry may add `searchable: <model>` (a model of yours
   with `uri`, `title`, `body`): its rows are then found by the launcher's
   search and open on the resource's renderer. Add a `name` column when
   what a person types for a row isn't its title (the title is longer):
   a query that is or starts the name ranks first.
   An effect's `on:` (and a collector's `on: [...]`) may
   name another extension's event type (`acme_pr.merged`): `check` warns,
   and the extension shows an error while no enabled extension registers
   that type. The payload you get is at the owner's newest version.
   A provider's `credentials:` entry is the name of an `x-secret` property of
   the extension's `configuration:` (the person pastes its value, for the
   extension or for one connection) or `{ name, oauth: { authorize_url, token_url, client_id,
   scopes } }` (the person signs in on Settings → Integrations; oxplow
   runs the flow and renews the token, and your program reads the access
   token from the env var of that name — answer `Auth` (-32002) when the
   service refuses it and oxplow renews it and calls again). You can't
   sign in or set a credential yourself.
   The extension declares `process.run` (and its `network`
   hosts and `secrets`), which a person approves when it is deployed, and
   enables the provider in Settings → Integrations; you can't do either.
   `$OXPLOW_BIN extension new provider` scaffolds a complete one (manifest,
   `provider.json` and a fake program): change its shape.
