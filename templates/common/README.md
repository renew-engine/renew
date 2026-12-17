# {{title}}

A game on the renew engine, created from the `{{template}}` template.

```sh
cargo run                                     # play in a window
cargo run -- --headless --ticks 600           # simulate 600 ticks without a window; prints the digest
cargo run -- --shot shot.png --ticks 120      # render tick 120 offscreen to a PNG
cargo test
```

The engine: {{engine_source}}.

`AGENTS.md` (and its copy `CLAUDE.md`) summarises the commands and the engine's conventions for
coding assistants; it is also a short reference for people.

## The `renew-mcp` server

`renew-mcp` is a Model Context Protocol server (stdio) that exposes this project to an MCP client:
build, test, headless runs, screenshots, determinism checks, asset processing and the engine's
documentation. It only reads and writes inside the directory it is given with `--root`, runs no
shell commands, and limits the time and output of every build and run.

Install it once (from an engine checkout):

```sh
{{mcp_install}}
```

`.mcp.json` in this directory registers it for clients that read project-scoped server files:

```json
{{mcp_json}}
```

Other clients take the same command in their own configuration: the server is started as
`renew-mcp --root <this directory>`{{mcp_engine_arg}} and speaks MCP over standard input and
output. Two examples:

- A client with a JSON `mcpServers` map (most desktop and editor clients): add the `renew` entry
  above to that map, with `--root` set to this directory's absolute path.
- A client configured in TOML: a server table with `command = "renew-mcp"` and
  `args = ["--root", "<this directory>"]`.
