# renew-mcp

A [Model Context Protocol](https://modelcontextprotocol.io) server for games built on renew, the
free and open-source game engine in Rust. It speaks JSON-RPC over standard input and output. An MCP
client, such as an AI coding assistant, can use it to create a project from a template, build and
test it with summarised diagnostics, run it headless, capture a screenshot (returned as an image),
compare the digests of repeated runs, process assets, and read the engine's crate documentation.

- MCP Registry name: `mcp-name: io.github.renew-engine/renew-mcp`

## Install from source

Use Rust 1.97 or newer. From the root of the renew 0.3.0 checkout, run

```sh
cargo install --locked --path tools/mcp
renew-mcp --help
```

For a registry install, check [available versions](https://crates.io/crates/renew-mcp) and pin the release with
`cargo install --locked --version 0.3.0 renew-mcp`.

The `renew-mcp` package builds a single executable. It calls the `renew-cli`
library directly, so the server can run without a separate `renew` executable.
It includes the `3d`, `2d`, `ui` and `headless` templates and the getting-started
guide. The crate documentation tools read a local engine checkout.

Configure the client to launch the server with the game directory as its
root. Set `--engine` to the checkout to use for documentation and local
project dependencies.

```sh
renew-mcp --root /path/to/my-game --engine /path/to/renew
```

`renew-mcp --help` lists the flags: `--root <dir>` (default: the working directory), `--engine <dir>`
(the checkout whose crate documentation is served; found above or beside the root, or where the
server was built, when not given), `--timeout-secs <n>` (default 900) and `--allow-network`.

## What it does on your machine

| Limit | Detail |
|---|---|
| Files | Every path a tool takes is relative to `--root`, passes the asset system's path check (`renew_assets::rooted_path`: no `..`, no absolute or drive paths, no device names), and is checked again after links are resolved. Tools write only under the root and in cargo's own build directory. |
| Processes | The only child processes are `cargo` (check, build, test, metadata) and the project's own binary (headless and capture runs). No shell runs. Each process has a time limit (the server's `--timeout-secs`, or a tool's `timeout_secs`, at most an hour), and the server keeps at most 1 MiB of each output stream. |
| Network | cargo runs with `--offline` unless the server was started with `--allow-network`, so dependencies must already be fetched (`cargo fetch` in the project). |
| Input | A message is at most 8 MiB. Malformed JSON, wrong types and unknown arguments get error responses; the server keeps running. |

## Tools

| Tool | What it does |
|---|---|
| `engine_info` | engine version, engine checkout, project root, supported protocol revisions |
| `list_crates` | every engine crate with purpose, maturity, simulation flag and features |
| `search_docs` | README and API-summary lines containing all the query's terms |
| `crate_api` | one crate's README and API summary |
| `list_templates` | the project templates |
| `create_project` | a new project from a template (refuses a non-empty directory) |
| `check_project` | `cargo check`, errors and warnings summarised (at most 50) |
| `build_project` | `cargo build`, diagnostics and executables |
| `test_project` | `cargo test`, counts, failing tests, diagnostics |
| `run_headless` | build, run `--headless --ticks N`, the run report and digest |
| `capture_screenshot` | build, run in capture mode, the PNG as image content |
| `determinism_check` | several headless runs, digests compared |
| `import_model` | glTF/GLB/OBJ/STL/PLY to the cooked model or mesh blob |
| `process_texture` | resize, mip chain, BC1/3/4/5 compression, format conversion |
| `pack_atlas` | a directory of images into one atlas and a rectangle table |
| `bake_font` | a glyph atlas (coverage, SDF or MSDF) and glyph metrics |
| `bake_navmesh` | a navigation mesh from a level model, as OBJ |
| `build_pack` | an indexed asset pack (LZ4, RLE or stored entries) |
| `inspect_asset` | identify a file and report what it holds |

Each result has a text summary, the same facts as `structuredContent` (also serialised as a second
text block), and `isError` when the operation failed. Long operations send
`notifications/progress` when the request carries a `progressToken`, and log lines
(`notifications/message`) when a log level was asked for; `notifications/cancelled` stops a call
and kills its child process.

Resources: `renew://guide/getting-started`, `renew://crate/<crate>/readme`,
`renew://crate/<crate>/api`, `renew://template/<template>/<file>`.

Prompts: `start_3d_game`, `add_physics`, `add_hud`.

## Protocol

The server implements revision `2026-07-28` (per-request `_meta` with protocol version and client
capabilities; `server/discover`; `resultType` and caching hints on results) and also serves clients
of `2025-11-25`, `2025-06-18`, `2025-03-26` and `2024-11-05`, which open with `initialize`
(`ping` and `logging/setLevel` work there). Messages are newline-delimited on stdio; diagnostics go
to standard error only.

## Client configuration

Project-scoped file (`.mcp.json` in the project; every project made by `renew new` has one):

```json
{
  "mcpServers": {
    "renew": { "command": "renew-mcp", "args": ["--root", "."] }
  }
}
```

A client with a user-level JSON `mcpServers` map (most desktop and editor clients) takes the same
entry, with `--root` set to the project's absolute path:

```json
{
  "mcpServers": {
    "renew": { "command": "renew-mcp", "args": ["--root", "/path/to/my-game"] }
  }
}
```

A client that registers servers from the command line:

```sh
<client> mcp add renew -- renew-mcp --root /path/to/my-game
```

A client configured in TOML:

```toml
[mcp_servers.renew]
command = "renew-mcp"
args = ["--root", "/path/to/my-game"]
```

## Registry metadata

The package includes `server.json` for `io.github.renew-engine/renew-mcp`.
It identifies the Cargo package `renew-mcp` version `0.3.0` and its stdio
transport. Registry submission is a separate step from installing the server.
