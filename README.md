# codex-switcher

`codex-switcher` is a small Rust CLI for switching Codex CLI model providers.
It manages provider entries in `~/.codex/config.toml`, stores provider API keys locally, and updates `~/.codex/auth.json` to activate the selected provider.

Repository: https://github.com/pynickle/codex-switcher

## What it does

- Add a provider interactively
- Switch the active provider interactively or by ID
- Remove a provider interactively or by ID
- List configured providers and show the current one
- Optionally update a named profile when switching providers
- Sync existing `.codex/agents/*.toml` `model_provider` values when switching providers

## Installation

Install from crates.io:

```bash
cargo install codex-switcher
```

Install from source:

```bash
cargo install --path .
```

This builds the `cxs` binary.

## Requirements

- Rust 2024 edition toolchain
- Windows environment with `USERPROFILE` set
- Access to the local Codex config directory under `~/.codex`

## Usage

```bash
cxs add
cxs list
cxs use
cxs use --provider my-provider
cxs use --provider my-provider --profile default
cxs use --provider my-provider --no-agent-providers
cxs remove
cxs remove --provider my-provider
cxs remove --provider my-provider --no-agent-providers
```

### Commands

- `add`: interactively add a provider and save its API key
- `use`: switch the active provider, sync agent provider settings by default, and write the selected key to `auth.json`
- `remove`: remove a provider, delete its saved API key, and clear references if it is the current provider
- `list`: print configured providers and mark the current one

### Paths Used

- `~/.codex/config.toml`: provider definitions and active provider
- `~/.codex/cxs-provider-keys.json`: local provider key store
- `~/.codex/auth.json`: active Codex auth state

You can override these paths with:

```bash
cxs --config <path> --keys <path> --auth <path> <command>
```

## Notes

- Provider entries are stored under `model_providers`.
- Switching a provider updates `model_provider`, and can also update a profile-specific provider value.
- Switching a provider also updates existing `model_provider` keys in `.codex/agents/*.toml`; pass `--no-agent-providers` to skip this.
- Removing a provider deletes it from `model_providers` and removes its API key from the key store.
- Removing the current provider also clears top-level `model_provider`, matching profile references, agent `model_provider` values that pointed at it, and the active API key in `auth.json`.
- The key store is a plain JSON map keyed by provider id.

## Development

```bash
cargo test
cargo run -- --help
```

## License

codex-switcher is licensed under AGPL-3.0-or-later. See [LICENSE](LICENSE).
