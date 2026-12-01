# oxplow-lua

What oxplow knows about Lua, as a language pack that ships with oxplow and turns itself on when the project has Lua files (`enabled_when`).

- `languages:` in `extension.yaml` declares `lua`: the file extensions and the Mason package of its language server. It has no grammar, so nothing parses it: oxplow knows it by its server only.
