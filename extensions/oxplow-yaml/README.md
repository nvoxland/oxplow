# oxplow-yaml

What oxplow knows about YAML, as a language pack that ships with oxplow and is on unless you turn it off (`enabled_when: always`).

- `languages:` in `extension.yaml` declares `yaml`: the file extensions and the Mason package of its language server. It has no grammar, so nothing parses it: oxplow knows it by its server only.
