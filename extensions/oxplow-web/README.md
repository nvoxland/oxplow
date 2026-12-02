# oxplow-web

What oxplow knows about HTML and CSS, as a language pack that ships with oxplow and is on unless you turn it off (`enabled_when: always`).

- `languages:` in `extension.yaml` declares `html`, `css`: the file extensions and the Mason package of its language server. It has no grammar, so nothing parses it: oxplow knows it by its server only.
