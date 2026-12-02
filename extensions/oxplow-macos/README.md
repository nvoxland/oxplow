# oxplow-macos

What oxplow knows about macOS, as an extension that ships with oxplow and turns itself on when oxplow runs on macOS (`enabled_when: { platform: [macos] }`; turn it off with `oxplow.extensions.oxplow-macos.enabled: false`).

- `file_kinds:` marks the files macOS writes beside a project's own as `build-output`, so oxplow doesn't track them.
