# DevDeck (Rust)

A native desktop rewrite of DevDeck — the local project hub for dev servers,
git, pull requests, agent runs, shared agent memory and project design graphs.
Pure Rust with [egui](https://github.com/emilk/egui)/eframe: one binary, no
Node server, no browser tab.

## Run it

```sh
cd devdeck-rs
cargo run --release
```

First build takes a few minutes (egui, postgres, TLS); after that it's quick.

To get a double-clickable app in `~/Applications`:

```sh
./scripts/bundle-macos.sh            # builds target/release/DevDeck.app
./scripts/bundle-macos.sh --install  # …and copies it to ~/Applications
```

That bundle is just the binary: it still uses your `~/dev/agent-log-db` and
`~/dev/clawd` checkouts and whatever `node` is on your PATH.

## Release build (one self-contained app)

```sh
./scripts/release.sh            # → target/dist/DevDeck-<version>-<arch>.dmg
./scripts/release.sh --no-clawd --no-explorer
```

The release `.app` carries everything the Memory pipeline needs:

```
DevDeck.app/Contents/
  MacOS/DevDeck                 the Rust app
  Resources/runtime/node        pinned Node (scripts/release.env)
  Resources/agentlog/           agent-log-db: hooks, MCP server, drainer, embedding model
  Resources/explorer/           agent-log-db/web, built (`next start`)
  Resources/clawd/              clawd task workers
  Resources/release.json        versions and commit SHAs of every component
```

Sibling projects are pinned in `scripts/release.env`. A local checkout is
exported with `git archive`, so only committed files are built and `.env`
files never end up in the bundle. In CI (`CI=1`) they are cloned instead.
Each build is for the host's architecture only, because `node_modules`
contains native addons. Set `DEVDECK_SIGN_IDENTITY` and `NOTARY_PROFILE`
(or `NOTARY_KEY`/`NOTARY_KEY_ID`/`NOTARY_ISSUER`) to sign and notarize.
`.github/workflows/devdeck-release.yml` does the same on a `devdeck-v*` tag.

When it runs from a release bundle, DevDeck:

- **starts the explorer and clawd** on launch, if their ports are free, and
  stops them on quit. **Memory → Services** has Start/Stop and logs for each.
  They get the agent-log env, plus `~/.devdeck/<name>.env` if present.
- **writes `~/.devdeck/bin/agentlog-node`** on every launch. This launcher
  runs the bundle's Node on the bundle's agent-log-db scripts, so Claude
  Code's hooks and MCP config don't change when the app is moved or updated.
- **Memory → Setup** imports the secrets from `~/dev/agent-log-db/.env`, or
  takes them by hand, and saves them to `~/.devdeck/agentlog.env` (0600). It
  then installs the Claude integration: it rewrites the agent-log hook
  commands in `~/.claude/settings.json` to use the launcher (backup in
  `settings.json.devdeck-bak`) and re-registers the `agent-log-db` MCP server
  at user scope through `claude mcp`.

Database migrations are not run by the app. The shared Neon database is
expected to be migrated already (`npm run migrate` in agent-log-db).

### Cutting a release

1. Bump `version` in `Cargo.toml`.
2. Update the pins in `scripts/release.env` if agent-log-db or clawd moved.
   Each ref is a full commit SHA and must exist on GitHub, because CI clones
   the repos instead of reading your checkouts.
3. Build and try it locally first: `./scripts/release.sh`, then open the
   `.dmg`, drag the app somewhere outside `~/dev`, and check Memory → Setup,
   Memory → Services and that new log entries arrive.
4. Push a tag: `git tag devdeck-v<version> && git push origin devdeck-v<version>`.
   The workflow builds the arm64 `.dmg` and attaches it to a GitHub Release.

Repo secrets the workflow reads:

| Secret | Needed for |
| --- | --- |
| `SIBLING_REPOS_TOKEN` | Cloning clawd, which is private. A fine-grained token with read access to its contents. Without it the build fails at the clawd fetch. |
| `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`, `MACOS_SIGN_IDENTITY` | Developer ID signing. Without them the `.dmg` is ad-hoc signed and Gatekeeper blocks it on other Macs. |
| `NOTARY_KEY_P8_BASE64`, `NOTARY_KEY_ID`, `NOTARY_ISSUER` | Notarization and stapling. |

## What's in it

| Area | What it does |
| --- | --- |
| **Projects rail** | Every folder in the scan root plus manually added ones. Live server status, branch, dirty count, ahead/behind. |
| **Header** | Start / Stop / Restart the dev script (`dev`, `start` or `serve`), pin a port, open in VS Code or Finder, remove manual projects. |
| **Log dock** | Live dev-server output with filter, copy and clear. |
| **Overview** | Branch, upstream, ahead/behind (flagged stale if never fetched), stashes, worktree, GitHub repo, recent commits. |
| **Changes** | Stage / unstage / discard per file or all, unified diff, commit or amend (message goes over stdin). When agent runs have their own worktrees, a scope bar switches to each one: everything it changed since it forked, then **Merge** (one merge commit, conflict-checked first), **Open draft PR** or **Discard**. |
| **Branches** | Fetch / pull (`--ff-only`) / push (sets upstream when missing) with streamed output; create, switch and check out branches. |
| **Pull Requests** | Open PRs with checks and review state, create a PR (fork-aware head), merge with squash/merge/rebase. |
| **Scripts** | Run any package.json script as a task with a live console; run project **actions** declared in `devdeck.json` with typed inputs (string, select, boolean flag, branch picker). |
| **Design** | Import graph rolled up to folders (depth 1–4) or files, intent search over paths/symbols/doc comments, top packages, most-imported files. Understands TS/JS path aliases and Rust `mod`/`use`. |
| **Agents** | Run Claude Code, Codex or Gemini in plan / edit / full mode, optionally with a model, a spending cap, and **its own git worktree** so several runs can work on one project at once; live agent tree with subagents, tool-call feed, tokens as they accrue and cost at the end, raw stream (kept on disk), follow-ups that resume the provider session in any mode, **Approve plan and run** on finished plan-only runs, and **Resume** for runs DevDeck lost when it stopped; shared-memory recall to attach as context. |
| **Runs / Graph** | Every run across projects, with today's spend, live counts and a **Needs you** strip (plans to approve, interrupted runs to resume, runs that hit their budget) whose buttons act directly; filter by status and by worktree vs checkout. A force-directed activity graph of what agents actually touched, with cross-project links dashed red and **overlaps** solid red: one file written by unmerged runs in different working trees, listed with the runs involved. Includes **terminal sessions**: Claude Code sessions you ran outside DevDeck, read from `~/.claude/projects` with their subagent trees. They are read-only here (no cancel, no follow-up) and offer a "Copy resume command" instead. |
| **Memory** | Health of the agent-log pipeline (Stop hook, spool, Postgres, clawd, explorer), recent entries, follow-ups, task queue, recall search, and an on-demand drainer with visible output. When captured turns stop reaching the database (expired login, usage limit, drainer not running), a red banner appears on every view and the Memory row is badged. |

Destructive actions keep the web app's typed confirmations: discarding
changes needs the project name, merging a PR needs its number, and actions
marked `danger` need their id. Merging or discarding a run's worktree needs
the project name too.

## Models, advisor and subagents

For Claude Code runs, the composer's **Agent setup** picks the main model,
an optional **advisor** (a stronger model the main one consults at the
checkpoints you tick, read-only) and which **subagents** it may delegate to,
each with its own model. Presets: Fast and cheap, Balanced, Max quality;
**Save as default** keeps it per project in `~/.devdeck/agent-setup/`.

All of it goes through Claude Code's own flags: `--model`; `--agents` JSON
for the advisor and DevDeck's `test-runner` and `reviewer`;
`--disallowedTools Task(<name>)` for subagents you turn off; and
`CLAUDE_CODE_SUBAGENT_MODEL` for the subagent default. Project subagents in
`.claude/agents/*.md` are listed and can be switched off, but keep their own
model. When and how often to consult the advisor is an instruction to the
main model, not a hard limit. The run view shows each node's model, advisor
consults in the feed, and spend split by model (from the CLI's `modelUsage`
at the end, tokens while live). Codex and Gemini take only a model.

## Noon tasks

If [Noon](https://github.com/snehith01001110/atlas) is used on this Mac, the
agents it launches appear in Runs, Graph and each project's Agents tab,
filed under the repository they belong to and marked **Noon**. DevDeck only
observes them: there is no cancel, follow-up or resume command, because Noon
owns the conversation.

Noon knows what a transcript cannot say, so its state replaces DevDeck's
guess: *working*, *needs approval*, *asked a question*, *waiting for you*,
*in review*, *ended*, plus how many files the task has changed. A task
stopped at a permission prompt or a question gets a **Needs you** card whose
button brings Noon to the front (Noon has no link to a single task).

A Claude Code task has a transcript, so it shows its full feed. A task
without one (Codex) shows its header only.

DevDeck reads this from `atlas-runtime tasks`, a read-only export. It looks
for the runtime in the installed Noon.app, then in a local build at
`~/dev/atlas/Runtime/target`; set `DEVDECK_NOON_RUNTIME` to use another, and
`DEVDECK_NOON_DATA` for another data folder. A runtime older than the export
is reported under the **Noon** filter in Runs.

## Runs in their own worktree

Tick **Own worktree** in the composer and the run gets a fresh linked
worktree under `~/.devdeck/worktrees/<project>/<id>/`, on a new branch
`devdeck/<slug>-<id>` forked from the commit your checkout is on. Your
checkout is never touched, so you can keep working, or start more runs, while
it goes. Follow-ups continue in the same worktree (the CLIs look their
conversations up by folder), so start a plan-only run there too if you mean to
approve it later.

A fresh worktree has none of your ignored files, so most builds fail in it
until it is prepared. Declare that in `devdeck.json`:

```json
{
  "worktree": {
    "copy": [".env.local"],
    "setup": ["npm", "ci"],
    "setupTimeout": 900
  }
}
```

`copy` paths are relative to the project and may not leave it. `setup` is an
argv list (or `{ "command": "...", "args": [...] }`) run with no shell inside
the worktree; its output goes to `<id>.setup.log` beside the worktree. If it
fails the worktree is removed and the run does not start.

In the Changes tab each worktree is a card with its diff size. Selecting one
shows a pre-merge checklist (whether its committed work merges cleanly,
whether another worktree changed the same files, whether your checkout is
clean), +/− bars per file, a **shell** tag on files no tool call named, and
the runs that worked there.

The activity graph maps worktree paths back onto the project and adds every
file `git diff` says the worktree changed, so edits made through shell
commands (which name no file in a tool call) show up as well.

## Data and migration

Everything lives in `~/.devdeck/`:

- `projects.json` — manual project paths, pinned ports, scan root
- `agents/` — agent sessions: `<id>.json` (snapshot, rewritten every few
  seconds while a run is live) and `<id>.jsonl` (every stream line as it
  arrived). A run still marked live on the next launch is rebuilt from its
  log and marked **interrupted**, with a Resume button.
- `worktrees/` — worktrees DevDeck made for runs, with their records and setup logs
- `agent-setup/` — saved per-project agent setups
- `design/` — cached design graphs

On first launch, if `~/dev/projects/.devdeck/` exists (the Next.js app's
state), it's copied across — manual projects, ports, agent history and design
graphs all carry over, and the scan root is set to `~/dev` just like before.
Nothing in the old folder is modified. The on-disk formats are identical, so
the two apps can read each other's history.

Change the scan root from the ⚙ button at the top of the rail.

## Environment variables

| Variable | Default |
| --- | --- |
| `DEVDECK_HOME` | `~/.devdeck` |
| `DEVDECK_ROOT` | saved setting, else `~/dev` |
| `DEVDECK_CONFIG` | `$DEVDECK_HOME/projects.json` |
| `DEVDECK_LEGACY_DIR` | `~/dev/projects/.devdeck` |
| `DEVDECK_AGENTLOG_DIR` | bundled `Resources/agentlog`, else `~/dev/agent-log-db` |
| `DEVDECK_AGENTLOG_DB_URL` | read from `~/.devdeck/agentlog.env`, else `~/dev/agent-log-db/.env` |
| `DEVDECK_SIDECARS` | set to `0` to not start the bundled explorer and clawd at launch |
| `DEVDECK_CLAWD_URL` | `http://127.0.0.1:8787` |
| `DEVDECK_AGENTLOG_UI_URL` | `http://localhost:3030` |
| `AGENT_LOG_HOME` | `~/.agent-log` |
| `DEVDECK_CLAUDE_PROJECTS` | `~/.claude/projects` |

Launched from Finder or the Dock, a macOS app gets a minimal PATH. DevDeck
asks your login shell for its PATH once at startup (and adds Homebrew, cargo,
bun, volta and npm-global locations), so `npm`, `gh`, `claude` and friends are
found the same way they are in your terminal.

## Differences from the web version

- **Native window instead of a browser.** There's no HTTP server, so the
  phone/PWA access over Tailscale is gone — and so is the cross-site request
  surface the web app's origin guard existed to defend.
- **Quitting stops things.** Closing the window stops running dev servers and
  cancels in-flight agent runs rather than orphaning them. A run cut off that
  way can be resumed on the next launch.
- **The activity graph includes archived runs**, not just ones from the current
  session, so it survives restarts.
- **Design graphs also index Rust** (`mod`, `use`, `pub` items, `//!` docs).

## Layout

```
src/
  main.rs          window setup, legacy import
  config.rs        ~/.devdeck store, scan root, login-shell PATH
  scan.rs          project discovery, package manager + framework + port detection
  procman.rs       dev servers and one-shot tasks, process groups, log buffers
  exec.rs          argv-only subprocess runner (no shell, stdin for messages)
  git.rs           porcelain v2 status, log, branches, diff, stage/commit/discard
  github.rs        gh CLI: repo view, PR list/create/merge with explicit --repo
  actions.rs       devdeck.json actions: parsing, validation, argv building
  design.rs        design graph scan, rollup, intent search, disk cache
  agentlog.rs      agent-log probes, Postgres reads, recall, drainer
  integration.rs   release bundles: agentlog-node launcher, secrets file, Claude hook/MCP install
  sidecars.rs      release bundles: bundled explorer and clawd as managed services
  agents/          provider specs, JSONL adapters, session manager, activity graph,
                   terminal-session importer (transcripts.rs)
  orch/            orchestration above single runs: worktree lifecycle
  bg.rs            background loaders and jobs for the UI
  ui/              egui panes, force-directed graph widget, theme
```

Run the tests with `cargo test`.
