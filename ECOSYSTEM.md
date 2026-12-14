# The Susi AI OS ecosystem

This page is kept here, in Susi Tools, for both repositories of the Susi AI OS
ecosystem; Susi points to it.

## Three live repositories

| Name | Repository | What it is | Licence | Public |
|---|---|---|---|---|
| **Susi** | `susi` | The commercial AI OS product: **Susi Buddy Free (`$0`)** as the single cross-platform flagship app plus paid licensed Walls installed in-app via Marketplace, built on dynamic embedded-brain Lego DSL Bricks & Walls (`Goals -> Bricks -> Walls -> Approval-Verified Results`). It is the primary. | Proprietary | No |
| **Susi Buddy** | `susi-buddy` | The public flagship showcase, immutable signed 6-OS release hub, developer package-manager manifests (`Scoop`, `WinGet`, phased `Homebrew`), and open `susi.user-dsl/v1` starter recipe gallery (`github.com/intellibitz/susi-buddy`, `gitlab.com/intellibitz/susi-buddy`). Carries **zero runtime source code**. | Apache-2.0 (docs, schemas, recipes, manifests) + Trademark Reservation; release binaries governed by `https://susi.thevar.cc/terms` | Yes |
| **Susi Tools** | `susi-tools` | Everything used only while developing, testing and releasing Susi. None of it ships inside a production program. | Apache-2.0 | Yes |

**Susi Core** (`susi-core`), the public library repository, was retired on
2026-11-23 by the CEO's decision, once Susi built on none of its libraries. It
takes no further changes; its code stays available under Apache-2.0 in its
history, and its README names the last commit holding it.

## How they relate

- **One direction.** Susi is built with Susi Tools; Susi Tools needs nothing
  of Susi.
- **Everything traces to Susi** (decided 2026-11-22). Susi's features are what
  is sold, and Susi Tools holds only what agents use to build Susi. What traces
  to nothing is removed.
- **Nothing secret in public.** Susi Tools carries no credential, key, licence
  material, private record or proprietary source, in any file or in its
  history, and neither did Susi Core.
- **Built by agents.** The software is written, tested and released by AI
  agents, from any machine. Susi's `AGENTS.md` is the contract for work in
  both; Susi Tools' own rules are in its README.
- **One source of truth, on Cloudflare.** Cloudflare is the primary cloud,
  and each repository's source of truth is a private Cloudflare Artifacts
  repository, so agents work from any machine. GitHub and GitLab are
  storage and branding only: Susi's private backups and the public copies of
  Susi Buddy (`github.com/intellibitz/susi-buddy`,
  `gitlab.com/intellibitz/susi-buddy`) and Susi Tools
  (`github.com/intellibitz/susi-tools`, `gitlab.com/intellibitz/susi-tools`).
  Every ship pushes them in the background; nothing is fetched from them.
  Public copies carry `main` and signed release tags only, and every push of a
  public repository passes the firewall Susi keeps (which additionally blocks
  all runtime source-code files, binaries, keys, and GitHub Actions in
  `susi-buddy`).
- **Published one way.** No outside pull request, patch or commit is merged.
  Community users may submit free `susi.user-dsl/v1` recipes, bug reports, and
  ideas via GitHub Issues & Discussions on `intellibitz/susi-buddy`, which are
  validated locally and published one-way from Cloudflare. Anyone may fork
  Susi Tools or Susi Buddy's open DSL recipes under Apache-2.0, which grants
  rights to those files, not to the Susi, Susi Buddy, or IntelliBitz names or
  marks.

## Where it stands (updated 2026-12-14)

Finished:

- Susi depends on no public library repository: its crates come from
  crates.io through the company's crate mirror. Susi's releases are made by
  Susi's own release program; Susi Tools has no release command.
- Development is Linux-first and runs from the repositories on Cloudflare, so
  no machine has to stay on; what still ties Susi to a company host is in
  Susi's `docs/infrastructure.md`.
- **The names (done).** Susi's unified CLI is `susi` (with native app sibling
  `susi-wall`) and its clone folder is `~/src/susi`; Susi Tools checks `susi`
  first and keeps `susi-commercial-apps` as a fallback for existing clones.
- **The Windows host (done).** Windows runs standalone `susi-tools 0.2` and
  `local-harvest` natively alongside Linux, with `susi-tools-legacy` retired
  since 2026-12-01 and `susi-tools speed` replacing the earlier PowerShell
  report script.
- **Speed lines (per OS, non-negotiable).** Warm `susi-tools gates` runs
  within **`<= 30 s` on Linux and macOS** and **`<= 200 s` on Windows** (and
  `susi-tools` own suite runs in under 1 s; Susi's `docs/speed.md`).

Ongoing:

- **Cross-platform distribution & Marketplace rollout.** **Susi Buddy Free
  (`$0`)** is the single free flagship app across Windows, Linux, macOS,
  Android, iOS, and Web; paid licensed Walls stay staged in `testing` under the
  Wall Lifecycle Gatekeeper until promoted live (Susi's `AGENTS.md`).
- **Compiler cadence.** Susi tracks current stable Rust and qualifies platform
  boundaries before moving toolchains; Susi Tools names no compiler version.
