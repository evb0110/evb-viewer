# Connecting an MCP client

While EVB Viewer is running, it can expose the open document to outside agents
over the Model Context Protocol. Claude Code, Cursor, and other MCP clients can
then read pages, search, and drive the viewer.

This is off by default, and it is separate from the
[in-app assistant](assistant.md). Turning one on does not turn on the other.

## Enabling it

Open Settings, turn on External MCP, and confirm that outside programs may
access your open documents. The app starts a local server and, if the Codex CLI
is installed, registers itself in your global Codex configuration. Switching it
off ends access; a Codex entry you changed yourself may need to be removed
manually.

## Connecting

The server binds to loopback only.

| Build        | Server name      | Default port |
| ------------ | ---------------- | ------------ |
| Packaged app | `evb_viewer`     | `38671`      |
| Development  | `evb_viewer_dev` | `38672`      |

Override the port with `EVB_MCP_PORT`. Requests are JSON-RPC over `POST` to the
same address, and `GET /health` returns the server identity along with the
tools, resources, and prompts it offers.

Every request needs the header `Authorization: Bearer <token>`. The app creates
the token as needed and keeps it in `agent-mcp/bearer-token` in its user data
folder; setting `EVB_MCP_TOKEN` before launch uses that value instead. The Codex
registration made from Settings includes it.

Point any HTTP MCP client at `http://127.0.0.1:38671`. For clients that speak
stdio rather than HTTP, run the EVB Viewer executable itself with
`--mcp-proxy` and set `EVB_MCP_URL` (for example `http://127.0.0.1:38671`) and
`EVB_MCP_TOKEN` in the client's environment. Settings → External MCP includes a
built-in setup guide with copyable commands and JSON snippets for Codex, Claude
Code, and Cursor. Older Electron proxy configurations are recognized if they
still point to the installed executable. If the client cannot connect, use the
setup guide and reconnect it.

## What the tools cover

Fourteen advertised tools, in five groups, plus resources and prompts.

- **Workspace**: list open documents, snapshot panes and tabs, activate a tab,
  go to a page.
- **Reading**: read pages, read page text, inspect text coverage, check
  document readiness and preparation hints, read the table of contents.
- **Search**: search a document with `evb_search_document`, or use the
  `document.search` capability. The older open-document search alias is still
  accepted but no longer advertised separately.
- **Document structure**: annotations, notes, bookmarks, page labels, opening
  page, rebuild verified bookmarks, number pages from printed page numbers.
- **Capabilities**: list and describe the semantic actions the viewer exposes,
  run one, and poll a long-running job.

The capability registry is deliberately indirect: `evb_list_capabilities` and
`evb_describe_capability` keep the top-level tool list small while still
exposing annotation, note, bookmark, page-label, OCR, UI, file, export, page,
history, search, and navigation actions.
