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

`tachyon worker own` runs the Coding Jobs that you create for your own Mac or
PC. The worker belongs to you: Tachyon Cloud gives it only jobs that you
yourself created for this worker, and nobody else in the company can send it
one. It uses your own sign-in, so no service account or API key is made. The
company must have the feature (`aip.own_worker`) switched on.

It needs Docker, `gh auth login`, a git name and email, and a Codex sign-in
kept in `~/.codex/auth.json`.

```sh
# Run while the shell is open
tachyon worker own run --repo acme/app --repo acme/web --jobs 3 --memory 8g

# macOS: keep it running from login, with the same options
tachyon worker own install --repo acme/app --jobs 3
tachyon worker own uninstall

# Give this machine a job
tachyon worker own ask --repo acme/app "Fix the typo on the sign-in page"
```

For each job the worker:

1. Fetches the default branch into its own copy under `~/.tachyon/own-worker`.
   Your checkouts are not read or changed.
2. Runs `codex exec` in a container that sees that copy, a Codex home of its
   own, and your `auth.json`. It has no GitHub credential.
3. Commits what changed, pushes `tachyon/<job id>`, and opens a draft pull
   request with your `gh` sign-in. It never pushes another branch or merges.

What to know before you turn it on:

- The container can read your Codex sign-in and has network access. The worker
  refuses to publish a change, answer or error that contains it, but it cannot
  watch what a job sends over the network. List only repositories you trust.
- A job cannot choose the image, mounts or environment. Set them with
  `--image`, `--memory` and `--cpus`. The default image has no Rust toolchain;
  a repository that builds Rust needs an image with both Rust and `codex`.
- A job that names a repository missing from `--repo` fails without starting.
- Stopping the worker stops its jobs and reports them as failed.
- Changes to submodules are not published, and repositories that use Git LFS
  are not supported: the contents of LFS files are not uploaded.

## Runtime Model

- Default provider is `containerized_codex`.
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
