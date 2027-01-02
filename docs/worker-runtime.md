# Tachyon Worker Runtime

`tachyon worker` runs an OSS Coding Job worker on a customer VPS or PC. It
replaces the separately distributed `tachyond` binary while keeping the runtime
boundary simple: the worker talks to Tachyon Cloud only through public REST
APIs.

## Quick Start

Run the worker while the current shell is open:

```sh
tachyon auth login --profile work
tachyon auth use work

tachyon --profile work --tenant-id tn_xxxx worker run
```

Stop it with `Ctrl-C`. The process deregisters the worker during graceful
shutdown.

On a Linux systemd host, install it as a background service:

```sh
sudo tachyon --profile work --tenant-id tn_xxxx worker start
```

`worker start` installs `tachyon-worker.service`, writes
`/etc/tachyon/worker.env`, enables the service, and starts it through systemd.
Before installation it performs a best-effort CLI self update unless
`--no-update` is passed.

## Your Own Machine

`tachyon worker own` runs the Coding Jobs that you create for your own Mac.
The worker belongs to you: Tachyon Cloud gives it only jobs that you yourself
created for this worker, and nobody else in the company can send it one. It
uses your own sign-in, so no service account or API key is made. The company
must have the feature (`aip.own_worker`) switched on.

It needs `gh auth login`, a git name and email, and
[pi](https://github.com/quantum-box/pi-rs) signed in to a model.

On Linux, such as a VM of your own, it also needs
[bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`), and a service
manager of yours keeps `own run` going: `own install` is for macOS. The worker
has its own home of pi there, apart from the pi you use yourself. Sign in to it
once, with the worker ID you give to `--worker-id`:

```sh
PI_RS_HOME=~/.tachyon/own-worker/<worker-id>/pi pi auth login openai-chatgpt
```

Besides the sign-in, only `settings.json` and `models.json` stay in that
folder: the worker clears the rest before each job.

A job can also run on Codex, Claude Code or Antigravity instead of pi. The
worker starts the official command line tool, in the same sandbox, and each has
a home of the worker's own, apart from the one you use yourself. Sign in to
those you want once, in the browser, with the same `--worker-id`:

```sh
tachyon worker own sign-in codex
tachyon worker own sign-in claude
tachyon worker own sign-in antigravity
```

A running worker notices within a minute. Only jobs that name a model of theirs
use them, and a job never moves to another agent or plan when one is used up.
What the agent would read from your own settings, such as hooks, plugins and
MCP servers, is not there. To withdraw one, delete its folder below
`~/.tachyon/own-worker/<worker-id>/agents`.

A container that hides part of `/proc`, such as a Kubernetes Pod, works too. A
job there can read the names and arguments of the other processes in it, but not
their environment, memory or files.

```sh
# Run while the shell is open
tachyon worker own run --repo acme/app --repo acme/web --jobs 3

# Keep it running from login, with the same options
tachyon worker own install --repo acme/app --jobs 3
tachyon worker own uninstall

# Take jobs for every GitHub repository this machine can reach
tachyon worker own install --any-repo

# Give this machine a job
tachyon worker own ask --repo acme/app "Fix the typo on the sign-in page"
```

Your Bot can give it work too, and shows whether the machine answers.

While the company has `aip.own_worker.subscriptions` switched on, the worker
also reports how much is left of your subscriptions, every five minutes. It
asks `codex app-server` for ChatGPT and `agy usage --json` for Google AI, and
neither uses a model. It sends the share that remains, the length of the limit
and when it resets, and never a sign-in or an account name. A service whose
command is not installed is left out. When a reading fails, the last numbers
stay with the time they were read. Only you can see the numbers.

For each job the worker:

1. Fetches the default branch into its own copy under `~/.tachyon/own-worker`.
   Your checkouts are not read or changed.
2. Runs pi on that copy, in a macOS sandbox, with your toolchain. Pi uses the
   provider and model you set it to; `--provider` and `--model` choose others.
   A job can name a model of the ChatGPT plan pi is signed in to, and then
   runs on that one or fails: another model never takes its place. The worker
   tells Tachyon Cloud the names of these models when it starts. A job that
   names a model of Codex, Claude Code or Antigravity runs on that agent.
3. Commits what changed, pushes `tachyon/<job id>`, and opens a draft pull
   request with your `gh` sign-in. It never pushes another branch or merges.

A follow-up continues the same conversation, copy, branch and pull request. It
is refused when the pull request is closed or merged, when someone else pushed
to the branch, or when the work was last used more than `--keep-days` (7) ago,
after which the copy is deleted.

What a job can do on your Mac:

- It writes only to its own copy, a temporary folder, and the caches of cargo,
  npm, pnpm, uv, pip, Go and sccache. `--allow-write` opens another folder.
- It cannot read `~/.ssh`, `~/.aws`, the sign-ins of `gh`, Codex, Claude and
  Tachyon, keychain files or browser data, and it cannot start `security`,
  `open`, `osascript` or `launchctl`. It reaches no local socket, so neither
  Docker nor an SSH agent works in it.
- It can read other files, use the network, and use the sign-in of the agent it
  runs on, but not that of another. The worker refuses to publish a change,
  answer or error that contains that sign-in, but it cannot watch what a job
  sends. List only repositories you trust.
- Your pi extensions and MCP servers are not loaded.
- A job can change pi's `auth.json`. If you have a program print a key there
  (`"key": "!command"`), restart the worker after you change that program: it
  starts only those it knew when it began.

Also:

- A job that names a repository missing from `--repo` fails without starting.
- A compiler cache that runs as a background program (kache) is not used, so
  the first build of a job takes longer.
- Large builds share the machine: start with `--jobs 2` for a big Rust
  repository.
- Stopping the worker stops its jobs and reports them as failed. They can be
  continued.
- The Mac stays awake while a job runs, also on battery, unless the lid is
  closed.
- Changes to submodules are not published, and repositories that use Git LFS
  are not supported: the contents of LFS files are not uploaded.

## Runtime Model

- Default provider of `worker run` is `containerized_codex`.
- Jobs are claimed from `POST /v1/agent/coding-jobs/claim`.
- Results are reported to
  `POST /v1/agent/coding-jobs/{coding_job_id}/worker-complete`.
- Worker registration and heartbeat use the public worker APIs under
  `/v1/agent/workers`.
- Containerized jobs run through Docker with `codex exec --json <prompt>`.

The worker does not import or link to `tachyon-apps` internals. All control
plane state, job assignment, and result reporting stay behind the public API
contract.

## Credentials

`worker run` uses the selected CLI auth profile or `TACHYON_API_KEY` directly
for the current process.

`worker start` uses the selected CLI auth profile only during installation. It
creates or reuses a service account named `tachyon-worker-<worker_id>`, issues a
dedicated API key, attaches `CodingJobWorkerPolicy`, and writes that key to
`/etc/tachyon/worker.env` with owner-only permissions.

The long-running systemd process uses that worker API key. It does not need the
installer user's OAuth refresh token.

`worker start --dry-run` prints the unit and environment shape but never prints
the installer token or generated worker API key.

## Operational Commands

Foreground mode:

```sh
tachyon --profile work --tenant-id tn_xxxx worker run
tachyon --profile work --tenant-id tn_xxxx worker run --worker-id my-shell-worker
```

Systemd mode:

```sh
sudo tachyon worker status
sudo tachyon worker logs --lines 200
sudo tachyon worker logs --follow
sudo tachyon worker restart
sudo tachyon worker stop
```

The systemd commands wrap `systemctl` and `journalctl` for the local
`tachyon-worker.service`.

## Installed Files

| Path | Purpose |
| --- | --- |
| `/etc/systemd/system/tachyon-worker.service` | systemd service definition |
| `/etc/tachyon/worker.env` | API URL, tenant, worker ID, provider, and worker API key |

## Runtime Environment

| Variable | Purpose |
| --- | --- |
| `TACHYON_API_URL` | Tachyon Cloud API base URL |
| `TACHYON_TENANT_ID` | Operator tenant ID |
| `TACHYON_API_KEY` | Dedicated worker API key |
| `TACHYON_WORKER_ID` | Stable worker identifier |
| `TACHYON_WORKER_PROVIDER` | Provider capability, currently `containerized_codex` |
| `TACHYON_WORKER_MAX_CONCURRENT_JOBS` | Advertised worker concurrency |
| `TACHYON_WORKER_POLL_INTERVAL_MS` | Poll interval for `worker run` |
| `CODEX_CONTAINER_IMAGE` | Codex runner image |
| `CODEX_CONTAINER_NETWORK` | Docker network for job containers |
| `CODEX_CONTAINER_MEMORY` | Docker memory limit |
| `TACHYON_WORKER_MOUNT_ALLOWLIST` | `:`-separated host directories a job may mount as its workspace or Codex home. Unset means jobs cannot mount host paths |
| `TACHYON_WORKER_ALLOWED_IMAGES` | `,`-separated images a job may request besides `CODEX_CONTAINER_IMAGE` |
| `TACHYON_WORKER_ALLOWED_NETWORKS` | `,`-separated Docker networks an app-server job may request besides host loopback |

## Job Container Policy

Coding Job contents are written by tenant members, who do not necessarily
administer the worker host. The worker therefore treats the job's
`container_execution` (and the matching `metadata.container` keys) as a request
checked against the worker's own environment, and fails the job before starting
Docker when it asks for more:

- `workspace`, a fallback `context_paths` entry, and `codex_home` are resolved
  through symlinks and `..` and must lie under a directory in
  `TACHYON_WORKER_MOUNT_ALLOWLIST`. Paths containing `:` are refused. A job
  that names no workspace gets an empty per-job scratch directory instead of
  the host `/tmp`.
- `image` must be `CODEX_CONTAINER_IMAGE` (default
  `ghcr.io/quantum-box/codex-runner:latest`) or be listed in
  `TACHYON_WORKER_ALLOWED_IMAGES`. Only those images receive the worker's
  `OPENAI_API_KEY` and its own Codex home.
- In `app_server_ws` mode the container uses host networking, which the
  worker needs to reach the app-server on loopback. Other networks must be
  listed in `TACHYON_WORKER_ALLOWED_NETWORKS`. Exec mode always uses
  `CODEX_CONTAINER_NETWORK`.
- Job containers run as the worker's own UID/GID (`--user`, with
  `HOME=/tmp`), with `--cap-drop=ALL` and `--security-opt=no-new-privileges`,
  so they can use worker-owned mounts but cannot bypass file permissions.

## E2E Check

### Foreground

1. Run `tachyon --tenant-id tn_xxxx worker run`.
2. Create a Coding Job with provider `containerized_codex`.
3. Watch the shell output for claim and completion.
4. Stop the worker with `Ctrl-C`.
5. Fetch the Coding Job from the API and confirm `status` is `succeeded` or
   `failed` with the worker's result payload.

### Systemd

1. Install on a Linux host with Docker and systemd.
2. Run `sudo tachyon --tenant-id tn_xxxx worker start`.
3. Confirm `sudo tachyon worker status` is active.
4. Create a Coding Job with provider `containerized_codex`.
5. Watch `sudo tachyon worker logs --follow` for claim and completion.
6. Fetch the Coding Job from the API and confirm `status` is `succeeded` or
   `failed` with the worker's result payload.

## Security Notes

- The worker has no direct dependency on Tachyon backend crates.
- The service stores only a worker-scoped API key, not the user's OAuth profile.
- The systemd unit runs as the original `sudo` user when available.
- Job containers are labelled with `tachyon.worker.managed=true` and receive
  only the job environment plus explicitly supported host secrets.
- The default provider list is intentionally narrow. Additional providers should
  require an explicit login or setup flow before being enabled.
