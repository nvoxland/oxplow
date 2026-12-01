# oxplow-ruby

What oxplow knows about Ruby, as a language pack that ships with oxplow and turns itself on when the project has Ruby files (`enabled_when`).

- `languages:` in `extension.yaml` declares `ruby`: the file extensions and the Mason package of its language server. It has no grammar, so nothing parses it: oxplow knows it by its server only.
- `test_conventions:`, `file_kinds:` and `run_patterns:` name this stack's spec files and skips, Gemfile and lockfile, RuboCop and RSpec files, and `rspec`.
