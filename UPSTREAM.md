<!-- Provenance for this repository and for the Rust reimplementation with its compatibility fixtures. -->
# cursor-byok upstream

- Repository: https://github.com/hainuoli/cursor-byok
- Baseline commit: `1f84c61c0095e2ed7d50e9959923d14e1e520e0c` (`#98`, synced through `v1.1.0` + `#89`, `#90`, `#98`)
- License: MIT

This repository was cloned from the upstream at `d06c85d16620bef63c43fd58408285fbc9fef0b9` (`v1.1.0`) and is maintained independently. The upstream is the mainline for `server/`: its changes are synced against the recorded commit:

```bash
git fetch upstream
git log --oneline 1f84c61..upstream/main   # upstream commits since the last sync
git merge upstream/main                    # or cherry-pick individual commits
```

## Differences kept on purpose

- The "使用教程" menu entry in `apps/desktop/src/shell/AppLayout.tsx` opens this repository's own tutorial at https://agent.yichuxue.com/cursor-byok/docs/ instead of https://docs.leokun.cn. As of 2026-11-24 the original site serves an empty page and fails the TLS handshake over HTTPS, and the original project is archived. The URL is the only line that differs from the upstream in that file; keep it when merging.
- `apps/docs` does not exist in the upstream. It was restored on 2026-11-24 from the original project's history (`leookun/cursor-byok`, the parent of commit `1734216`, reachable through the `apexgp` remote), where it was removed on 2026-09-04. It was then cut down to a static export: the Cloudflare deployment, the search API, the `llms.txt` routes, the OG image route, the landing page and the blog are gone. Its content was rewritten for this repository (download links, default model, TAB modes, current page names), its screenshots are generated from this repository's demo build. There is nothing to merge from the upstream for it.
- The takeover switches off Cursor's startup Connect transport by writing `cursor.experimental.startupConnectTransport: false` (`server/src/local_app/settings.rs`). In Cursor 3.32 and later, a window sends its first backend calls through its main process instead of the extension host, and that path does not go through the takeover proxy. Measured on 2026-11-27 with Cursor 3.32.10 on a Mac: the model catalog request did not reach Cursor BYOK from window start until the first background poll 35 minutes later, so the model picker showed only the official catalog in between; every later poll arrived through the proxy. Neither upstream has this setting; keep it when merging. https://github.com/ApexGP/cursor-byok/issues/8 describes the same symptom for ApexGP's launch-argument integration, which this repository does not use.

# ApexGP cursor-byok

- Repository: https://github.com/ApexGP/cursor-byok
- Reviewed through commit: `a348086c5a3758fb3b8d9849fa08245d66446326` (`apexgp` remote; `v1.1.3`)
- License: MIT

ApexGP maintains an independent fork of leookun/cursor-byok, the original project behind the upstream above. Its history is unrelated to this repository, so the following changes were ported by hand instead of merged:

- `ba4e066`: reclaim SQLite space after clearing statistics.
- `f86a89b`, `5423215`: outbound client timeouts, proxy-change detection, buffered-upstream timeout and retry, RunSSE disconnect grace, BidiAppend decode-failure capture (transport changes only).
- `b090fb4`, `adca1f1`: removal of the built-in ads and promotions.
- `b090fb4`, `781efc7`: stable model identities, the persisted default model, and the model card layout.
- `472f82d`, `19edc57`: honor the selected subagent model variant and match subagent overrides by task type.
- `9f3baae`, `c8e57ed`, `11d6211`: persist the official `AvailableModels` catalog across restarts and merge live BYOK/plugin models on upstream failure without resetting hidden official models.
- `1567c33`: recover interrupted checkpoint/projected history and roll back or drop leaked SQLite pool transactions.
- `3298c89`, `278c67e`, `669e510`, `0f09fdf`, `4f82fa6`: preserve the prior model and allow omitted/`inherit` models when resuming a `Task` subagent, expose the subagent transcript path in `Task` results, and enable the `subagent_support_interrupt` Statsig gate.

Migrations ported from ApexGP are renumbered into the `1000+` range (ApexGP numbers the stable-identity migration `0010`). Upstream continues its own `0010`, `0011`, … sequence, and a database that applied a conflicting number can no longer be opened by the other build.

ApexGP is a source of individual features and fixes only, never a merge target: it removed the plugin runtime and forces the legacy agent transport, so merging it as a whole would conflict and drop the plugins. Take commits one feature at a time and record each port in the list above:

```bash
git fetch --no-tags apexgp                    # its release numbers overlap ours
git log --oneline <ported-from commit>..apexgp/main
git merge-tree --write-tree --name-only --merge-base='<commit>^' HEAD <commit>   # preview; exit 1 = conflicts
git cherry-pick -x <commit>
```

# Semble upstream

- Repository: https://github.com/MinishLab/semble
- Baseline commit: `921849164e2632dd4f0e1c1370f82cfe15ed6d6c`
- License: MIT
- Model: `minishlab/potion-code-16M-v2`

The Rust implementation preserves the externally useful indexing and search behavior while remaining independent of Python at runtime.
