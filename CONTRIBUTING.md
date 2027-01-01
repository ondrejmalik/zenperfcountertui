# Contributing to `zen2top`

- **AI Agents:** Follow [AGENTS.md](AGENTS.md) and [GOALS.md](GOALS.md).
- **Humans / Maintainers:** See [docs/GOVERNANCE.md](docs/GOVERNANCE.md) for milestone transitions (`stage_advance.py`), protected paths, and porting the governance kit to new repos.
- **Local Verification:** Run `python scripts/ci.py all` before opening a PR.
- **Protected Paths:** Changes to `.github/`, `AGENTS.md`, `GOALS.md`, `scripts/gh_ci/`, and `scripts/ci.py` pause automatically with `needs-human` for maintainer merge.

Keep the terminal and native window in sync for user-visible changes. [Release engineering](docs/RELEASE.md) covers parity checks, both PGO profiles, installer previews and the GitHub release process.
