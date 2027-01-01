# Updates for Kimpor's Files

**Why:** Files is meant to be the everyday file manager (later the whole desktop), and every new version is a manual download from a
private project. It should look for new versions, fetch them and replace itself. Approved by the user on 2026-12-31: a public
repository with the downloads only, the code stays private. **Changed on 2027-01-01:** the user made the project itself public, so its own
releases are the source and there is no separate downloads repository.

**Goals:** "Check for updates" with progress in Settings › About; "Update automatically", on by default (existing installs are
turned on once); an update that does not start is undone by itself.

**Not:** delta downloads, update channels in the interface, code signing, updating the Dock on its own (it is inside the Files program).

## Approaches

1. **An updater of our own for the one file (chosen).** The program is a single `kimporfiles.exe` anywhere on the disk. Windows lets a
   running program be renamed, so it can put the new file in its own place.
2. Velopack, which is in the tree. It only updates copies its own installer made: it would end the one-file download.
3. Only a link to the downloads page. Does not do what was asked.

## How it works

- **Feed:** `https://github.com/KangKimpor/kimpor-setup/releases/latest/download/latest.json`:
  `{"version":"0.4.0","sha256":"…","size":105422848}`. No API, so no rate limit. The program is always
  `releases/download/v<version>/kimporfiles.exe` of the same repository; the feed cannot name another address.
- **Check:** 30 s after the start, then every 2 h while "Update automatically" is on, and on the button. Automatic: downloads what it
  finds. Off: the button offers a Download button.
- **Waiting update:** `Update\kimporfiles.exe` and `Update\waiting.json` in the settings folder, written only after size and SHA-256 match.
- **Applied** by "Restart and update" (all windows and tabs come back), or at the next start of Files the user or the sign-in makes
  while no Files runs. Never by a side process (an Open/Save window). "Later" holds that version back until the button.
- **Swap:** the waiting file is copied beside the program and its hash checked there; the program is renamed to `<name>.old.exe`, the
  new one takes its name. The old program stays as a helper (`--finish-update`), starts the new one and watches it.
- **Undo:** the new one cannot be started, or ends with an error within 90 s before it reports that it runs: the old file goes back,
  is started, and that version is not taken automatically again.
- A folder that cannot be written to: nothing is changed, About says so.
- The Dock is asked to quit first when its switch is on; the new version starts its own.

**Limit:** the hash comes from the same place as the program: it finds damaged downloads, not someone who took over the GitHub account.

**Test copies** (`KIMPORS_FILES_CONFIG_DIR`) never look for updates, unless `KIMPORS_UPDATE_FEED` names a base address; the variable is
ignored in a normal copy.
