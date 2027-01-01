# Working on this project

Rules for anyone, person or AI agent, working on Kimpor's Files + Dock. `files/AGENTS.md` comes from the
program Files is built on and covers the code in that folder; where the two differ, this file counts.

## Do not spend GitHub build minutes

The owner saves the account's GitHub Actions minutes for other projects.

- Build, test and package on the owner's own Windows PC, never on GitHub's runners.
- Do not add GitHub Actions workflows, or anything else that starts a run on a push, a pull request,
  a tag or a schedule. This project has none.
- Releases are made on the PC too: `build-bundle.ps1` builds, `publish-release.ps1` uploads the
  finished file.
- If something seems to need GitHub's runners, ask the owner first.

The PC is in daily use: run one large build at a time, at low priority.
