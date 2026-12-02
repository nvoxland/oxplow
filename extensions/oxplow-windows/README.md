# oxplow-windows

What oxplow knows about Windows, as an extension that ships with oxplow and turns itself on when oxplow runs on Windows (`enabled_when: { platform: [windows] }`; turn it off with `oxplow.extensions.oxplow-windows.enabled: false`).

- `file_kinds:` marks the files Windows writes beside a project's own as `build-output`, so oxplow doesn't track them.
