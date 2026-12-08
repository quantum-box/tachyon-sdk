# Tachyon Agent Skills

This directory contains distributable agent skills for Tachyon workflows.

## Install

Install the bundled skills interactively:

```bash
tachyon skills install
```

Install into Codex user scope without prompts:

```bash
tachyon skills install tachyon-cloud --codex --scope user --non-interactive
```

Install into Codex workspace scope without prompts:

```bash
tachyon skills install tachyon-cloud --codex --scope workspace --non-interactive
```

## Skills

| Skill | Purpose |
| --- | --- |
| `tachyon-cloud` | Work with Tachyon Cloud Apps, `tachyon.yml`, env vars, builds, logs, deployments, and user feedback reports through the Tachyon CLI. |
| `tachyon-cli` | Set up auth profiles and inspect Cloud Apps, builds, build and runtime logs, and live build status. |
| `tachyon-storage` | Integrate Tachyon Storage uploads, reads, and deletion into Cloud Apps; diagnose storage failures. |
| `tachyon-linear` | Manage Linear issues through Tachyon's project-management integration. |
| `tachyon-sentry` | Inspect and manage Sentry issues through Tachyon's tenant-scoped operations API. |
| `tachyon-slack-notify` | Verify and send Slack notifications through the Tachyon CLI and answer thread replies. |
| `incident-report` | Write incident and vulnerability reports: plain-language explanation first, technical evidence last. |

Every directory here is bundled into the CLI (`cli/src/skills_cli.rs`); a test fails if a file is added without being bundled.

After installing, restart the agent runtime if it only scans skills at startup.
