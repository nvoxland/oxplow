# oxplow-linux

What oxplow knows about Linux, as an extension that ships with oxplow and turns itself on when oxplow runs on Linux (`enabled_when: { platform: [linux] }`; turn it off with `oxplow.extensions.oxplow-linux.enabled: false`).

- `file_kinds:` marks the files Linux writes beside a project's own as `build-output`, so oxplow doesn't track them.
