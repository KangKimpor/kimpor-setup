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

## Fast everyday builds

Use `dev-cargo.ps1` instead of calling cargo yourself, for example `.\dev-cargo.ps1 files test -p rf-win --lib`
(`files` is the file manager, `dock` the macOS-style Dock).

- It keeps to one build at a time and low priority, and never makes a release build.
- Every checkout keeps its own build folder. In a second checkout, set `KIMPOR_BUILD_STORE` to one that is already built: the
  outside libraries are then shared instead of built again. Before you delete such a checkout, remove those links without
  following them, or the shared libraries go with it.
- Use `check` while writing, run the tests of the parts you changed, and the whole `--lib` suites once at the end.
- Do not make a build script watch the git folder or a file that may be missing: everything is then built again every time.
  A laptop on battery builds about half as fast.
