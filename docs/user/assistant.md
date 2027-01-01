# The assistant

EVB Viewer can host an AI assistant that operates the open document for you. It
is optional, it is off when you install the app, and the offline features never
use it.

## What it never does

- It is off by default. The setting is `assistantPanelEnabled` and it ships
  disabled. While it is disabled, the app refuses to start an assistant runtime
  at all.
- The app ships no API key and runs no service of its own. You sign in with your
  own Codex, Claude, or Pi provider account, and usage is billed to that account.
- Scan cleanup, OCR, search, export, and annotation never call it. You can use
  the whole document workflow with the assistant switched off for good.
- Your documents are never uploaded in bulk. The assistant asks for the pages it
  needs through the same document capabilities listed in
  [connecting an MCP client](mcp-clients.md), one bounded request at a time.

## Turning it on

1. Open Settings and enable the assistant panel.
2. Make sure a provider is signed in. EVB uses the command-line tools you
   already have, with their own logins:
    - **Codex** uses the installed Codex CLI's official app-server protocol and
      your `~/.codex` login. Install Codex and sign in with `codex login` first
      (setting `CODEX_HOME` for custom or shadow homes).
    - **Claude** uses Claude Code and your `~/.claude` login. Install Claude Code
      and sign in there first. A Claude subscription and an Anthropic API key
      both work.
    - **Pi** (added via **Add provider** in Settings) uses the installed `pi` CLI's
      RPC mode (`pi --mode rpc`) and your `~/.pi/agent` (or custom
      `PI_CODING_AGENT_DIR`) provider logins/API keys. EVB disables Pi's built-in
      tools, user extensions, skills, and context files and loads only EVB's
      document MCP tools, failing closed if any other tool is active.
3. Open the panel from the toolbar, and open a document.

Usage is billed to whichever account the provider is signed in with.

Disabling the setting hides the panel and shuts down the embedded runtime.

## Provider instances

Settings lists the provider instances the assistant can use in a master-detail
**Providers** panel. Out of the box, EVB provides one default slot for **Codex**
and one for **Claude**, using each CLI's installed executable on `PATH` and
native home (`~/.codex` and `~/.claude`). EVB does not scan `PATH` for wrapper
scripts, never reads another application's settings, and bundles or downloads
neither CLI.

Toggle any provider's **Enabled** switch to turn it on or off immediately.
Modified default slots can be restored with **Reset**; custom instances can be
removed with **Delete**.

Use **Add provider** to add another account, proxy route, or custom setup:

- **Display name** and optional **Accent color**: label and badge shown in
  Settings and in the model picker.
- **Binary path**: the `codex`, `claude`, or `pi` executable to run. Empty uses the
  default executable found on `PATH`. On Windows, `.exe` and `.cmd` executables
  are supported; PowerShell `.ps1` scripts cannot be launched directly, so point
  to an `.exe` or `.cmd` binary instead.
- **CODEX_HOME / CLAUDE_CONFIG_DIR / PI_CODING_AGENT_DIR path**: the directory holding that
  instance's login and settings. Codex also supports a **Shadow home path**,
  which shares sessions and configuration with `CODEX_HOME` while keeping its
  own `auth.json` login.
- **Launch arguments** and **Environment variables**: such as a proxy's
  `model_provider` override or `ANTHROPIC_BASE_URL`. Mark a value sensitive
  (lock icon) and EVB stores it in your system's credential store and never
  shows it again. If you upgraded from an older Electron build, re-enter any
  previously saved sensitive values once so the native app stores them in your
  OS keychain.
- **Models**: star favorites, hide reported models from the picker, or add
  custom model slugs for this instance.

EVB never copies or links logins from other tools. Whatever an instance's own
configuration adds—such as MCP servers, plugins, or shell access—the assistant
receives only EVB's document tools.

## Choosing a provider and a model

The picker in the composer lists every enabled instance with the models that
setup reports. It never adds a model from a built-in list. If a saved model is
no longer reported, EVB selects that setup's reported default or first model.
Effort and speed choices also come from the reported capabilities.

