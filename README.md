# Tachyon SDK

Auto-generated multi-language API clients for the [Tachyon Platform](https://github.com/quantum-box/tachyon-apps) REST API, plus a standalone CLI binary.

## Development

Rust projects in this repository use `nightly-2026-06-04`, pinned in
`rust-toolchain.toml`. The CLI has an additional
`cli/rust-toolchain.toml` pin with the same version.

## CLI

Latest release: **v0.6.31**

### Install

```sh
npm install -g @tachyon-sdk/cli
```

This installs the `tachyon` command and the `tc` alias. The npm package
downloads the matching native binary from the GitHub Release for your
OS/architecture during `postinstall`.

Standalone installer:

```sh
curl -fsSL https://raw.githubusercontent.com/quantum-box/tachyon-sdk/main/scripts/install.sh | sh
```

Installs `tachyon` to `/usr/local/bin` (or `~/.local/bin` if you lack write permission).

Local development install (build from source):

```sh
sh scripts/dev-install.sh
```

Builds the CLI from the current source and installs a **real-file copy** to
`~/.local/bin/tachyon` (or use `cargo install --path cli --force` for `~/.cargo/bin`).
**Do not** symlink `~/.local/bin/tachyon` into `cli/target/release/` — a symlink into
`target/` breaks when the directory is cleaned (disk cleanup / `cargo clean`) and silently
takes down the CLI, including the CEO-escalation path and `tachyon-browser` (PLT-2636,
2026-07-18 incident).

Supported platforms:

| OS | Architecture | Artifact |
|----|--------------|----------|
| Linux | x86_64 | `tachyon-linux-x86_64.tar.gz` |
| Linux | arm64 | `tachyon-linux-arm64.tar.gz` |
| macOS | arm64 (Apple Silicon) | `tachyon-darwin-arm64.tar.gz` |
| macOS | x86_64 (Intel) | `tachyon-darwin-x86_64.tar.gz` |

The Linux artifacts above are dynamically linked against glibc and are
built on Ubuntu 24.04, so they require GLIBC_2.39 or newer. For older
base images — notably Amazon Linux 2023 (glibc 2.34), used by the
CodeBuild Cloud App build runners — use the statically linked musl
artifacts instead:

| OS | Architecture | Artifact |
|----|--------------|----------|
| Linux (static) | x86_64 | `tachyon-linux-musl-x86_64.tar.gz` |
| Linux (static) | arm64 | `tachyon-linux-musl-arm64.tar.gz` |

Automated consumers that run the CLI inside a build image should prefer
the musl artifacts: they carry no libc version requirement, so they do
not break when the release runner's glibc is upgraded.

If you see `Failed to fetch latest release tag` (GitHub API 403 / rate limit), pass a token:

```sh
curl -fsSL https://raw.githubusercontent.com/quantum-box/tachyon-sdk/main/scripts/install.sh | GITHUB_TOKEN=<your-token> sh
```

A classic PAT with `public_repo` scope (or any valid GitHub token) is sufficient.

### Authentication profiles (multi-account)

The CLI supports multiple named auth profiles (similar to `aws --profile` /
`gcloud config configurations`). Each profile stores its own access token,
refresh token, and default tenant in `~/.config/tachyon/profiles/<name>.json`.
The active profile is recorded in `~/.config/tachyon/active_profile`.

```sh
# Log in to two separate accounts
tachyon auth login --profile work
tachyon auth login --profile personal

# Inspect registered profiles (active marked with *)
tachyon auth list

# Switch the active profile persistently
tachyon auth use personal

# Override the active profile for one command
tachyon --profile work compute apps list
TACHYON_PROFILE=work tachyon compute apps list

# Log out of a single profile
tachyon auth logout --profile personal
```

`tachyon auth login` opens your browser and waits on `127.0.0.1` (port 42813,
42814 or 42815, whichever is free) for the browser to return to
`http://localhost:{port}/callback`. Set `TACHYON_NO_BROWSER=1` to only print
the login URL instead of opening it; the browser still has to run on the same
machine.

When the browser runs on another machine (SSH, containers), use
`--no-browser`. The CLI prints the login URL and a code such as `ABCD-EFGH`.
Open the URL, sign in, and enter the code on the confirmation page; the CLI
then finishes the login:

```sh
tachyon auth login --no-browser
```

Only enter the code on a page you opened from the URL your own terminal
printed.

Resolution order when picking a profile for a command:

1. `--profile <name>` global flag
2. `TACHYON_PROFILE` env var
3. `~/.config/tachyon/active_profile` file (set by `auth login` / `auth use`)
4. `default`

To hand the logged-in user's token to a script without copying it by hand,
pipe `tachyon auth token` into it:

```sh
tachyon auth token | node my-script.mjs --token-stdin
tachyon auth token --profile work | ./tool --token-stdin
```

`auth token` refreshes the token first when it expires within 10 minutes
(`--min-validity <seconds>` to change), writes only the token to stdout, and
refuses to print it to a terminal. It also refuses while `--api-key` /
`TACHYON_API_KEY` is set, because it only hands out the user's own login.

Existing single-account installs are auto-migrated: an older
`~/.config/tachyon/credentials.json` is copied to `profiles/default.json`
on first use, with the legacy file kept for downgrade safety.

> Phase 2 (macOS Keychain / Linux secret-service / encryption-at-rest) is
> tracked separately. Profiles are currently plaintext JSON with `0o600` perms.

### Profile-specific PM defaults

Project-management defaults can be stored separately for each auth profile.
They are written to `~/.config/tachyon/settings.json`, not to the profile's
credentials JSON, so logging in or refreshing a token does not overwrite them.

```sh
# Human-operated profile: leave Linear issues unassigned by default
tachyon config set pm.no_delegate true --profile admin

# Agent profile: keep automatic Linear delegation and use a default team
tachyon config set pm.no_delegate false --profile agent_app
tachyon config set pm.default_team "Platform Team" --profile agent_app

# Read all settings or one setting for a profile
tachyon config get --profile admin
tachyon config get pm.no_delegate --profile admin

# Remove a profile default
tachyon config unset pm.default_team --profile agent_app
```

PM defaults are resolved in this order:

1. Explicit CLI flags such as `--no-delegate`, `--team`, `--team-id`, or
   `--delegate-id`
2. `TACHYON_PM_NO_DELEGATE` and `TACHYON_PM_DEFAULT_TEAM`
3. The selected profile's settings
4. Existing behavior, including the server-side tenant IaC default team

`TACHYON_PM_NO_DELEGATE` accepts `true` or `false`. An explicit
`--delegate-id` always requests that delegate even when `no_delegate` is true
for the environment or profile. The same defaults apply to `tachyon pm issue`,
`tachyon issue`, and `tachyon linear issue`.

### Stripe provider credentials

Register a tenant's own Stripe platform credentials with hidden terminal
prompts. The CLI sends the values directly to Tachyon's self-scoped provider
credential endpoint and does not write them to a manifest, local IaC state, or
the auth profile.

```sh
tachyon provider stripe credentials set \
  --tenant-id tn_course \
  --platform-id tn_course
```

The tenant must be explicit either through `--tenant-id` or
`metadata.tenantId` / `metadata.tenant_id` in the nearest `tachyon.yml`.
The command confirms that tenant before prompting. For automation, pipe one
JSON object and acknowledge the pre-verified target explicitly:

```sh
secret-manager read courseboard-stripe --format json \
  | tachyon provider stripe credentials set \
      --tenant-id tn_course \
      --platform-id tn_course \
      --from-stdin \
      --yes
```

The JSON fields are `secret_key`, `publishable_key`, and optional
`webhook_secret` / `connect_webhook_secret`. Do not place their values in CLI
arguments, shell history, or tracked files. Tachyon stores the secret values in
its secrets context and keeps only `$secret_ref` entries in `ProjectConfig`.

### IaC change-control approval and concurrent-update protection

`tachyon iac apply`, `tachyon iac import-seed`, and `tachyon iac rollback`
accept a change-control approval token through
`TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN` or `--change-control-token`. Prefer the
environment variable so the token does not appear in shell history or process
arguments. For example, in Bash:

```bash
read -rsp 'Change-control approval token: ' TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN
printf '\n'
export TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN

tachyon iac apply --file tachyon.yml
tachyon iac import-seed --file 003-iac-manifests.yaml
tachyon iac rollback --kind CloudApp --name example --revision 3

unset TACHYON_CHANGE_CONTROL_APPROVAL_TOKEN
```

The token is validated locally when supplied, then sent only in the
`x-tachyon-change-control-token` request header. It is not placed in GraphQL
variables, local IaC state, or command output. `import-seed --dry-run` sends no
mutation and does not require a token.

Before the first write, each command reads the latest saved revision for every
target manifest and sends it as `expectedRevision`. If another writer changes a
manifest after that preflight, the server returns a CAS conflict instead of
overwriting the concurrent update; inspect the latest state and rerun the
command to re-plan. Multi-manifest commands can still complete earlier writes
before a later manifest conflicts.

The token option remains optional at the CLI compatibility layer in this
rollout stage. Commands without a token continue to use the existing
server-side tenant and change-control policy behavior.

### Usage

```sh
# Set credentials
export TACHYON_API_URL=https://api.n1.tachy.one
export TACHYON_TENANT_ID=tn_xxxx
# Optional: platform scope (x-platform-id) for tenants you reach through a
# parent platform rather than direct membership, e.g. the system tenant.
export TACHYON_PLATFORM_ID=tn_xxxx
export TACHYON_API_KEY=your-api-key

# Show recent build status for an app
tachyon compute status <app-id>
tachyon compute status <app-id> --limit 5

# Fetch build logs (latest build)
tachyon compute logs <app-id>

# Fetch logs for a specific build
tachyon compute logs <app-id> --build-id <build-id>

# Stream logs until the build completes
tachyon compute logs <app-id> --follow

# Watch logs and final status until completion
tachyon compute builds watch <app-id>
tachyon compute builds watch --build-id <build-id>

# Manually create a txcloud preview environment for a branch
tachyon compute preview <app-id> --branch feature/my-change

# Re-fire a pull-request preview build
tachyon compute preview <app-id> --pr 123
tachyon compute builds trigger <app-id> --pr 123

# Preview a compute app GitHub connection update
tachyon compute apps update <app-id> --connection-id <connection-id>

# Apply after verifying the displayed app name and current connection
tachyon compute apps update <app-id> --connection-id <connection-id> --yes

# Clear the connection (empty string semantics are preserved)
tachyon compute apps update <app-id> --connection-id "" --yes

# Create a one-off Linear issue without automatic delegation
tachyon issue create --provider linear --team PLT \
  --title "Unassigned issue" --no-delegate

# Reconcile only one app's production release-check contract.
# Production change-control approval is still required.
tachyon compute apps apply \
  --file tachyon.yml \
  --app <app-name> \
  --environment production \
  --release-checks-only

# Compact JSON Lines for coding agents
tachyon compute builds watch --build-id <build-id> --agent
tachyon compute logs --build-id <build-id> --follow --agent

# Generate a Cloud App feedback report
tachyon compute apps feedback <app-id> \
  --kind bug \
  --severity high \
  --url https://example.txcloud.app \
  "Production page returns 500."

# Reproduce a cloud build locally in Docker (Phase 1: mock fixture)
# See cli/tests/fixtures/mock-build-config.yaml for the expected shape.
tachyon compute builds reproduce <build-id> --mock <path/to/build-config.yaml> --dry-run
tachyon compute builds reproduce <build-id> --mock <path> --source-dir .
```

`compute builds watch` exits with code 0 only when the build succeeds. Failed,
cancelled, and timed-out builds return non-zero so automation can stop early.
`--agent` emits compact JSON Lines and only repeats status when it changes.

> `compute builds reproduce` (PLT-914) fetches the buildspec + environment for
> a cloud build and replays it locally in a CodeBuild-compatible Docker
> container. Phase 1 requires `--mock <path>`; the live build-config endpoint
> (PLT-913) lands in Phase 2.

### Service accounts and API keys

Set up a service account for automation (for example an IaC apply job) in the
tenant selected by `TACHYON_TENANT_ID` / `--tenant-id`:

```sh
# Create the service account. Names must be unique within the tenant; the
# command stops if one with the same name already exists.
tachyon org service-accounts create gha.iac-apply.write

# Attach a policy. Both arguments accept an ID or a name.
tachyon org service-accounts attach-policy gha.iac-apply.write IacApplyWrite

# Issue a key that expires after 90 days (omit --ttl-seconds for no expiry).
tachyon api-key create gha.iac-apply.write --name github-actions \
  --ttl-seconds 7776000 --json

# Detach a policy, or delete the service account together with its API keys.
tachyon org service-accounts detach-policy gha.iac-apply.write IacApplyWrite
tachyon org service-accounts delete gha.iac-apply.write --yes
```

A policy name resolves to the policy owned by the current tenant first, then to
a system policy or a policy shared from an ancestor tenant. If more than one
policy or service account matches a name, the command stops and lists the
matching IDs; pass one of those IDs instead. All of these commands accept
`--json`.

### Workload Identity Federation (keyless CI)

GitHub Actions and other OIDC workloads can authenticate without a long-lived
`TACHYON_API_KEY`. With `permissions: id-token: write` in the workflow and
`TACHYON_API_KEY` unset, set the app and environment and every command exchanges the
GitHub OIDC token for a short-lived Tachyon token:

```yaml
permissions:
  id-token: write
env:
  TACHYON_TENANT_ID: tn_...
  TACHYON_WORKLOAD_IDENTITY_APP_ID: app_...
  TACHYON_WORKLOAD_IDENTITY_ENVIRONMENT: production
```

`TACHYON_WORKLOAD_IDENTITY_ACTION` / `--action` is optional with
tachyon-api v0.92.921 or later (older servers require it); what the token may
do comes from the bound service account's policies.

`tachyon auth workload-identity token` prints the token for other tools (and
masks it with `::add-mask::` in Actions); `ensure`, `list` and `provider
add|list|delete` manage the bindings and trusted issuers. See
[docs/workload-identity.md](docs/workload-identity.md).

### Slack notifications

Use `--mention` more than once to mix Slack users, Teams (User Groups),
broadcasts, and ProjectConfig aliases. `ops slack` is an alias for
`ops notify`.

```sh
# Mention a Team by display name or @handle.
tachyon ops notify send --text "Deploy complete" --mention "Platform Team"
tachyon ops slack send --text "Incident detected" --mention @platform-team

# User IDs, Team IDs, broadcasts, and configured aliases can be mixed.
tachyon ops notify send --text "Please investigate" \
  --mention U0123456789 \
  --mention S0123456789 \
  --mention @here \
  --mention on-call

# A raw Slack User Group mention token remains supported.
tachyon ops notify send --text "Release ready" \
  --mention '<!subteam^S0123456789>'
```

Team display names and handles are resolved through the tenant's saved Slack
connection using exact, case-insensitive matching. The CLI never picks the
first or closest candidate: unknown handles/IDs, ambiguous names/handles, and
disabled Teams fail before the Slack notification is sent. Mentions that
resolve to the same Slack target are sent only once.

### Worker runtime

`tachyon worker` replaces the separately distributed `tachyond` binary for
local Coding Job workers.

```sh
# Install or refresh the tachyon CLI first
curl -fsSL https://raw.githubusercontent.com/quantum-box/tachyon-sdk/main/scripts/install.sh | sh

# Authenticate and select the operator that owns the worker
tachyon auth login --profile work
tachyon auth use work

# Run while this shell is open
tachyon --profile work --tenant-id tn_xxxx worker run

# Install as tachyon-worker.service on a Linux systemd host
sudo tachyon --profile work --tenant-id tn_xxxx worker start --dry-run
sudo tachyon --profile work --tenant-id tn_xxxx worker start

# Operate the local systemd service
sudo tachyon worker status
sudo tachyon worker logs --follow
sudo tachyon worker restart
```

The worker advertises the `containerized_codex` provider by default and uses
Docker to execute claimed Coding Jobs. Runtime knobs are available through CLI
flags or environment variables:

| Variable | Purpose |
| --- | --- |
| `TACHYON_WORKER_ID` | Stable worker identifier. Defaults to `worker-<hostname>`. |
| `TACHYON_WORKER_PROVIDER` | Provider capability. Currently `containerized_codex`. |
| `TACHYON_WORKER_MAX_CONCURRENT_JOBS` | Maximum concurrent jobs advertised to Tachyon Cloud. |
| `TACHYON_WORKER_POLL_INTERVAL_MS` | Poll interval used by `worker run`. |
| `CODEX_CONTAINER_IMAGE` | Docker image used for containerized Codex jobs. |
| `CODEX_CONTAINER_NETWORK` | Docker network used for job containers. |
| `CODEX_CONTAINER_MEMORY` | Docker memory limit, for example `2g`. |
| `TACHYON_WORKER_MOUNT_ALLOWLIST` | `:`-separated host directories a job may mount. Unset means none. |
| `TACHYON_WORKER_ALLOWED_IMAGES` | `,`-separated images a job may request besides `CODEX_CONTAINER_IMAGE`. |
| `TACHYON_WORKER_ALLOWED_NETWORKS` | `,`-separated networks an app-server job may request besides host loopback. |

To run your own Coding Jobs on your Mac, or on a Linux machine or VM of your
own, and get draft pull requests, use `tachyon worker own run --repo
owner/name`. On Linux it needs [bubblewrap](https://github.com/containers/bubblewrap)
(`bwrap`), and a service manager of yours keeps it running.

See [docs/worker-runtime.md](docs/worker-runtime.md) for foreground and
systemd operation, installed files, and the E2E checklist.

## Languages

| Language | Directory | Package |
|----------|-----------|---------|
| Rust | `rust/` | `tachyon-sdk` |
| TypeScript | `typescript/` | `@tachyon/sdk` |
| Python | `python/` | `tachyon-sdk` |

## Usage

### Rust

```toml
[dependencies]
tachyon-sdk = { git = "https://github.com/quantum-box/tachyon-sdk", branch = "main" }
```

### TypeScript

```bash
npm install @tachyon/sdk
```

### Python

```bash
pip install tachyon-sdk
```

## SMS Notifications

SDK users can send SMS notifications through Tachyon's notification boundary
without importing AWS SDKs or provider-specific APIs.

```typescript
import {
  Configuration,
  NotificationsApi,
  type SendSmsNotificationRequest,
} from "@tachyon/sdk";

const notifications = new NotificationsApi(
  new Configuration({ basePath: "https://api.n1.tachy.one" }),
);

const request: SendSmsNotificationRequest = {
  phoneNumber: "+15551234567",
  message: "Your verification code is 123456.",
};

await notifications.sendSmsNotification({
  xOperatorId: "tn_xxxx",
  authorization: `Bearer ${process.env.TACHYON_API_KEY}`,
  sendSmsNotificationRequest: request,
});
```

Use E.164 format for `phoneNumber`, for example `+15551234567`. Runtime
delivery can depend on provider account settings such as AWS SNS sandbox mode,
SMS spend limits, origination identity configuration, and destination country
support.

## npm Packages

Additional domain-specific TypeScript SDKs published under the `@tachyon-sdk/*` scope:

| Package | Version | Description |
|---------|---------|-------------|
| [`@tachyon-sdk/cli`](packages/cli) | `0.6.30` | Global npm installer for the Tachyon CLI |
| [`@tachyon-sdk/storekit`](packages/storekit) | `0.3.0` | Commerce SDK: auth, order management (updateStatus/cancel/refund), inventory operations |
| [`@tachyon-sdk/agent`](packages/agent) | — | Agent runtime SDK |
| [`@tachyon-sdk/agent-chat`](packages/agent-chat) | — | Agent chat utilities + bundled skills |
| [`@tachyon-sdk/storage`](packages/storage) | — | Storage SDK |

```bash
npm install @tachyon-sdk/storekit
```

## Agent Skills

Pre-built skill definitions for AI agents are in the `skills/` and
`.agents/skills/` directories.

| Skill | File | Description |
|-------|------|-------------|
| image-gen | [`skills/image-gen.json`](skills/image-gen.json) | Generate AI images via `tachyon image generate` |
| tachyon-cloud | [`.agents/skills/tachyon-cloud/`](.agents/skills/tachyon-cloud/) | Operate Tachyon Cloud Apps with `tachyon compute`, `tachyon.yml`, env vars, build logs, deployments, and user feedback reports |
| tachyon-cli | [`.agents/skills/tachyon-cli/`](.agents/skills/tachyon-cli/) | Set up auth profiles and inspect Cloud Apps, builds, build and runtime logs, and live build status |
| tachyon-storage | [`.agents/skills/tachyon-storage/`](.agents/skills/tachyon-storage/) | Integrate Tachyon Storage uploads, reads, and deletion; diagnose storage failures |
| tachyon-linear | [`.agents/skills/tachyon-linear/`](.agents/skills/tachyon-linear/) | Manage Linear issues through Tachyon's project-management integration |
| tachyon-sentry | [`.agents/skills/tachyon-sentry/`](.agents/skills/tachyon-sentry/) | Inspect and manage Sentry issues through Tachyon's operations API |
| tachyon-slack-notify | [`.agents/skills/tachyon-slack-notify/`](.agents/skills/tachyon-slack-notify/) | Verify and send Slack notifications and answer thread replies |
| incident-report | [`.agents/skills/incident-report/`](.agents/skills/incident-report/) | Incident and vulnerability reports: plain-language explanation first, technical evidence last |

Every skill under `.agents/skills/` is bundled into the CLI, so `tachyon skills install` installs the version that matches your CLI. Re-run it after `tachyon self-update`.

### Installing Agent Skills

Install agent skills interactively:

```bash
tachyon skills install
```

Install non-interactively into Codex user scope:

```bash
tachyon skills install tachyon-cloud --codex --scope user --non-interactive
```

Install non-interactively into this workspace:

```bash
tachyon skills install tachyon-cloud --codex --scope workspace --non-interactive
```

The Tachyon Cloud skill expects the released Tachyon CLI to be available on `PATH`:

```bash
curl -fsSL https://raw.githubusercontent.com/quantum-box/tachyon-sdk/main/scripts/install.sh | sh
tachyon login
tachyon compute apps list
```

### Using image-gen with Claude Code

The skill is also available as a Claude Code skill at `.claude/skills/image-gen/`. Install by copying to your `~/.claude/skills/` directory or cloning this repo.

```bash
# Generate an image and save locally
tachyon image generate \
  --prompt "hero banner for a cloud developer platform, dark theme" \
  --model gpt-image-1.5 \
  --quality high \
  --output hero.png

# Generate and upload to Tachyon Storage
tachyon image generate \
  --prompt "minimalist product logo, blue gradient" \
  --model gpt-image-1.5 \
  --size 1024x1024 \
  --storage

# Nano Banana 3: 2K, wide, saved as JPEG
tachyon image generate \
  --prompt "wide banner of a mountain lake at dawn" \
  --model gemini-nano-banana-3 \
  --resolution 2k \
  --aspect-ratio 16:9 \
  --output banner.jpg

# Multiple images
tachyon image generate \
  --prompt "mobile app mockup screenshots" \
  --n 4 \
  --output mockup.png
# → mockup_1.png, mockup_2.png, mockup_3.png, mockup_4.png
```

### Using image-gen as an API tool (Claude API)

```typescript
import { Anthropic } from "@anthropic-ai/sdk";
import imageGenSkill from "@tachyon-sdk/agent-chat/skills/image-gen.json";

const client = new Anthropic();
const response = await client.messages.create({
  model: "claude-opus-4-7",
  max_tokens: 1024,
  tools: [imageGenSkill],
  messages: [{ role: "user", content: "Create a hero image for our SaaS product" }],
});
```

## Regenerating SDKs

When the OpenAPI spec (`openapi.json`) is updated:

```bash
./scripts/generate.sh
```

This requires [openapi-generator-cli](https://openapi-generator.tech/docs/installation/) to be installed.

## Architecture

```
tachyon-apps (private monorepo)
  └── REST endpoints + utoipa annotations
         │
         ▼ export
  openapi.json (this repo)
         │
         ▼ openapi-generator
  ├── rust/        Rust client
  ├── typescript/  TypeScript client
  └── python/      Python client
```

The OpenAPI spec is the single source of truth. SDKs are auto-generated from it.

## StoreKit SDK

StoreKit uses `apps/bakuure-api/bakuure.openapi.yaml` as its OpenAPI source.
Generate a TypeScript StoreKit client with:

```bash
./scripts/generate-storekit.sh
```

By default this writes to `typescript-storekit/`. Override the spec or output path with:

```bash
STOREKIT_OPENAPI_SPEC=/path/to/bakuure.openapi.yaml \
STOREKIT_TYPESCRIPT_OUT=typescript-storekit \
./scripts/generate-storekit.sh
```

## License

MIT © 2026 Quantum Box株式会社

## Feature flags

The `feature-flag` command uses the current authentication profile and an explicit tenant scope.

```sh
tachyon feature-flag list --tenant-id <tenant-id> --search <key> --json
tachyon feature-flag get <key> --tenant-id <tenant-id> --json
tachyon feature-flag enable <key> --tenant-id <tenant-id> --json
tachyon feature-flag disable <key> --tenant-id <tenant-id> --json
```

Enable and disable send a desired boolean state rather than toggling the current value, so retries do not invert it. The server resolves the key in the selected scope and enforces inherited-definition and publication-approval rules. These commands do not bypass host publication approvals or mutate the ancestor's row directly. GraphQL errors return a nonzero exit status.

### Publishing a host flag to named tenants

`feature-flag publish` opens a host boolean flag for an explicit list of tenants through `/v1/feature-flags/system-publications`. It sends the preview, shows the before and after state, asks for confirmation, then requests a single-use approval (valid for 15 minutes), applies it and prints the receipt.

```sh
tachyon feature-flag publish <key> --target <tenant-id> [--target <tenant-id> ...] \
  --until 7d --reason "<why>" [--dry-run | --yes]
tachyon feature-flag publish <key> --target <tenant-id> --reason "<why>" --disable
```

- The server accepts only an interactive login (`tachyon auth login`) of a human who administers the host tenant. API keys, service accounts, workload identity and Tachyon OAuth access tokens are refused.
- Requests go to the host tenant (`--host`) with `x-platform-id` set to the platform the login is verified against (`--platform-id`). Against the production API (`https://api.n1.tachy.one`) they default to `tn_01jcjtqxah6mhyw4e5mahg02nd` and `tn_01hjjn348rn3t49zz6hvmfq67p`; any other `--api-url` must pass both.
- With `--json`, a committed publication prints `{ "receipt": ..., "recovered": true|false }`; `recovered` is true when apply did not answer and the receipt was read to confirm the commit.
- `--until` takes RFC3339 or a duration from now (`30m`, `24h`, `7d`). It is resolved once, so preview, approval and apply carry the same window. Each key has its own server-side limit.
- `--dry-run` sends only the preview. `--yes` skips the prompt; without it, a non-interactive run stops before the approval.
- `--disable` closes the publication early and needs no approval.
- If apply times out or fails without a definite refusal, the CLI does not resend it. It reads `GET /receipts/<approvalId>` instead and reports whether the publication was committed.
