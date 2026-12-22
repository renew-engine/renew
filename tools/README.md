# Developer tools

Use [renew-cli](cli) from the root of a renew 0.3.0 checkout with Rust 1.97 or newer.

```sh
cargo run --locked --bin renew -- templates
cargo run --locked --bin renew -- modules
cargo run --locked --bin renew -- check
```

## Create or automate a game

- [Project templates](cli/templates) include runnable 2D, 3D, UI and headless games.
- [Getting started](cli/templates/GETTING-STARTED.md) covers running, testing and capturing a project.
- [renew-mcp](mcp) exposes the project tools to an MCP client over standard input and output.
  Start it with `renew-mcp --root /path/to/game` after installation.

## Test the engine

The [Vulkan fault layer](vk-fault-layer) exercises renderer error paths.
The [CI scripts](ci) drive Android and iOS checks. The [shell tests](tests)
cover the Android lifecycle harness.

[Engine crates](../crates) · [Samples](../samples) · [Contributing](../CONTRIBUTING.md)

## Publish the MCP listing

Once the matching `renew-mcp` version is on crates.io, a maintainer can run
[Publish MCP server](../.github/workflows/publish-mcp.yml) on `main` with the exact version.
It checks the package index and [server metadata](mcp/server.json), then signs in through
[GitHub Actions OIDC](https://modelcontextprotocol.io/registry/github-actions).
The workflow runs only on manual dispatch.