- **Instance and model.** Switch at any time. Each open tab keeps a separate
  chat per instance while that document stays open. A cheaper model is usually enough for navigation, search,
  and bookmark work; save the stronger one for reading many pages and
  rebuilding structure.
- **Reasoning effort** and **speed**, where the model supports them. Higher
  effort costs more and takes longer. Raise it for a task that has to read and
  compare a lot of pages, and leave it low for everything else.

## Using it

Chats belong to the open tab and are ephemeral. Each open tab keeps its own
conversation while its document stays open (including across Save As),
switching tabs switches the chat with it, and **New chat** starts a fresh one
for the current tab. Closing the tab, replacing its document, or quitting EVB
Viewer discards the thread so reopening a document always starts clean. With no
document open there is nothing to talk about, and the panel says so.

The empty panel offers three presets: **Add bookmarks**, **Number pages**, and
**Do both**. They are a good way to see how it works before you write your own
request. Changes made by a preset stay unsaved for your review.

While a turn is running you can still type and send. The current turn is
interrupted and your message waits above the composer. Expand the list if
several messages are waiting, or remove an individual waiting message with ×
(its text and images return to an empty composer or are kept to restore).
Waiting messages you typed one after another are combined into the next turn so
follow-up corrections arrive together. A preset, or a message sent after you
changed the provider, model or other chat settings, starts its own turn. **Stop** interrupts outright. Each turn shows the
tools it called.

Claude streams each text message incrementally and keeps each completed message
as a separate item, so progress stays alongside the final answer. Tool activity
appears while it works, and each tool shows its own success or failure as soon
as its result arrives, even while the turn continues.

You can paste or attach images to a message, which is the fastest way to ask
about a page that is rendering oddly. You can attach images to a message sent
while a turn is running; the message steers the turn.

## When a provider does not answer

The conversation and the composer stay on screen, and the panel says what is
wrong with the selected instance, in that provider's own words:

- **Not installed**: install the provider on this machine, or set its existing
  executable in Settings, then Refresh.
- **Sign in**: the instance has no login. Sign in through the provider CLI (`codex login`, `claude auth login`, or `pi` + `/login`, setting `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, or `PI_CODING_AGENT_DIR` for custom homes), then use **Refresh**.
- **Did not answer**: Codex allows 30 seconds from spawn to `initialize` and
  20 seconds per follow-up request; Claude and Pi allow 20 seconds per status
  request, and CLI `--version` checks time out after 3 seconds. On expiry EVB
  reports the provider as not answering. A provider that refreshes an expired
  login cannot do so without network access, so check the connection, or switch
  to another instance meanwhile.
- **Desktop app required**: the browser build has no assistant. It uses local
  tools that a web page cannot run.

After installing a provider or signing in, use **Refresh**. After changing
your shell environment, restart EVB. The app does not watch your shell.

If a reply fails, a readable message appears where the reply would be. EVB
removes credentials and endpoint addresses from provider failures. Transient
failures carry retryability information; EVB does not retry automatically.

## What to ask it

The assistant is most useful on scanned books, where the structure has to be
rebuilt by reading the pages.

- Rebuild the outline from the book's printed table of contents.
- Apply page labels so the viewer's page numbers match the printed ones.
- Find every mention of a name across a long scanned volume.
- Report which pages have a thin or missing OCR text layer.
- Summarize a chapter, or pull the figure captions out of one.

It can also do the ordinary things: navigate, search, read a page, add a note,
and add bookmarks.

## Where it runs

The embedded assistant runs the selected instance's provider as a child
process limited to EVB's document tools, and talks to the document over a
private loopback server on a random port behind a bearer token. Each request is bound to one
window, one tab, one document, and one revision, so an assistant in one window
cannot read or change a document in another.

When EVB is opened from a desktop launcher (such as the Dock, Finder, or a
Linux application menu) without a terminal environment, the app reads your
interactive login-shell environment once on macOS and Linux, with a five-second
limit. Discovery uses that `PATH`, and provider launches and metadata probes
inherit the same environment before applying setup overrides. A terminal launch
keeps its inherited environment. If the shell read fails, EVB uses the inherited
environment. Shell environment changes take effect after restarting EVB. Values
stay in process memory only and are never logged or written to disk.
